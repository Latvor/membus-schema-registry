"""Run with jsonschema 4.x installed: python -m unittest discover -s tests."""

import copy
import json
import unittest
from pathlib import Path

from jsonschema import Draft202012Validator


ROOT = Path(__file__).resolve().parents[1]
BUNDLES = ROOT / "bundles"
FIXTURE = ROOT / "tests" / "fixtures" / "canvas-graph.json"
KINDS = (
    "canvas-slice-contract",
    "artifact-region-selector",
    "artifact-linked-figure",
    "product-capture-bundle",
    "zone-of-influence-field",
    "delivery-win-event",
    "persistent-hotspot-alert",
)
MODALITIES = ("code", "scene", "model_3d", "image", "manuscript")
DIGEST = "ab" * 32


def validator(kind):
    schema = json.loads((BUNDLES / f"{kind}-v1.schema.json").read_text(encoding="utf-8"))
    Draft202012Validator.check_schema(schema)
    return Draft202012Validator(schema)


def records():
    return json.loads(FIXTURE.read_text(encoding="utf-8"))["records"]


def content(record_id):
    return copy.deepcopy(next(r["content"] for r in records() if r["id"] == record_id))


def selectors():
    """One fresh fixture selector per modality, taken from the figures."""
    found = {}
    for figure in ("fig-arch", "fig-adaptation"):
        for element in content(figure)["elements"]:
            for link in element["links"]:
                if link["selector"]["anchor_status"]["state"] == "fresh":
                    found.setdefault(link["selector"]["modality"], link["selector"])
    return {m: copy.deepcopy(found[m]) for m in MODALITIES}


def changed(base, change):
    bad = copy.deepcopy(base)
    change(bad)
    return bad


class Bundled(unittest.TestCase):
    def test_canonical_encoding_and_ids(self):
        manifest = json.loads((BUNDLES / "manifest.json").read_text(encoding="utf-8"))
        files = {e["file"] for e in manifest["entries"]}
        for kind in KINDS:
            path = BUNDLES / f"{kind}-v1.schema.json"
            raw = path.read_bytes()
            schema = json.loads(raw)
            canonical = json.dumps(schema, sort_keys=True, indent=2, ensure_ascii=False) + "\n"
            with self.subTest(kind=kind):
                self.assertEqual(raw, canonical.encode("utf-8"))
                self.assertEqual(schema["$id"], f"{kind}/v1")
                self.assertIn(path.name, files)

    def test_fixture_records_validate(self):
        seen = set()
        for record in records():
            if record["kind"] in KINDS:
                seen.add(record["kind"])
                with self.subTest(record=record["id"]):
                    validator(record["kind"]).validate(record["content"])
        self.assertEqual(seen, set(KINDS))
        self.assertEqual(set(selectors()), set(MODALITIES))

    def test_figure_embeds_selector_definitions(self):
        selector = validator("artifact-region-selector").schema
        figure = validator("artifact-linked-figure").schema
        for name, definition in selector["$defs"].items():
            with self.subTest(definition=name):
                self.assertEqual(figure["$defs"][name], definition)

    def test_stored_inverse_and_malformed_edges_refused(self):
        bad_edges = (
            [{"predicate": "part-of", "target": "goal"}],
            [{"predicate": "Has-Part", "target": "goal"}],
            [{"predicate": "has-part", "target": "graph:other:goal"}],
            [{"predicate": "has-part"}],
        )
        samples = {
            "canvas-slice-contract": "slice-movement",
            "artifact-linked-figure": "fig-arch",
            "product-capture-bundle": "capture-landing",
            "zone-of-influence-field": "zones-info",
            "delivery-win-event": "win-ship",
            "persistent-hotspot-alert": "hot-ingest",
        }
        for kind, record_id in samples.items():
            schema = validator(kind)
            for edges in bad_edges:
                with self.subTest(kind=kind, edges=edges):
                    self.assertFalse(schema.is_valid({**content(record_id), "edge_types": edges}))


class CanvasSlice(unittest.TestCase):
    schema = validator("canvas-slice-contract")

    def test_goal_anchor_placement_refuses_center_pinning(self):
        base = content("slice-movement")
        self.assertEqual(base["layout"]["goal_placement"], "goal_anchor")
        center_pins = (
            lambda s: s["layout"]["goal_anchors"][0].update(ring="center"),
            lambda s: s["layout"]["goal_anchors"][0].update(radius_bp=0),
            lambda s: s["layout"]["goal_anchors"][0].update(radius_bp=7999),
            lambda s: s["layout"]["goal_anchors"][0].update(pin="center"),
            lambda s: s["layout"]["goal_anchors"][0].pop("ring"),
            lambda s: s["layout"]["goal_anchors"][0].pop("radius_bp"),
            lambda s: s["layout"]["goal_anchors"].append(
                {"target_id": "apex", "target_kind": "goal", "ring": "center", "radius_bp": 0, "bearing_mdeg": 0}
            ),
            lambda s: s["layout"].update(goal_placement="center"),
            lambda s: s["layout"].update(goal_placement="center_pinned"),
            lambda s: s["layout"].update(goal_anchors=[]),
            lambda s: s["layout"].pop("goal_anchors"),
        )
        for change in center_pins:
            bad = changed(base, change)
            self.assertFalse(self.schema.is_valid(bad), bad["layout"])
        edge = changed(base, lambda s: s["layout"]["goal_anchors"][0].update(radius_bp=8000))
        self.assertTrue(self.schema.is_valid(edge))

    def test_unshown_goals_carry_no_anchors(self):
        evidence = content("slice-evidence")
        self.assertTrue(self.schema.is_valid(evidence))
        evidence["layout"]["goal_anchors"] = content("slice-movement")["layout"]["goal_anchors"]
        self.assertFalse(self.schema.is_valid(evidence))

    def test_at_most_two_binary_follow_ups(self):
        base = content("slice-movement")
        choice = base["follow_ups"][0]
        for change in (
            lambda s: s["follow_ups"].append(copy.deepcopy(choice)),
            lambda s: s["follow_ups"][0]["options"].pop(),
            lambda s: s["follow_ups"][0]["options"].append({"label": "Both", "leads_to": {"preset": "health_hotspots"}}),
            lambda s: s["follow_ups"][0]["options"].__setitem__(1, copy.deepcopy(choice["options"][0])),
            lambda s: s["follow_ups"][0]["options"][0].update(label=" "),
            lambda s: s["follow_ups"][0]["options"][0].update(leads_to={}),
            lambda s: s["follow_ups"][0]["options"][0].update(leads_to={"query": "MATCH (n) RETURN n"}),
            lambda s: s.pop("follow_ups"),
        ):
            self.assertFalse(self.schema.is_valid(changed(base, change)))
        none = changed(base, lambda s: s.update(follow_ups=[]))
        self.assertTrue(self.schema.is_valid(none))

    def test_movement_altitude_and_drill_down(self):
        base = content("slice-movement")
        for change in (
            lambda s: s.pop("movement_signals"),
            lambda s: s.update(movement_signals=[]),
            lambda s: s.update(movement_signals=["raw_derivation"]),
            lambda s: s.update(altitude="detail"),
            # A human evidence slice must be a drill-down from another slice.
            lambda s: s.update(altitude="evidence"),
        ):
            self.assertFalse(self.schema.is_valid(changed(base, change)))
        agent = changed(base, lambda s: s.update(audience="agent", altitude="evidence"))
        self.assertTrue(self.schema.is_valid(agent))
        drill = content("slice-evidence")
        del drill["drill_down_of"]
        self.assertFalse(self.schema.is_valid(drill))

    def test_raw_dumps_only_on_explicit_request(self):
        evidence = content("slice-evidence")
        for change in (
            lambda s: s.pop("raw_requested"),
            lambda s: s.update(raw_requested=False),
            lambda s: s.update(representation="raw_text", raw_requested=False),
            lambda s: s.update(altitude="movement", movement_signals=["revision"]),
        ):
            self.assertFalse(self.schema.is_valid(changed(evidence, change)))
        movement = changed(content("slice-movement"), lambda s: s.update(representation="raw_text"))
        self.assertFalse(self.schema.is_valid(movement))

    def test_agent_compiles_the_query(self):
        base = content("slice-movement")
        for change in (
            lambda s: s["compiled_query"].update(authored_by="human"),
            lambda s: s["compiled_query"].pop("query_digest"),
            lambda s: s["compiled_query"].update(text="MATCH (n) RETURN n"),
            lambda s: s.update(question={"text": "", "asked_at": "2026-12-01T09:00:00Z"}),
            lambda s: s.update(preset="custom_query"),
        ):
            self.assertFalse(self.schema.is_valid(changed(base, change)))

    def test_maturity_states_are_visually_distinct(self):
        base = content("slice-movement")
        for legend in (
            ["solid", "solid", "dashed", "ghosted"],
            ["solid", "outlined", "dashed"],
            ["solid", "outlined", "dashed", "ghosted", "hatched"],
            ["solid", "outlined", "dashed", "neon"],
        ):
            self.assertFalse(self.schema.is_valid(changed(base, lambda s: s.update(maturity_legend=legend))), legend)


class RegionSelector(unittest.TestCase):
    schema = validator("artifact-region-selector")

    def test_every_modality_validates(self):
        for modality, sel in selectors().items():
            with self.subTest(modality=modality):
                self.schema.validate(sel)

    def test_empty_and_ungrounded_selectors_refused(self):
        for empty in ({}, None, [], "", {"modality": "code"}, {"artifact": {"artifact_id": "a", "content_digest": DIGEST}}):
            self.assertFalse(self.schema.is_valid(empty), empty)
        logical = {
            "code": "symbol_path", "scene": "shot_id", "model_3d": "node_path",
            "image": "layer_path", "manuscript": "chapter_id",
        }
        physical = {"code": "lines", "scene": "timecode", "model_3d": "element", "image": "mask", "manuscript": "passage"}
        for modality, sel in selectors().items():
            cases = [
                lambda s: s.pop("artifact"),
                lambda s: s.pop("anchor_status"),
                lambda s: s["artifact"].pop("content_digest"),
                lambda s: s["artifact"].update(content_digest=""),
                lambda s: s["artifact"].update(content_digest="HEAD"),
                lambda s: s["artifact"].update(artifact_id=""),
                lambda s: s.pop(logical[modality]),
                lambda s: s.pop(physical[modality]),
                lambda s: s.update(modality="audio"),
                lambda s: s.update(extra="x"),
            ]
            value = sel[logical[modality]]
            cases.append(lambda s: s.update({logical[modality]: [] if isinstance(value, list) else " "}))
            if isinstance(value, list):
                cases.append(lambda s: s.update({logical[modality]: [""]}))
            for change in cases:
                with self.subTest(modality=modality):
                    self.assertFalse(self.schema.is_valid(changed(sel, change)))

    def test_modalities_do_not_mix(self):
        sel = selectors()
        self.assertFalse(self.schema.is_valid({**sel["code"], "modality": "scene"}))
        self.assertFalse(self.schema.is_valid({**sel["scene"], "lines": {"start": 1, "end": 2}}))

    def test_code_paths_stay_repository_relative(self):
        code = selectors()["code"]
        drive_qualified = "C" + ":/repo/src/a.rs"
        for path in ("/etc/passwd", drive_qualified, "src\\a.rs", "../a.rs", "src/../../a.rs", "", " src/a.rs"):
            self.assertFalse(self.schema.is_valid({**code, "path": path}), path)
        for path in ("src/a.rs", "a.rs", ".github/workflows/ci.yml", "src/..rs"):
            self.assertTrue(self.schema.is_valid({**code, "path": path}), path)

    def test_regions_are_never_empty(self):
        sel = selectors()
        for change in (
            lambda s: s["roi"].update(w_bp=0),
            lambda s: s["roi"].update(x_bp=10001),
            lambda s: s["timecode"].update(end_ms=0),
        ):
            self.assertFalse(self.schema.is_valid(changed(sel["scene"], change)))
        image = sel["image"]
        for mask in (
            {"kind": "polygon", "ring": [[0, 0], [1, 1]]},
            {"kind": "rect", "box": {"x_bp": 0, "y_bp": 0, "w_bp": 0, "h_bp": 10}},
            {"kind": "bitmap"},
            {"kind": "bitmap", "mask_digest": DIGEST, "ring": [[0, 0], [1, 1], [2, 0]]},
        ):
            self.assertFalse(self.schema.is_valid({**image, "mask": mask}), mask)
        for change in (
            lambda s: s["lines"].update(start=0),
            lambda s: s.update(ast_kind="anything"),
        ):
            self.assertFalse(self.schema.is_valid(changed(sel["code"], change)))
        self.assertFalse(self.schema.is_valid(changed(sel["manuscript"], lambda s: s["passage"].update(first_paragraph=0))))

    def test_staleness_is_reported_deterministically(self):
        code = selectors()["code"]
        status = code["anchor_status"]
        for bad in (
            {**status, "state": "stale"},
            {**status, "state": "relocated"},
            {**status, "stale_reason": "content_changed"},
            {**status, "relocated_from": DIGEST},
            {**status, "state": "stale", "stale_reason": "guessed"},
            {"state": "fresh"},
        ):
            self.assertFalse(self.schema.is_valid({**code, "anchor_status": bad}), bad)
        for good in (
            {**status, "state": "stale", "stale_reason": "artifact_removed"},
            {**status, "state": "relocated", "relocated_from": DIGEST},
        ):
            self.assertTrue(self.schema.is_valid({**code, "anchor_status": good}), good)


class LinkedFigure(unittest.TestCase):
    schema = validator("artifact-linked-figure")

    def test_every_element_links_to_a_grounded_region(self):
        base = content("fig-arch")
        for change in (
            lambda f: f.update(elements=[]),
            lambda f: f["elements"][0].update(links=[]),
            lambda f: f["elements"][0].pop("links"),
            lambda f: f["elements"][0]["links"][0].update(selector={}),
            lambda f: f["elements"][0]["links"][0]["selector"].pop("artifact"),
            lambda f: f["elements"][0]["links"][0]["selector"].update(symbol_path=[]),
            lambda f: f["elements"][0]["links"][0].update(relation="mentions"),
            lambda f: f["elements"][0]["links"][0].pop("relation"),
        ):
            self.assertFalse(self.schema.is_valid(changed(base, change)))

    def test_element_roles(self):
        base = content("fig-arch")
        for change in (
            lambda f: f["elements"][3].pop("to"),
            lambda f: f["elements"][0].update({"from": "flush"}),
            lambda f: f["elements"][4].pop("members"),
            lambda f: f["elements"][4].update(members=[]),
            lambda f: f["elements"][0].update(members=["flush"]),
            lambda f: f["elements"][0].update(role="arrow"),
        ):
            self.assertFalse(self.schema.is_valid(changed(base, change)))

    def test_toolkit_admits_its_own_modality(self):
        sel = selectors()
        code = content("fig-arch")
        self.assertEqual(code["toolkit"], "codebase")
        code["elements"][0]["links"].append({"relation": "explains", "selector": sel["scene"]})
        self.assertFalse(self.schema.is_valid(code))
        code["toolkit"] = "cross_modal"
        self.assertTrue(self.schema.is_valid(code))
        for toolkit, modality in (("scene", "scene"), ("model_3d", "model_3d"), ("image", "image"), ("manuscript", "manuscript")):
            figure = content("fig-arch")
            figure["toolkit"] = toolkit
            self.assertFalse(self.schema.is_valid(figure), toolkit)
            for element in figure["elements"]:
                element["links"] = [{"relation": "backs", "selector": copy.deepcopy(sel[modality])}]
            self.assertTrue(self.schema.is_valid(figure), toolkit)

    def test_required_framing(self):
        base = content("fig-adaptation")
        for field in ("figure_id", "title", "toolkit", "aspect", "composed_by", "composed_at", "projection_digest", "elements"):
            bad = changed(base, lambda f: f.pop(field))
            self.assertFalse(self.schema.is_valid(bad), field)
        self.assertFalse(self.schema.is_valid(changed(base, lambda f: f.update(aspect="vibes"))))


class ProductCapture(unittest.TestCase):
    schema = validator("product-capture-bundle")

    def test_captures_come_from_the_product_at_a_pinned_commit(self):
        base = content("capture-landing")
        for change in (
            lambda b: b.update(origin="design_mock"),
            lambda b: b.pop("origin"),
            lambda b: b["provenance"].pop("commit"),
            lambda b: b["provenance"].update(commit="HEAD"),
            lambda b: b["provenance"].update(commit="0123abc"),
            lambda b: b["provenance"].pop("build_digest"),
            lambda b: b.pop("manifest_digest"),
            lambda b: b["captures"][0]["media"].update(digest="not-a-digest"),
            lambda b: b["captures"][0]["media"].pop("digest"),
            lambda b: b["captures"][0]["media"].update(byte_length=0),
            lambda b: b.update(captures=[]),
            lambda b: b.update(workspace_data="customer"),
            lambda b: b.update(surfaces=[]),
            lambda b: b.update(surfaces=["landing", "landing"]),
        ):
            self.assertFalse(self.schema.is_valid(changed(base, change)))
        full = changed(base, lambda b: b["provenance"].update(commit="c" * 64))
        self.assertTrue(self.schema.is_valid(full))

    def test_kinds_match_media_and_replay_needs_no_sign_in(self):
        base = content("capture-landing")
        for change in (
            lambda b: b["captures"][0]["media"].update(media_type="video/webm"),
            lambda b: b["captures"][0].update(duration_ms=100),
            lambda b: b["captures"][1].pop("duration_ms"),
            lambda b: b["captures"][1]["media"].update(media_type="image/png"),
            lambda b: b["captures"][1].update(replay=copy.deepcopy(base["captures"][2]["replay"])),
            lambda b: b["captures"][2].pop("replay"),
            lambda b: b["captures"][2]["replay"].update(requires_sign_in=True),
            lambda b: b["captures"][2]["replay"].update(event_count=0),
        ):
            self.assertFalse(self.schema.is_valid(changed(base, change)))

    def test_tour_hooks(self):
        base = content("capture-landing")
        for change in (
            lambda b: b.update(tour_hooks=[]),
            lambda b: b["tour_hooks"][1].pop("branch"),
            lambda b: b["tour_hooks"][1]["branch"].update(options=["Hotspot"]),
            lambda b: b["tour_hooks"][1]["branch"].update(options=["Hotspot", "Win", "Both"]),
            lambda b: b["tour_hooks"][1]["branch"].update(options=["Hotspot", "Hotspot"]),
            lambda b: b["tour_hooks"][2].update(branch=copy.deepcopy(base["tour_hooks"][1]["branch"])),
            lambda b: b["tour_hooks"][0].pop("after_ms"),
            lambda b: b["tour_hooks"][2].update(after_ms=10),
            lambda b: b["tour_hooks"][0].update(transition="teleport"),
            lambda b: b["tour_hooks"][0].update(destination="signup"),
        ):
            self.assertFalse(self.schema.is_valid(changed(base, change)))


class ZoneOfInfluence(unittest.TestCase):
    schema = validator("zone-of-influence-field")

    def test_aggregate_contours_overlap_and_honesty_boundary(self):
        base = content("zones-info")
        for change in (
            lambda z: z.pop("honesty_boundary"),
            lambda z: z["honesty_boundary"].update(outside="extrapolated"),
            lambda z: z["honesty_boundary"].update(ring=[[0, 0], [1, 1]]),
            lambda z: z["honesty_boundary"].pop("observed_coverage_bp"),
            lambda z: z.pop("overlap_score_bp"),
            lambda z: z.update(overlap_score_bp=10001),
            lambda z: z["overlaps"][0].update(zones=["z-ingest", "z-ingest"]),
            lambda z: z["overlaps"][0].update(zones=["z-ingest"]),
            lambda z: z["zones"][0].update(member_count=1),
            lambda z: z["zones"][0].update(contours=[]),
            lambda z: z["zones"][0]["contours"][0].update(ring=[[0, 0], [1, 1]]),
            lambda z: z["zones"][0]["contours"][0].update(ring=[[0, 0], [1, 1], [2, 0, 5]]),
            lambda z: z["zones"][0]["contours"][0].update(basis="guessed"),
            lambda z: z["zones"][0]["contours"][0].update(level_bp=0),
            lambda z: z.update(granularity="node"),
            lambda z: z.update(view="landing"),
        ):
            self.assertFalse(self.schema.is_valid(changed(base, change)))


class WinsAndHotspots(unittest.TestCase):
    win = validator("delivery-win-event")
    hotspot = validator("persistent-hotspot-alert")

    def test_wins_are_evidenced(self):
        for record_id in ("win-ship", "win-health"):
            self.assertTrue(self.win.is_valid(content(record_id)), record_id)
        for record_id, change in (
            ("win-ship", lambda w: w.update(evidence=[])),
            ("win-ship", lambda w: w["evidence"][0].pop("digest")),
            ("win-ship", lambda w: w["anticipation"].update(anticipation_ratio_bp=10001)),
            ("win-ship", lambda w: w["anticipation"].pop("next_delivery_id")),
            ("win-ship", lambda w: w.update(kind="claimed")),
            ("win-health", lambda w: w.pop("health_delta")),
            ("win-health", lambda w: w["health_delta"].update(delta_bp=0)),
            ("win-health", lambda w: w["health_delta"].update(delta_bp=-600)),
            ("win-health", lambda w: w.update(summary="")),
        ):
            self.assertFalse(self.win.is_valid(changed(content(record_id), change)), record_id)

    def test_stubborn_hotspots_are_investigated_automatically(self):
        base = content("hot-ingest")
        for change in (
            lambda h: h.pop("investigation"),
            lambda h: h["investigation"].update(trigger="manual"),
            lambda h: h["investigation"].pop("investigation_id"),
            lambda h: h["investigation"].update(state="concluded"),
            lambda h: h["investigation"].update(finding_id="finding-1"),
            lambda h: h.update(human_action="required"),
            lambda h: h["cooling_streak"].update(windows_without_cooling=1),
            lambda h: h["cooling_streak"].update(window_seconds=0),
            lambda h: h.pop("cooling_streak"),
            lambda h: h.update(trend="unknown"),
            lambda h: h["hotspot"].update(heat_bp=12000),
        ):
            self.assertFalse(self.hotspot.is_valid(changed(base, change)))
        done = changed(base, lambda h: h["investigation"].update(state="concluded", finding_id="finding-1"))
        self.assertTrue(self.hotspot.is_valid(done))
        inspect = changed(base, lambda h: h.update(human_action="optional_inspection"))
        self.assertTrue(self.hotspot.is_valid(inspect))


if __name__ == "__main__":
    unittest.main()
