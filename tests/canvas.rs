//! Canvas presentation schemas (slices, artifact-linked figures and their region
//! selectors, product captures, zones of influence, wins and persistent
//! hotspots): bundle identity, single-directed stored edges (no strongly
//! connected component) and governed domain-edition upgrades that introduce and
//! then widen the bundled schemas.
use schema_registry::{digest, governance::*, Bundle, Error, Version};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

const KINDS: [&str; 7] = [
    "canvas-slice-contract",
    "artifact-region-selector",
    "artifact-linked-figure",
    "product-capture-bundle",
    "zone-of-influence-field",
    "delivery-win-event",
    "persistent-hotspot-alert",
];
const PREDICATES: [&str; 5] = [
    HAS_PART,
    "presents",
    "drills-down-to",
    "investigated-by",
    "replays",
];

fn bundle() -> Bundle {
    Bundle::load(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/bundles"))).unwrap()
}
fn schema(kind: &str) -> Value {
    let b = bundle();
    let d = b
        .exact(kind, Version { major: 1, minor: 0 }, None)
        .unwrap()
        .unwrap_or_else(|| panic!("missing schema {kind}"));
    serde_json::from_slice(&d.bytes).unwrap()
}
fn fixture() -> Vec<RecordRelations> {
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/canvas-graph.json"
    ))
    .unwrap();
    parse_records(&bytes).unwrap()
}

#[test]
fn canvas_schemas_resolve_and_bind_their_exact_bytes() {
    let b = bundle();
    for kind in KINDS {
        let d = b
            .exact(kind, Version { major: 1, minor: 0 }, None)
            .unwrap()
            .unwrap_or_else(|| panic!("missing schema {kind}"));
        assert_eq!(d.content_kind, "application/json");
        assert_eq!(d.identity.wire_id, format!("{kind}/v1"));
        assert_eq!(
            d.source_ref,
            format!("registry-authored:bundles/{kind}-v1.schema.json")
        );
        let s: Value = serde_json::from_slice(&d.bytes).unwrap();
        assert_eq!(s["$id"], d.identity.wire_id);
        assert_eq!(s["$schema"], "https://json-schema.org/draft/2020-12/schema");
        // Stored in canonical encoding, so the manifest pin is the edition binding.
        assert_eq!(schema_binding_digest(&s).unwrap(), d.identity.sha256);
    }
}

#[test]
fn figure_embeds_the_bundled_selector_definitions_unchanged() {
    let selector = schema("artifact-region-selector");
    let figure = schema("artifact-linked-figure");
    let defs = selector["$defs"].as_object().unwrap();
    assert_eq!(selector["$ref"], "#/$defs/selector");
    assert_eq!(defs.len(), 8);
    for (name, def) in defs {
        assert_eq!(&figure["$defs"][name], def, "{name}");
    }
    assert_eq!(
        figure["$defs"]["link"]["properties"]["selector"]["$ref"],
        "#/$defs/selector"
    );
}

// ---------------------------------------------------------------- structure

fn edition_policy() -> StructurePolicy {
    StructurePolicy {
        vocabulary: Some(PREDICATES.iter().map(|p| p.to_string()).collect()),
        inverses: default_inverses(),
    }
}

#[test]
fn canvas_graph_is_single_directed_with_zero_sccs() {
    let records = fixture();
    let r = verify_structure(&records, &edition_policy());
    assert!(r.ok, "{:#?}", r.violations);
    assert!(r.sccs.is_empty(), "{:?}", r.sccs);
    assert_eq!((r.records, r.edges, r.structural_edges), (12, 15, 11));
}

#[test]
fn back_edges_from_canvas_records_are_refused() {
    // Each record names its goal, parent slice or investigation in content;
    // storing that as an edge back to the parent creates a two-node component.
    fn with_back_edge(child: &str, back: &str) -> StructureReport {
        let mut records = fixture();
        let r = records.iter_mut().find(|r| r.id == child).unwrap();
        r.relations.push(Relation {
            relation: back.into(),
            target: "frontier-board".into(),
            metadata: None,
        });
        verify_structure(&records, &StructurePolicy::default())
    }
    for (child, back) in [
        ("zones-info", "maps"),
        ("win-ship", "celebrates"),
        ("hot-ingest", "belongs-to"),
        ("capture-landing", "captured-for"),
    ] {
        let report = with_back_edge(child, back);
        let codes: Vec<_> = report.violations.iter().map(|v| v.code).collect();
        assert_eq!(codes, ["reverse-edge"], "{child}");
        let mut scc = vec!["frontier-board", child];
        scc.sort();
        assert_eq!(report.sccs, [scc], "{child}");
    }
    // Records reached through the movement slice close a longer cycle that runs
    // through the goal's structural edges; the capture that replays the slice
    // joins the same component.
    for (child, back) in [("slice-evidence", "answers-for"), ("fig-arch", "drawn-for")] {
        let report = with_back_edge(child, back);
        let codes: Vec<_> = report.violations.iter().map(|v| v.code).collect();
        assert_eq!(codes, ["reverse-edge", "structural-cycle"], "{child}");
        let mut scc = vec!["capture-landing", "frontier-board", "slice-movement", child];
        scc.sort();
        assert_eq!(report.sccs, [scc], "{child}");
    }

    // A drill-down that points back at the slice it came from forms a component
    // with no structural edge: it is not refused, but it is listed, so the
    // zero-SCC gate fails. The drill-down names its parent in content instead.
    let mut records = fixture();
    let r = records
        .iter_mut()
        .find(|r| r.id == "slice-evidence")
        .unwrap();
    r.relations.push(Relation {
        relation: "drills-down-from".into(),
        target: "slice-movement".into(),
        metadata: None,
    });
    let report = verify_structure(&records, &StructurePolicy::default());
    assert_eq!(report.sccs, [vec!["slice-evidence", "slice-movement"]]);

    // Stored part-of and undeclared predicates are refused.
    let mut records = fixture();
    let r = records.iter_mut().find(|r| r.id == "zones-info").unwrap();
    r.relations.push(Relation {
        relation: PART_OF.into(),
        target: "frontier-board".into(),
        metadata: None,
    });
    let report = verify_structure(&records, &edition_policy());
    let codes: BTreeSet<_> = report.violations.iter().map(|v| v.code).collect();
    assert!(codes.contains("inverse-as-predicate"), "{codes:?}");
    assert!(codes.contains("undeclared-predicate"), "{codes:?}");
}

// ---------------------------------------------------------------- editions

#[derive(Default)]
struct Files(BTreeMap<String, Vec<u8>>);
impl Files {
    fn domain(&mut self, path: &str, version: &str, schemas: &BTreeMap<&str, Value>) -> Value {
        let doc = json!({
            "format": "managed-ai-domain/1",
            "id": "canvas",
            "version": version,
            "relation_vocabulary": {"predicates": PREDICATES, "provenance_self_loop_relations": []},
            "schemas": schemas,
        });
        let bytes = serde_json::to_vec_pretty(&doc).unwrap();
        let pin = json!({"path": path, "sha256": digest(&bytes)});
        self.0.insert(path.into(), bytes);
        pin
    }
    fn system(&self, pin: Value, schemas: &BTreeMap<&str, Value>) -> SystemEdition {
        let bindings: Map<String, Value> = schemas
            .iter()
            .map(|(k, s)| (k.to_string(), json!(schema_binding_digest(s).unwrap())))
            .collect();
        let doc = json!({
            "format": "g60-agent-system/0.1",
            "instance_id": "ws",
            "backend": {"type": "membus-v2", "namespace": "ws", "mode": "primary"},
            "store_schema": "managed-ai-store/1",
            "core_version": "0.4.2",
            "domains": [pin],
            "schema_bindings": bindings,
        });
        SystemEdition::resolve(
            PathBuf::from("system.json"),
            doc.as_object().unwrap().clone(),
            |p| self.0.get(p).cloned().ok_or(Error::DocumentUnavailable),
        )
    }
    fn edition(
        &mut self,
        path: &str,
        version: &str,
        schemas: &BTreeMap<&str, Value>,
    ) -> SystemEdition {
        let pin = self.domain(path, version, schemas);
        self.system(pin, schemas)
    }
}
fn bundled() -> BTreeMap<&'static str, Value> {
    KINDS.iter().map(|k| (*k, schema(k))).collect()
}
fn codes(r: &EditionReport) -> Vec<&'static str> {
    r.violations.iter().map(|v| v.code).collect()
}
fn push(v: &mut Value, x: Value) {
    v.as_array_mut().unwrap().push(x);
}

/// A compatible later edition of every schema: new optional fields, new
/// enumerated values and relaxed bounds, nothing newly required.
fn widened() -> BTreeMap<&'static str, Value> {
    let mut s = bundled();
    let slice = s.get_mut("canvas-slice-contract").unwrap();
    push(
        &mut slice["properties"]["representation"]["enum"],
        json!("storyboard"),
    );
    slice["properties"]["locale"] = json!({"type": "string"});
    // The selector's constraints live in $defs; a later edition may restate its
    // description without changing what it accepts.
    let selector = s.get_mut("artifact-region-selector").unwrap();
    selector["description"] = json!("Fine logical selector over one artifact region.");
    let figure = s.get_mut("artifact-linked-figure").unwrap();
    push(
        &mut figure["properties"]["aspect"]["enum"],
        json!("performance"),
    );
    figure["properties"]["elements"]["maxItems"] = json!(8192);
    let capture = s.get_mut("product-capture-bundle").unwrap();
    push(
        &mut capture["properties"]["surfaces"]["items"]["enum"],
        json!("docs"),
    );
    capture["properties"]["locale"] = json!({"type": "string"});
    let zones = s.get_mut("zone-of-influence-field").unwrap();
    zones["properties"]["method_ref"] = json!({"type": "string"});
    let win = s.get_mut("delivery-win-event").unwrap();
    push(
        &mut win["properties"]["kind"]["enum"],
        json!("milestone_reached"),
    );
    win["properties"]["summary"]["maxLength"] = json!(500);
    let hot = s.get_mut("persistent-hotspot-alert").unwrap();
    push(
        &mut hot["properties"]["hotspot"]["properties"]["region_kind"]["enum"],
        json!("file"),
    );
    push(
        &mut hot["properties"]["trend"]["enum"],
        json!("oscillating"),
    );
    s
}

#[test]
fn governed_upgrade_introduces_then_widens_every_schema() {
    let mut f = Files::default();
    let none = BTreeMap::new();
    let base = f.edition("v1/domain.json", "1", &none);
    let v2 = f.edition("v2/domain.json", "2", &bundled());
    let required: BTreeSet<String> = PREDICATES.iter().map(|p| p.to_string()).collect();
    let mut kinds = KINDS.map(str::to_string).to_vec();
    kinds.sort();

    let r = check_edition_migration(&base, &v2, &required);
    assert!(r.ok, "{:#?}", r.violations);
    assert_eq!(r.domains[0].change, "upgraded");
    assert_eq!(r.added_bindings, kinds);
    assert_eq!(r.structural_predicates_governed, [HAS_PART]);
    // The bound digest is the manifest pin of the bundled document.
    let b = bundle();
    for (kind, digest) in v2.bindings() {
        let d = b
            .exact(&kind, Version { major: 1, minor: 0 }, None)
            .unwrap()
            .unwrap();
        assert_eq!(digest, d.identity.sha256, "{kind}");
    }

    let v3 = f.edition("v3/domain.json", "2.1", &widened());
    let r = check_edition_migration(&v2, &v3, &required);
    assert!(r.ok, "{:#?}", r.violations);
    assert_eq!(r.rebound_kinds, kinds);

    // Re-selecting the same edition is a no-op; rolling back is refused.
    assert!(check_edition_migration(&v3, &v3, &required).ok);
    let r = check_edition_migration(&v3, &v2, &required);
    assert!(codes(&r).contains(&"domain-downgraded"), "{:?}", codes(&r));
}

#[test]
fn narrowing_any_schema_is_refused() {
    type Narrow = fn(&mut Value);
    let cases: [(&str, Narrow, &str); 10] = [
        (
            "canvas-slice-contract",
            |s| s["properties"]["follow_ups"]["maxItems"] = json!(1),
            "lowers an upper bound",
        ),
        (
            "canvas-slice-contract",
            |s| {
                s["properties"]["layout"]["properties"]["goal_placement"]["enum"] =
                    json!(["goal_anchor"])
            },
            "drops allowed value \"not_shown\"",
        ),
        (
            "canvas-slice-contract",
            |s| push(&mut s["required"], json!("preset")),
            "adds required field 'preset'",
        ),
        (
            // Tightening a selector branch is a $defs change the checker cannot
            // prove compatible.
            "artifact-region-selector",
            |s| {
                s["$defs"]["selector_code"]["properties"]["lines"]["properties"]["start"]
                    ["minimum"] = json!(2)
            },
            "$.$defs",
        ),
        (
            "artifact-linked-figure",
            |s| {
                let e = &mut s["properties"]["toolkit"]["enum"];
                e.as_array_mut().unwrap().retain(|x| x != "cross_modal");
            },
            "drops allowed value \"cross_modal\"",
        ),
        (
            "product-capture-bundle",
            |s| s["properties"]["surfaces"]["items"]["enum"] = json!(["landing"]),
            "drops allowed value \"product_page\"",
        ),
        (
            "zone-of-influence-field",
            |s| s["properties"]["zones"]["minItems"] = json!(2),
            "raises a lower bound",
        ),
        (
            "delivery-win-event",
            |s| {
                s["properties"]
                    .as_object_mut()
                    .unwrap()
                    .remove("anticipation");
            },
            "removes property 'anticipation'",
        ),
        (
            "persistent-hotspot-alert",
            |s| s["properties"]["human_action"]["enum"] = json!(["none"]),
            "drops allowed value \"optional_inspection\"",
        ),
        (
            "persistent-hotspot-alert",
            |s| {
                s["properties"]["cooling_streak"]["properties"]["windows_without_cooling"]
                    ["minimum"] = json!(3)
            },
            "raises a lower bound",
        ),
    ];
    for (kind, narrow, expect) in cases {
        let mut f = Files::default();
        let current = f.edition("a.json", "2", &bundled());
        let mut next = bundled();
        narrow(next.get_mut(kind).unwrap());
        let proposed = f.edition("b.json", "3", &next);
        let r = check_edition_migration(&current, &proposed, &BTreeSet::new());
        assert!(!r.ok, "{kind}: {expect}");
        assert!(
            r.violations
                .iter()
                .all(|v| v.code == "schema-incompatible" && v.subject == kind),
            "{kind}: {:#?}",
            r.violations
        );
        assert!(
            r.violations.iter().any(|v| v.detail.contains(expect)),
            "{kind}: expected {expect}, got {:#?}",
            r.violations
        );
    }
}

#[test]
fn dropping_a_bound_schema_is_refused() {
    let mut f = Files::default();
    let current = f.edition("a.json", "2", &bundled());
    let mut fewer = bundled();
    fewer.remove("artifact-region-selector");
    let proposed = f.edition("b.json", "3", &fewer);
    let r = check_edition_migration(&current, &proposed, &BTreeSet::new());
    assert_eq!(codes(&r), ["binding-removed"]);
    assert_eq!(r.violations[0].subject, "artifact-region-selector");
}
