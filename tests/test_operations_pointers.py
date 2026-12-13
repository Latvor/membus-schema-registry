"""Python twin for content-pointer/edge reconciliation checks on operations-graph.json."""

import copy
import json
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "tests" / "fixtures" / "operations-graph.json"


def json_pointer(doc, ptr):
    cur = doc
    for part in ptr.lstrip("/").split("/"):
        if isinstance(cur, dict) and part in cur:
            cur = cur[part]
        else:
            return None
    return cur


def verify_content_pointers(records, parent_fields, edge_fields, mirror_field="/edge_types"):
    structural = set()
    stored_by_record = {}
    for rec in records:
        rid = rec["id"]
        rels = set()
        for rel in rec.get("relations", []):
            rels.add((rel["relation"], rel["target"]))
            if rel["relation"] == "has-part":
                structural.add((rid, rel["target"]))
        stored_by_record[rid] = rels

    violations = []
    for rec in records:
        rid = rec["id"]
        content = rec.get("content", {})
        stored = stored_by_record[rid]
        for ptr in parent_fields:
            target = json_pointer(content, ptr)
            if isinstance(target, str) and target and (target, rid) not in structural:
                violations.append(("content-parent-mismatch", f"{rid} ({ptr})"))
        for ptr, pred in edge_fields.items():
            target = json_pointer(content, ptr)
            if isinstance(target, str) and target and (pred, target) not in stored:
                violations.append(("content-edge-missing", f"{rid} ({ptr})"))
        if mirror_field:
            mirror = json_pointer(content, mirror_field)
            if mirror is not None:
                mirrored = set()
                for item in mirror:
                    pred, target = item["predicate"], item["target"]
                    if (target, rid) in structural:
                        violations.append(("content-back-reference", f"{rid} -[{pred}]-> {target}"))
                    mirrored.add((pred, target))
                if mirrored != stored:
                    violations.append(("edge-mirror-divergence", rid))
    return sorted(set(violations))


class OperationsPointers(unittest.TestCase):
    PARENT_FIELDS = (
        "/goal_id",
        "/terminal_settlement/goal_id",
        "/continuation/unaccepted_settlement/goal_id",
    )
    EDGE_FIELDS = {
        "/continuation/handler_task": "continues-with",
        "/suppression_check/suppression_id": "suppressed-by",
    }

    def load_records(self):
        return json.loads(FIXTURE.read_text(encoding="utf-8"))["records"]

    def test_fixture_passes(self):
        self.assertEqual(
            verify_content_pointers(self.load_records(), self.PARENT_FIELDS, self.EDGE_FIELDS),
            [],
        )

    def test_mutations_produce_typed_violations(self):
        recs = self.load_records()
        next(r for r in recs if r["id"] == "job-render-1")["content"]["goal_id"] = "notices"
        codes = [c for c, _ in verify_content_pointers(recs, self.PARENT_FIELDS, self.EDGE_FIELDS)]
        self.assertEqual(codes, ["content-parent-mismatch"])

        recs = self.load_records()
        next(r for r in recs if r["id"] == "job-render-1")["content"]["edge_types"] = [
            {"predicate": "belongs-to-goal", "target": "release-build"}
        ]
        codes = [c for c, _ in verify_content_pointers(recs, self.PARENT_FIELDS, self.EDGE_FIELDS)]
        self.assertIn("content-back-reference", codes)
        self.assertIn("edge-mirror-divergence", codes)

        recs = self.load_records()
        next(r for r in recs if r["id"] == "job-test-1")["relations"] = []
        codes = [c for c, _ in verify_content_pointers(recs, self.PARENT_FIELDS, self.EDGE_FIELDS)]
        self.assertEqual(codes, ["content-edge-missing"])


if __name__ == "__main__":
    unittest.main()
