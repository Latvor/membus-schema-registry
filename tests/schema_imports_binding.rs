//! Tests for relation_vocabulary parity (V1/V2/R3) and fail-closed
//! schema_imports binding verification (V3/J1/J2/J3 + verified schema-store).
use schema_registry::{digest, governance::*, Error};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

const WRITING_OBLIGATION_SHA: &str =
    "910cf23cca4449a6632c5d43af25e4587146a58eacf6d4fb7de58233de78225e";
const WRITING_QUESTION_SHA: &str =
    "b231e741b9e41eaf616c2a679bbf783639a89f34ac2de184d0744fb6d69d7c3b";

struct Fixture {
    files: BTreeMap<String, Vec<u8>>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            files: BTreeMap::new(),
        }
    }
    fn domain(&mut self, path: &str, doc: Value) -> Value {
        let bytes = serde_json::to_vec_pretty(&doc).unwrap();
        let pin = json!({"path": path, "sha256": digest(&bytes)});
        self.files.insert(path.into(), bytes);
        pin
    }
    fn system(&self, pins: &[Value], bindings: Value) -> SystemEdition {
        let doc: Map<String, Value> = json!({
            "format": "g60-agent-system/0.1",
            "instance_id": "ws",
            "backend": {"type": "membus-v2", "namespace": "ws", "mode": "primary"},
            "store_schema": "managed-ai-store/1",
            "core_version": "0.4.2",
            "domains": pins,
            "schema_bindings": bindings
        })
        .as_object()
        .unwrap()
        .clone();
        SystemEdition::resolve(PathBuf::from("system.json"), doc, |p| {
            self.files.get(p).cloned().ok_or(Error::DocumentUnavailable)
        })
    }
}

fn codes(r: &EditionReport) -> Vec<&'static str> {
    r.violations.iter().map(|v| v.code).collect()
}

#[test]
fn relation_vocabulary_selector_parity_and_self_loop_governance() {
    let mut f = Fixture::new();

    // V1: unknown fields (including inverses) are refused with domain-malformed.
    let bad_inverses = f.domain(
        "inv.json",
        json!({
            "format": "managed-ai-domain/1",
            "id": "work",
            "version": "1",
            "relation_vocabulary": {
                "predicates": ["has-part"],
                "inverses": {"has-part": "part-of"}
            },
            "schemas": {}
        }),
    );
    let sys_bad = f.system(&[bad_inverses], json!({}));
    assert_eq!(
        sys_bad
            .pin_violations
            .iter()
            .map(|v| v.code)
            .collect::<Vec<_>>(),
        ["domain-malformed"]
    );

    // V2: provenance_self_loop_relations are included in SystemEdition::vocabulary()
    // so verify_structure accepts them without undeclared-predicate or self-part.
    let self_loop = "revises native navigation from";
    let d1 = f.domain(
        "v1.json",
        json!({
            "format": "managed-ai-domain/1",
            "id": "nav",
            "version": "1",
            "relation_vocabulary": {
                "predicates": [HAS_PART],
                "provenance_self_loop_relations": [self_loop]
            },
            "schemas": {}
        }),
    );
    let d2 = f.domain(
        "v2.json",
        json!({
            "format": "managed-ai-domain/1",
            "id": "nav",
            "version": "2",
            "relation_vocabulary": {
                "predicates": [HAS_PART],
                "provenance_self_loop_relations": []
            },
            "schemas": {}
        }),
    );
    let sys1 = f.system(&[d1], json!({}));
    assert!(sys1.pin_violations.is_empty(), "{:?}", sys1.pin_violations);
    assert!(sys1.vocabulary().contains(self_loop));

    let policy = StructurePolicy {
        vocabulary: Some(sys1.vocabulary()),
        inverses: sys1.inverses(),
    };
    let rec = RecordRelations {
        id: "node-1".into(),
        relations: vec![Relation {
            relation: self_loop.into(),
            target: "node-1".into(),
            metadata: None,
        }],
    };
    let s_report = verify_structure(&[rec], &policy);
    assert!(s_report.ok, "{:#?}", s_report.violations);

    // R3: dropping a provenance_self_loop_relations entry between editions yields predicate-removed.
    let sys2 = f.system(&[d2], json!({}));
    let e_report = check_edition_migration(&sys1, &sys2, &BTreeSet::new());
    assert!(!e_report.ok);
    assert_eq!(codes(&e_report), ["predicate-removed"]);
    assert_eq!(e_report.violations[0].subject, self_loop);
}

#[test]
fn imported_bindings_verify_by_digest_and_fail_closed_on_imports_only_rebind() {
    let mut f = Fixture::new();
    let d1 = f.domain(
        "w1.json",
        json!({
            "format": "managed-ai-domain/1",
            "id": "writing",
            "version": "1",
            "relation_vocabulary": {"predicates": [HAS_PART], "provenance_self_loop_relations": []},
            "schemas": {},
            "schema_imports": {
                "obligation": WRITING_OBLIGATION_SHA,
                "question": WRITING_QUESTION_SHA
            }
        }),
    );
    let bindings_v1 = json!({
        "obligation": WRITING_OBLIGATION_SHA,
        "question": WRITING_QUESTION_SHA
    });
    let sys1 = f.system(&[d1], bindings_v1);

    // Positive (V3): unchanged imported bindings match digest-to-digest and pass.
    let ok_report = check_edition_migration(&sys1, &sys1, &BTreeSet::new());
    assert!(ok_report.ok, "{:#?}", ok_report.violations);

    // Negative (J3): mismatched imported binding yields binding-digest-mismatch naming import.
    let w1b = f.domain(
        "w1b.json",
        json!({
            "format": "managed-ai-domain/1",
            "id": "writing",
            "version": "1",
            "schemas": {},
            "schema_imports": {"obligation": WRITING_OBLIGATION_SHA}
        }),
    );
    let bad_bind = f.system(&[w1b], json!({"obligation": "0".repeat(64)}));
    let mismatch_report = check_edition_migration(&bad_bind, &bad_bind, &BTreeSet::new());
    assert!(!mismatch_report.ok);
    assert!(mismatch_report
        .violations
        .iter()
        .all(|v| v.code == "binding-digest-mismatch" && v.detail.contains("schema_imports")));

    // Negative (J1): an imports-only rebind D1 -> D2 without bodies yields rebind-unverifiable,
    // never silent ok.
    let new_digest = "a".repeat(64);
    let d2 = f.domain(
        "w2.json",
        json!({
            "format": "managed-ai-domain/1",
            "id": "writing",
            "version": "2",
            "relation_vocabulary": {"predicates": [HAS_PART], "provenance_self_loop_relations": []},
            "schemas": {},
            "schema_imports": {
                "obligation": new_digest,
                "question": WRITING_QUESTION_SHA
            }
        }),
    );
    let sys2 = f.system(
        &[d2],
        json!({
            "obligation": new_digest,
            "question": WRITING_QUESTION_SHA
        }),
    );
    let rebind_report = check_edition_migration(&sys1, &sys2, &BTreeSet::new());
    assert!(!rebind_report.ok);
    assert_eq!(rebind_report.rebound_kinds, ["obligation"]);
    assert_eq!(codes(&rebind_report), ["rebind-unverifiable"]);
    assert_eq!(rebind_report.violations[0].subject, "obligation");
    assert!(rebind_report.violations[0]
        .detail
        .contains(WRITING_OBLIGATION_SHA));
    assert!(rebind_report.violations[0].detail.contains(&new_digest));
}

#[test]
fn schema_imports_ambiguity_and_verified_schema_store_rebind() {
    let mut f = Fixture::new();
    let local_schema = json!({"type": "object", "properties": {"title": {"type": "string"}}});
    let local_sha = schema_binding_digest(&local_schema).unwrap();

    // J2 negative: local body in one domain + differing import digest in another -> schema-ambiguous.
    let da = f.domain(
        "a.json",
        json!({
            "format": "managed-ai-domain/1",
            "id": "dom-a",
            "version": "1",
            "schemas": {"obligation": local_schema}
        }),
    );
    let db_diff = f.domain(
        "b_diff.json",
        json!({
            "format": "managed-ai-domain/1",
            "id": "dom-b",
            "version": "1",
            "schemas": {},
            "schema_imports": {"obligation": WRITING_OBLIGATION_SHA}
        }),
    );
    let sys_ambig = f.system(&[da.clone(), db_diff], json!({"obligation": local_sha}));
    let r_ambig = check_edition_migration(&sys_ambig, &sys_ambig, &BTreeSet::new());
    assert!(!r_ambig.ok);
    assert!(
        codes(&r_ambig).contains(&"schema-ambiguous"),
        "{:#?}",
        r_ambig.violations
    );

    // J2 positive: equal digest across local + import (or two imports) counts as one definition.
    let db_same = f.domain(
        "b_same.json",
        json!({
            "format": "managed-ai-domain/1",
            "id": "dom-b",
            "version": "1",
            "schemas": {},
            "schema_imports": {"obligation": local_sha}
        }),
    );
    let sys_same = f.system(&[da, db_same], json!({"obligation": local_sha}));
    let r_same = check_edition_migration(&sys_same, &sys_same, &BTreeSet::new());
    assert!(r_same.ok, "{:#?}", r_same.violations);

    // Optional schema_store exact path: content-addressed bodies enable superset verification
    // on imported rebinds, while tampered bytes are refused.
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let store_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("var/schema-store-test")
        .join(stamp.to_string());
    fs::create_dir_all(&store_dir).unwrap();

    let s_v1 = json!({"type": "object", "properties": {"state": {"enum": ["open"]}}});
    let s_v2 = json!({"type": "object", "properties": {"state": {"enum": ["open", "done"]}}});
    let d_v1 = schema_binding_digest(&s_v1).unwrap();
    let d_v2 = schema_binding_digest(&s_v2).unwrap();
    fs::write(store_dir.join(&d_v1), serde_json::to_vec_pretty(&s_v1).unwrap()).unwrap();
    fs::write(store_dir.join(&d_v2), serde_json::to_vec_pretty(&s_v2).unwrap()).unwrap();

    let p1 = f.domain(
        "imp1.json",
        json!({"format": "managed-ai-domain/1", "id": "w", "version": "1", "schema_imports": {"obl": d_v1}}),
    );
    let p2 = f.domain(
        "imp2.json",
        json!({"format": "managed-ai-domain/1", "id": "w", "version": "2", "schema_imports": {"obl": d_v2}}),
    );
    let cur = f.system(&[p1], json!({"obl": d_v1}));
    let prop = f.system(&[p2], json!({"obl": d_v2}));

    let opts = MigrationOptions {
        schema_store: Some(store_dir.clone()),
        ..MigrationOptions::default()
    };
    let ok = check_edition_migration_with_options(&cur, &prop, &opts);
    assert!(ok.ok, "{:#?}", ok.violations);

    // Tampering with stored bytes prevents admission -> falls back to rebind-unverifiable.
    fs::write(store_dir.join(&d_v2), br#"{"type":"string"}"#).unwrap();
    let tampered = check_edition_migration_with_options(&cur, &prop, &opts);
    assert!(!tampered.ok);
    assert_eq!(codes(&tampered), ["rebind-unverifiable"]);

    fs::remove_dir_all(&store_dir).unwrap();
}
