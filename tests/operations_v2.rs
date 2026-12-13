//! Producer-parity v2 bundle tests for `compute-continuation/v2` and
//! `scorecard-snapshot/v2`, preserving v1 immutability and governed additive upgrades.
use schema_registry::{digest, governance::*, Bundle, Error, Version};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

const V2_FAMILIES: [&str; 2] = ["compute-continuation", "scorecard-snapshot"];
const PREDICATES: [&str; 4] = [HAS_PART, "continues-with", "suppressed-by", "supersedes"];

fn bundle() -> Bundle {
    Bundle::load(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/bundles"))).unwrap()
}

fn load_version(family: &str, major: u32) -> (String, Value) {
    let b = bundle();
    let d = b
        .exact(family, Version { major, minor: 0 }, None)
        .unwrap()
        .unwrap_or_else(|| panic!("missing {family}/v{major}"));
    let s: Value = serde_json::from_slice(&d.bytes).unwrap();
    (d.identity.sha256.clone(), s)
}

#[derive(Default)]
struct Files(BTreeMap<String, Vec<u8>>);

impl Files {
    fn edition(&mut self, path: &str, version: &str, schemas: &BTreeMap<String, Value>) -> SystemEdition {
        let doc = json!({
            "format": "managed-ai-domain/1",
            "id": "operations",
            "version": version,
            "relation_vocabulary": {"predicates": PREDICATES, "provenance_self_loop_relations": []},
            "schemas": schemas
        });
        let bytes = serde_json::to_vec_pretty(&doc).unwrap();
        let pin = json!({"path": path, "sha256": digest(&bytes)});
        self.0.insert(path.into(), bytes);
        let bindings: Map<String, Value> = schemas
            .iter()
            .map(|(k, s)| (k.clone(), json!(schema_binding_digest(s).unwrap())))
            .collect();
        let sys = json!({
            "format": "g60-agent-system/0.1",
            "instance_id": "ws",
            "backend": {"type": "membus-v2", "namespace": "ws", "mode": "primary"},
            "store_schema": "managed-ai-store/1",
            "core_version": "0.4.2",
            "domains": [pin],
            "schema_bindings": bindings
        });
        SystemEdition::resolve(
            PathBuf::from("system.json"),
            sys.as_object().unwrap().clone(),
            |p| self.0.get(p).cloned().ok_or(Error::DocumentUnavailable),
        )
    }
}

#[test]
fn operations_v2_schemas_resolve_and_bind_exact_bytes_while_v1_stays_immutable() {
    let b = bundle();
    for family in V2_FAMILIES {
        let d1 = b
            .exact(family, Version { major: 1, minor: 0 }, None)
            .unwrap()
            .unwrap();
        let d2 = b
            .exact(family, Version { major: 2, minor: 0 }, None)
            .unwrap()
            .unwrap();
        assert_eq!(d1.identity.wire_id, format!("{family}/v1"));
        assert_eq!(d2.identity.wire_id, format!("{family}/v2"));
        assert_ne!(d1.identity.sha256, d2.identity.sha256);

        let s2: Value = serde_json::from_slice(&d2.bytes).unwrap();
        assert_eq!(s2["$id"], d2.identity.wire_id);
        // Stored in canonical encoding, so manifest pin equals schema_binding_digest.
        assert_eq!(schema_binding_digest(&s2).unwrap(), d2.identity.sha256);
    }

    // P1: compute-continuation/v2 outcomes and ComputeKind match authoritative producer sets.
    let (_, cc_v2) = load_version("compute-continuation", 2);
    assert_eq!(
        cc_v2["$defs"]["outcome"]["enum"],
        json!([
            "succeeded",
            "failed",
            "cancelled",
            "timed_out",
            "infrastructure_failure"
        ])
    );
    assert_eq!(
        cc_v2["properties"]["job_kind"]["enum"],
        json!(["BuildJob", "TestJob", "RenderJob", "TrainJob"])
    );
}

#[test]
fn additive_upgrade_keeps_v1_alongside_v2_while_dropping_or_rebinding_v1_is_refused() {
    let (_, cc_v1) = load_version("compute-continuation", 1);
    let (_, cc_v2) = load_version("compute-continuation", 2);
    let (_, sc_v1) = load_version("scorecard-snapshot", 1);
    let (_, sc_v2) = load_version("scorecard-snapshot", 2);

    let mut f = Files::default();
    let v1_only = BTreeMap::from([
        ("compute-continuation".to_string(), cc_v1.clone()),
        ("scorecard-snapshot".to_string(), sc_v1.clone()),
    ]);
    let v1_and_v2 = BTreeMap::from([
        ("compute-continuation".to_string(), cc_v1.clone()),
        ("scorecard-snapshot".to_string(), sc_v1.clone()),
        ("compute-continuation-v2".to_string(), cc_v2.clone()),
        ("scorecard-snapshot-v2".to_string(), sc_v2.clone()),
    ]);
    let v2_only = BTreeMap::from([
        ("compute-continuation-v2".to_string(), cc_v2.clone()),
        ("scorecard-snapshot-v2".to_string(), sc_v2.clone()),
    ]);
    let rebind_v1_to_v2 = BTreeMap::from([
        ("compute-continuation".to_string(), cc_v2),
        ("scorecard-snapshot".to_string(), sc_v2),
    ]);

    let ed_v1 = f.edition("v1.json", "1", &v1_only);
    let ed_additive = f.edition("v2_add.json", "2", &v1_and_v2);
    let ed_drop_v1 = f.edition("v2_drop.json", "2", &v2_only);
    let ed_rebind = f.edition("v2_rebind.json", "2", &rebind_v1_to_v2);

    // Passing witness (R6): additive upgrade keeping v1 bindings alongside v2 passes.
    let ok = check_edition_migration(&ed_v1, &ed_additive, &BTreeSet::new());
    assert!(ok.ok, "{:#?}", ok.violations);
    assert_eq!(
        ok.added_bindings,
        ["compute-continuation-v2", "scorecard-snapshot-v2"]
    );

    // Negative witness (R6): dropping v1 kinds yields binding-removed.
    let dropped = check_edition_migration(&ed_v1, &ed_drop_v1, &BTreeSet::new());
    assert!(!dropped.ok);
    let drop_codes: Vec<_> = dropped.violations.iter().map(|v| v.code).collect();
    assert_eq!(drop_codes, ["binding-removed", "binding-removed"]);

    // Negative witness: re-binding the v1 kind names directly to v2 bytes is refused.
    let rebound = check_edition_migration(&ed_v1, &ed_rebind, &BTreeSet::new());
    assert!(!rebound.ok);
    assert!(
        rebound
            .violations
            .iter()
            .all(|v| v.code == "schema-incompatible"),
        "{:#?}",
        rebound.violations
    );
}
