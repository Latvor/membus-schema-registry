"""Producer-parity schema tests for compute-continuation/v2 and scorecard-snapshot/v2."""

import copy
import hashlib
import json
import unittest
from pathlib import Path

try:
    from jsonschema import Draft202012Validator
except ImportError:
    Draft202012Validator = None


ROOT = Path(__file__).resolve().parents[1]
BUNDLES = ROOT / "bundles"
FIXTURE = ROOT / "tests" / "fixtures" / "operations-graph-v2.json"
V2_KINDS = ("compute-continuation", "scorecard-snapshot")
OUTCOMES_V2 = ("succeeded", "failed", "cancelled", "timed_out", "infrastructure_failure")
COMPUTE_KINDS_V2 = ("BuildJob", "TestJob", "RenderJob", "TrainJob")


def records():
    return json.loads(FIXTURE.read_text(encoding="utf-8"))["records"]


def content(record_id):
    return copy.deepcopy(next(r["content"] for r in records() if r["id"] == record_id))


class OperationsV2Bundles(unittest.TestCase):
    def test_canonical_encoding_ids_and_manifest_pins(self):
        manifest = json.loads((BUNDLES / "manifest.json").read_text(encoding="utf-8"))
        by_wire = {e["identity"]["wire_id"]: e for e in manifest["entries"]}
        for kind in V2_KINDS:
            path = BUNDLES / f"{kind}-v2.schema.json"
            raw = path.read_bytes()
            schema = json.loads(raw)
            canonical = (json.dumps(schema, sort_keys=True, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
            with self.subTest(kind=kind):
                self.assertEqual(raw, canonical)
                self.assertEqual(schema["$id"], f"{kind}/v2")
                self.assertIn(f"{kind}/v2", by_wire)
                self.assertEqual(by_wire[f"{kind}/v2"]["identity"]["sha256"], hashlib.sha256(raw).hexdigest())

    def test_producer_vocabulary_parity(self):
        cc = json.loads((BUNDLES / "compute-continuation-v2.schema.json").read_text(encoding="utf-8"))
        self.assertEqual(tuple(cc["$defs"]["outcome"]["enum"]), OUTCOMES_V2)
        self.assertEqual(tuple(cc["properties"]["job_kind"]["enum"]), COMPUTE_KINDS_V2)

        sc = json.loads((BUNDLES / "scorecard-snapshot-v2.schema.json").read_text(encoding="utf-8"))
        partial_branch = next(
            b for b in sc["allOf"] if b["if"]["properties"]["status"]["const"] == "partial"
        )
        self.assertEqual(partial_branch["then"]["properties"]["composite"]["properties"]["score_bp"], {"type": "null"})
        self.assertEqual(partial_branch["then"]["properties"]["composite"]["properties"]["grade"], {"type": "null"})
        self.assertEqual(sc["properties"]["commit"]["type"], ["string", "null"])
        self.assertEqual(sc["properties"]["label"]["type"], ["string", "null"])

    @unittest.skipIf(Draft202012Validator is None, "jsonschema not installed")
    def test_v2_fixture_and_negative_controls(self):
        cc_val = Draft202012Validator(json.loads((BUNDLES / "compute-continuation-v2.schema.json").read_text(encoding="utf-8")))
        sc_val = Draft202012Validator(json.loads((BUNDLES / "scorecard-snapshot-v2.schema.json").read_text(encoding="utf-8")))

        # Partial scorecard with null composite and null commit/label validates; imputed composite fails.
        partial = content("snap-v2-partial")
        self.assertTrue(sc_val.is_valid(partial))
        imputed = copy.deepcopy(partial)
        imputed["composite"]["score_bp"] = 7500
        imputed["composite"]["grade"] = "C"
        self.assertFalse(sc_val.is_valid(imputed))
        self.assertTrue(sc_val.is_valid(content("snap-v2-complete")))

        # Continuation accepts infrastructure_failure and TrainJob; refuses v1 'lost'.
        job = content("job-train-v2")
        self.assertTrue(cc_val.is_valid(job))
        bad_lost = copy.deepcopy(job)
        bad_lost["continuation"]["accepts"] = ["lost"]
        self.assertFalse(cc_val.is_valid(bad_lost))


if __name__ == "__main__":
    unittest.main()
