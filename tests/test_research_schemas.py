"""Run with jsonschema 4.x installed: python -m unittest discover -s tests."""

import json
import unittest
from pathlib import Path

from jsonschema import Draft202012Validator


BUNDLES = Path(__file__).resolve().parents[1] / "bundles"
RECORDS = {
    "study": {"question": "Which inputs make the mapping non-injective?", "scope": "Finite sets"},
    "assumption": {"statement": "Each case has three participants."},
    "hypothesis": {"statement": "Pairs recover the original groups uniquely."},
    "argument": {"statement": "Equal pair sets leave the joint grouping ambiguous."},
    "evidence": {"statement": "Two different groupings have the same pair set.", "cases": 2},
    "counterargument": {"statement": "A shared template can cause co-occurrence."},
    "lemma": {"statement": "A triple contributes exactly three pairs."},
    "theorem": {"statement": "The map from groupings to pair sets is non-injective."},
    "proof": {
        "statement": "The triple and the grouping of its three pairs map to the same output.",
        "edge_types": [{"predicate": "proves", "target": "non-injectivity"}],
    },
    "conclusion": {"statement": "A pair set alone cannot certify the joint grouping."},
    "open-question": {"question": "Which extra observable distinguishes the groupings?"},
}


def validator(name):
    schema = json.loads((BUNDLES / f"{name}-v1.schema.json").read_text(encoding="utf-8"))
    Draft202012Validator.check_schema(schema)
    return Draft202012Validator(schema)


class ResearchSchemaTests(unittest.TestCase):
    def test_native_atomic_content(self):
        for kind, record in RECORDS.items():
            with self.subTest(kind=kind):
                validator(f"research-{kind}").validate(record)
        validator("research-study").validate({"question": "What changed?"})
        validator("research-open-question").validate({"statement": "Which case is missing?"})

    def test_requires_substantive_core_text(self):
        for kind in RECORDS:
            schema = validator(f"research-{kind}")
            key = "question" if kind in {"study", "open-question"} else "statement"
            invalid = [None, {}, {"path": "results.json"}, {"children": ["claim-a"]}]
            invalid.extend({key: text} for text in (None, 3, "", " \t\n"))
            for payload in invalid:
                with self.subTest(kind=kind, payload=payload):
                    self.assertFalse(schema.is_valid(payload))

    def test_references_are_local_typed_edges(self):
        edge = {"predicate": "derives_from", "target": "case_1"}
        bad_edges = (
            "case_1",
            ["case_1"],
            [{"target": "case_1"}],
            [{"predicate": "derives_from"}],
            [{**edge, "target": "graph:other:case_1"}],
            [{**edge, "target": "case_1\n"}],
            [{**edge, "target": "a" * 121}],
            [{**edge, "predicate": "\t"}],
            [{**edge, "record": {"statement": "An inline premise"}}],
            [edge, edge],
        )
        for kind, record in RECORDS.items():
            schema = validator(f"research-{kind}")
            with self.subTest(kind=kind):
                schema.validate({**record, "edge_types": [edge]})
                for value in bad_edges:
                    self.assertFalse(schema.is_valid({**record, "edge_types": value}), value)

    def test_graph_health_label_vocabulary(self):
        schema = validator("graph-health-label")
        labels = {
            "healthy_composed",
            "overladen_god_node",
            "giant_research_report",
            "hollow_file_pointer",
        }
        self.assertCountEqual(schema.schema["enum"], labels)
        for label in labels:
            schema.validate(label)
        for label in ("composed_hub", "god_node", "review", None, ["healthy_composed"]):
            with self.subTest(label=label):
                self.assertFalse(schema.is_valid(label))
