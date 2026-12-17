"""Run with jsonschema 4.x installed: python -m unittest discover -s tests."""

import copy
import json
import re
import unittest
from pathlib import Path

from jsonschema import Draft202012Validator


ROOT = Path(__file__).resolve().parents[1]
BUNDLES = ROOT / "bundles"
FIXTURE = ROOT / "tests" / "fixtures" / "operations-graph.json"
KINDS = ("scorecard-snapshot", "comm-outbox-entry", "comm-suppression", "compute-continuation")
OUTCOMES = ("succeeded", "failed", "cancelled", "timed_out", "lost")
AWS_NAMES = (
    "aws", "AWS-SES", "amazon", "amazon_ses", "ses", "sesv2", "SNS", "aws.sns",
    "pinpoint", "Pinpoint-SMS", "end-user-messaging", "relay.aws", "my-ses-relay",
)


def validator(kind):
    schema = json.loads((BUNDLES / f"{kind}-v1.schema.json").read_text(encoding="utf-8"))
    Draft202012Validator.check_schema(schema)
    return Draft202012Validator(schema)


def records():
    return json.loads(FIXTURE.read_text(encoding="utf-8"))["records"]


def content(record_id):
    return copy.deepcopy(next(r["content"] for r in records() if r["id"] == record_id))


class Bundled(unittest.TestCase):
    def test_canonical_encoding_and_ids(self):
        for kind in KINDS:
            path = BUNDLES / f"{kind}-v1.schema.json"
            raw = path.read_bytes()
            schema = json.loads(raw)
            canonical = json.dumps(schema, sort_keys=True, indent=2, ensure_ascii=False) + "\n"
            with self.subTest(kind=kind):
                self.assertEqual(raw, canonical.encode("utf-8"))
                self.assertEqual(schema["$id"], f"{kind}/v1")

    def test_fixture_records_validate(self):
        seen = set()
        for record in records():
            if record["kind"] in KINDS:
                seen.add(record["kind"])
                with self.subTest(record=record["id"]):
                    validator(record["kind"]).validate(record["content"])
        self.assertEqual(seen, set(KINDS))

    def test_stored_inverse_and_malformed_edges_refused(self):
        bad_edges = (
            [{"predicate": "part-of", "target": "goal"}],
            [{"predicate": "Has-Part", "target": "goal"}],
            [{"predicate": "has-part", "target": "graph:other:goal"}],
            [{"predicate": "has-part"}],
        )
        samples = {
            "scorecard-snapshot": "snap-2026-11",
            "comm-outbox-entry": "msg-1",
            "comm-suppression": "sup-1",
            "compute-continuation": "job-render-1",
        }
        for kind, record_id in samples.items():
            schema = validator(kind)
            for edges in bad_edges:
                with self.subTest(kind=kind, edges=edges):
                    self.assertFalse(schema.is_valid({**content(record_id), "edge_types": edges}))


class Scorecard(unittest.TestCase):
    schema = validator("scorecard-snapshot")

    def test_missing_evidence_is_never_imputed(self):
        snap = content("snap-2026-10")
        snap["axes"]["structural_graph"].update(score_bp=5000, grade="F")
        self.assertFalse(self.schema.is_valid(snap))
        snap = content("snap-2026-10")
        del snap["axes"]["structural_graph"]["missing"]
        self.assertFalse(self.schema.is_valid(snap))
        snap = content("snap-2026-10")
        del snap["axes"]["structural_graph"]
        self.assertFalse(self.schema.is_valid(snap))

    def test_status_matches_coverage(self):
        complete = content("snap-2026-11")
        complete["axes"]["regression_risk"] = {
            "status": "insufficient_evidence", "score_bp": None, "grade": None,
            "weight": 30, "missing": [{"field": "regressions"}],
        }
        self.assertFalse(self.schema.is_valid(complete))
        partial = content("snap-2026-10")
        partial["composite"]["coverage"].append("structural_graph")
        self.assertFalse(self.schema.is_valid(partial))
        empty = content("snap-2026-10")
        empty["status"] = "insufficient_evidence"
        self.assertFalse(self.schema.is_valid(empty))
        empty["composite"] = {"score_bp": None, "grade": None, "coverage": []}
        self.assertTrue(self.schema.is_valid(empty))

    def test_wave_one_axes_weights_and_bounds(self):
        snap = content("snap-2026-11")
        self.assertTrue(self.schema.is_valid(snap))
        for change in (
            lambda s: s.update(axis_set="wave-2"),
            lambda s: s["axes"]["technical_debt"].update(weight=30),
            lambda s: s["axes"].update(security={"status": "scored", "score_bp": 1, "grade": "F", "weight": 0}),
            lambda s: s["axes"]["regression_risk"].update(score_bp=10001),
            lambda s: s["composite"].update(grade="E"),
            lambda s: s.update(commit="HEAD"),
            lambda s: s.update(recorded_at="yesterday"),
        ):
            bad = copy.deepcopy(snap)
            change(bad)
            self.assertFalse(self.schema.is_valid(bad), bad)


class Comm(unittest.TestCase):
    outbox = validator("comm-outbox-entry")
    suppression = validator("comm-suppression")

    def test_no_aws_vendor_value_is_accepted(self):
        for schema, record_id in ((self.outbox, "msg-1"), (self.suppression, "sup-1")):
            for name in AWS_NAMES:
                bad = content(record_id)
                if "adapter" in bad:
                    bad["adapter"] = name
                else:
                    bad["source"]["adapter"] = name
                with self.subTest(record=record_id, name=name):
                    self.assertFalse(schema.is_valid(bad))
            for transport in ("ses", "sns", "pinpoint", "aws_ses", "amazon_sns"):
                bad = content(record_id)
                (bad if "transport" in bad else bad["source"])["transport"] = transport
                self.assertFalse(schema.is_valid(bad), transport)
        for name in ("relay-1", "postfix", "smpp-gateway", "sessions-relay", "lawsuit-mailer"):
            good = content("msg-1")
            good["adapter"] = name
            self.assertTrue(self.outbox.is_valid(good), name)

    def test_vendor_vocabulary_has_no_aws_value(self):
        pattern = re.compile(r"(^|[^a-z0-9])(aws|amazon|ses|sesv2|sns|pinpoint)([^a-z0-9]|$)")
        for kind in KINDS:
            schema = validator(kind).schema
            values = []

            def walk(node):
                if isinstance(node, dict):
                    for key, value in node.items():
                        if key in ("enum", "const"):
                            values.extend(value if isinstance(value, list) else [value])
                        walk(value)
                elif isinstance(node, list):
                    for value in node:
                        walk(value)

            walk(schema)
            for value in values:
                if isinstance(value, str):
                    self.assertIsNone(pattern.search(value.lower()), (kind, value))

    def test_dispatch_requires_clear_suppression_check(self):
        sent = content("msg-1")
        del sent["suppression_check"]
        self.assertFalse(self.outbox.is_valid(sent))
        sent = content("msg-1")
        sent["suppression_check"] = {"checked_at": "2026-11-30T09:00:01Z", "outcome": "suppressed", "suppression_id": "sup-1"}
        self.assertFalse(self.outbox.is_valid(sent))
        held = content("msg-2")
        held["suppression_check"] = {"checked_at": "2026-11-30T09:00:01Z", "outcome": "clear"}
        self.assertFalse(self.outbox.is_valid(held))
        held = content("msg-2")
        del held["suppression_check"]["suppression_id"]
        self.assertFalse(self.outbox.is_valid(held))
        queued = content("msg-1")
        queued["state"] = "queued"
        del queued["suppression_check"]
        self.assertTrue(self.outbox.is_valid(queued))

    def test_channel_transport_and_ledger(self):
        for change in (
            lambda m: m.update(transport="smpp"),
            lambda m: m.update(channel="push"),
            lambda m: m.update(ledger=[]),
            lambda m: m["ledger"].append({"seq": 5, "at": "2026-11-30T09:00:10Z", "event": "opened"}),
            lambda m: m.update(recipient_key="reader-address-literal"),
        ):
            bad = content("msg-1")
            change(bad)
            self.assertFalse(self.outbox.is_valid(bad), bad)
        sup = content("sup-1")
        sup["channel"] = "mail"
        sup["source"]["transport"] = "smtp"
        self.assertFalse(self.suppression.is_valid(sup), "STOP keyword is SMS only")
        sup["reason"] = "complaint"
        self.assertTrue(self.suppression.is_valid(sup))
        sup["lifted"] = {"at": "2026-11-20T00:00:00Z", "by": "operator"}
        self.assertFalse(self.suppression.is_valid(sup))


class Continuation(unittest.TestCase):
    schema = validator("compute-continuation")

    def test_every_job_declares_exactly_one_disposition(self):
        for record_id in ("job-build-1", "job-test-1", "job-render-1"):
            self.assertTrue(self.schema.is_valid(content(record_id)), record_id)
        dangling = content("job-render-1")
        del dangling["terminal_settlement"]
        self.assertFalse(self.schema.is_valid(dangling))
        both = content("job-build-1")
        both["terminal_settlement"] = content("job-render-1")["terminal_settlement"]
        self.assertFalse(self.schema.is_valid(both))
        for empty in ({}, None, {"handler_task": "review-build"}):
            bad = content("job-build-1")
            bad["continuation"] = empty
            self.assertFalse(self.schema.is_valid(bad), empty)

    def test_every_outcome_reaches_a_handler_or_settlement(self):
        partial = content("job-build-1")
        del partial["continuation"]["unaccepted_settlement"]
        self.assertFalse(self.schema.is_valid(partial), "failed build would stall the handler")
        total = content("job-test-1")
        total["continuation"]["unaccepted_settlement"] = content("job-render-1")["terminal_settlement"]
        self.assertFalse(self.schema.is_valid(total), "no outcome is left unaccepted")
        for outcome in OUTCOMES:
            bad = content("job-render-1")
            del bad["terminal_settlement"]["on_outcome"][outcome]
            self.assertFalse(self.schema.is_valid(bad), outcome)
        bad = content("job-build-1")
        bad["continuation"]["accepts"] = []
        self.assertFalse(self.schema.is_valid(bad))
        bad["continuation"]["accepts"] = ["succeeded", "succeeded"]
        self.assertFalse(self.schema.is_valid(bad))

    def test_kinds_and_goal_states(self):
        for change in (
            lambda j: j.update(job_kind="agent"),
            lambda j: j.update(goal_id="graph:other:goal"),
            lambda j: j["terminal_settlement"]["on_outcome"].update(lost="pending"),
            lambda j: j["terminal_settlement"]["on_outcome"].update(preempted="failed"),
        ):
            bad = content("job-render-1")
            change(bad)
            self.assertFalse(self.schema.is_valid(bad), bad)


if __name__ == "__main__":
    unittest.main()
