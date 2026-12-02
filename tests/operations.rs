//! Scorecard, mail/SMS outbox and compute-continuation schemas: bundle identity,
//! single-directed stored edges (no strongly connected component) and governed
//! domain-edition upgrades that introduce and then widen the bundled schemas.
use schema_registry::{digest, governance::*, Bundle, Error, Version};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

const KINDS: [&str; 4] = [
    "scorecard-snapshot",
    "comm-outbox-entry",
    "comm-suppression",
    "compute-continuation",
];
const PREDICATES: [&str; 4] = [HAS_PART, "continues-with", "suppressed-by", "supersedes"];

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
        "/tests/fixtures/operations-graph.json"
    ))
    .unwrap();
    parse_records(&bytes).unwrap()
}

#[test]
fn operations_schemas_resolve_and_bind_their_exact_bytes() {
    let b = bundle();
    for kind in KINDS {
        let d = b
            .exact(kind, Version { major: 1, minor: 0 }, None)
            .unwrap()
            .unwrap_or_else(|| panic!("missing schema {kind}"));
        assert_eq!(d.content_kind, "application/json");
        assert_eq!(d.identity.wire_id, format!("{kind}/v1"));
        let s: Value = serde_json::from_slice(&d.bytes).unwrap();
        assert_eq!(s["$id"], d.identity.wire_id);
        // Stored in canonical encoding, so the manifest pin is the edition binding.
        assert_eq!(schema_binding_digest(&s).unwrap(), d.identity.sha256);
        assert!(!d.source_ref.to_ascii_lowercase().contains("aws"));
    }
}

// ---------------------------------------------------------------- structure

fn edition_policy() -> StructurePolicy {
    StructurePolicy {
        vocabulary: Some(PREDICATES.iter().map(|p| p.to_string()).collect()),
        inverses: default_inverses(),
    }
}

#[test]
fn operations_graph_is_single_directed_with_zero_sccs() {
    let records = fixture();
    let r = verify_structure(&records, &edition_policy());
    assert!(r.ok, "{:#?}", r.violations);
    assert!(r.sccs.is_empty(), "{:?}", r.sccs);
    assert_eq!((r.records, r.edges, r.structural_edges), (13, 14, 10));
}

#[test]
fn back_edges_from_operations_records_are_refused() {
    // Each record names its goal or source in content; storing that as an edge
    // back to the parent creates a two-node component.
    for (child, back, parent) in [
        ("job-render-1", "settles", "release-build"),
        ("job-build-1", "belongs-to-goal", "release-build"),
        ("msg-1", "belongs-to", "notices"),
        ("snap-2026-11", "scored-under", "health-board"),
    ] {
        let mut records = fixture();
        let r = records.iter_mut().find(|r| r.id == child).unwrap();
        r.relations.push(Relation {
            relation: back.into(),
            target: parent.into(),
            metadata: None,
        });
        let report = verify_structure(&records, &StructurePolicy::default());
        let codes: Vec<_> = report.violations.iter().map(|v| v.code).collect();
        assert_eq!(codes, ["reverse-edge"], "{child}");
        assert_eq!(report.sccs.len(), 1, "{child}");
    }

    // A handler that points back at its job forms a component with no structural
    // edge: it is not refused, but it is listed, so the zero-SCC gate fails.
    let mut records = fixture();
    let r = records.iter_mut().find(|r| r.id == "review-build").unwrap();
    r.relations.push(Relation {
        relation: "reviews".into(),
        target: "job-build-1".into(),
        metadata: None,
    });
    let report = verify_structure(&records, &StructurePolicy::default());
    assert_eq!(report.sccs, [vec!["job-build-1", "review-build"]]);

    // Stored part-of and undeclared predicates are refused.
    let mut records = fixture();
    let r = records.iter_mut().find(|r| r.id == "sup-1").unwrap();
    r.relations.push(Relation {
        relation: PART_OF.into(),
        target: "notices".into(),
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
            "id": "operations",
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

/// A compatible later edition of every schema: a new optional field, a new
/// enumerated value and a relaxed bound, nothing newly required.
fn widened() -> BTreeMap<&'static str, Value> {
    let mut s = bundled();
    let card = s.get_mut("scorecard-snapshot").unwrap();
    card["properties"]["axis_set"]["enum"] = json!(["wave-1", "wave-2"]);
    card["properties"]["source_run"] = json!({"type": "string"});
    let outbox = s.get_mut("comm-outbox-entry").unwrap();
    outbox["properties"]["max_attempts"]["maximum"] = json!(1000);
    outbox["properties"]["locale"] = json!({"type": "string"});
    let sup = s.get_mut("comm-suppression").unwrap();
    sup["properties"]["reason"]["enum"]
        .as_array_mut()
        .unwrap()
        .push(json!("carrier_block"));
    let job = s.get_mut("compute-continuation").unwrap();
    job["properties"]["job_kind"]["enum"] = json!(["build", "test", "render", "package"]);
    job["properties"]["deadline"] = json!({"type": "string"});
    s
}

#[test]
fn governed_upgrade_introduces_then_widens_every_schema() {
    let mut f = Files::default();
    let none = BTreeMap::new();
    let base = f.edition("v1/domain.json", "1", &none);
    let v2 = f.edition("v2/domain.json", "2", &bundled());
    let required: BTreeSet<String> = PREDICATES.iter().map(|p| p.to_string()).collect();

    let r = check_edition_migration(&base, &v2, &required);
    assert!(r.ok, "{:#?}", r.violations);
    assert_eq!(r.domains[0].change, "upgraded");
    assert_eq!(r.added_bindings, {
        let mut k = KINDS.map(str::to_string).to_vec();
        k.sort();
        k
    });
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
    let mut kinds = KINDS.map(str::to_string).to_vec();
    kinds.sort();
    assert_eq!(r.rebound_kinds, kinds);

    // Re-selecting the same edition is a no-op; rolling back is refused.
    assert!(check_edition_migration(&v3, &v3, &required).ok);
    let r = check_edition_migration(&v3, &v2, &required);
    assert!(codes(&r).contains(&"domain-downgraded"), "{:?}", codes(&r));
}

#[test]
fn narrowing_any_schema_is_refused() {
    type Narrow = fn(&mut Value);
    let cases: [(&str, Narrow, &str); 6] = [
        (
            "scorecard-snapshot",
            |s| {
                s["properties"]["axes"]["properties"]
                    .as_object_mut()
                    .unwrap()
                    .remove("structural_graph");
            },
            "removes property 'structural_graph'",
        ),
        (
            "comm-outbox-entry",
            |s| s["properties"]["channel"]["enum"] = json!(["mail"]),
            "drops allowed value \"sms\"",
        ),
        (
            "comm-outbox-entry",
            |s| s["required"].as_array_mut().unwrap().push(json!("adapter")),
            "adds required field 'adapter'",
        ),
        (
            "comm-suppression",
            |s| s["properties"]["reason"]["enum"] = json!(["hard_bounce", "complaint"]),
            "drops allowed value",
        ),
        (
            "compute-continuation",
            |s| s["properties"]["job_kind"]["enum"] = json!(["build", "test"]),
            "drops allowed value \"render\"",
        ),
        (
            // A new outcome must be bound by every settlement: old records lack it.
            "compute-continuation",
            |s| {
                let o = &mut s["$defs"]["settlement"]["properties"]["on_outcome"];
                o["properties"]["preempted"] = json!({"enum": ["failed"]});
                o["required"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!("preempted"));
            },
            "$.$defs",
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
    fewer.remove("compute-continuation");
    let proposed = f.edition("b.json", "3", &fewer);
    let r = check_edition_migration(&current, &proposed, &BTreeSet::new());
    assert_eq!(codes(&r), ["binding-removed"]);
    assert_eq!(r.violations[0].subject, "compute-continuation");
}
