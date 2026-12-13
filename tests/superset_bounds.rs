//! Exact numeric bound comparison tests for `schema_accepts_superset` and
//! `check_edition_migration`, covering integers beyond IEEE-754 `f64` precision.
use schema_registry::{digest, governance::*, Error};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

fn check(old: Value, new: Value) -> Vec<String> {
    let mut out = Vec::new();
    schema_accepts_superset(&old, &new, "$", &mut out);
    out
}

#[test]
fn large_integer_lower_and_upper_bounds_do_not_collapse_via_f64() {
    // 2^53 = 9007199254740992 and 2^53 + 1 = 9007199254740993 round to the same f64.
    for kw in [
        "minimum",
        "exclusiveMinimum",
        "minLength",
        "minItems",
        "minProperties",
    ] {
        let narrow = check(
            json!({ kw: 9007199254740992_i64 }),
            json!({ kw: 9007199254740993_i64 }),
        );
        assert_eq!(narrow.len(), 1, "{kw} narrowing must be refused: {narrow:?}");
        assert!(narrow[0].contains("raises a lower bound"), "{narrow:?}");

        let widen = check(
            json!({ kw: 9007199254740993_i64 }),
            json!({ kw: 9007199254740992_i64 }),
        );
        assert!(widen.is_empty(), "{kw} widening must pass: {widen:?}");
    }

    for kw in [
        "maximum",
        "exclusiveMaximum",
        "maxLength",
        "maxItems",
        "maxProperties",
    ] {
        let narrow = check(
            json!({ kw: 9007199254740993_i64 }),
            json!({ kw: 9007199254740992_i64 }),
        );
        assert_eq!(narrow.len(), 1, "{kw} narrowing must be refused: {narrow:?}");
        assert!(narrow[0].contains("lowers an upper bound"), "{narrow:?}");

        let widen = check(
            json!({ kw: 9007199254740992_i64 }),
            json!({ kw: 9007199254740993_i64 }),
        );
        assert!(widen.is_empty(), "{kw} widening must pass: {widen:?}");
    }

    // minContains also compares exact integers without f64 collapse.
    let narrow_mc = check(
        json!({"contains": {"type": "string"}, "minContains": 9007199254740992_u64}),
        json!({"contains": {"type": "string"}, "minContains": 9007199254740993_u64}),
    );
    assert_eq!(narrow_mc.len(), 1, "{narrow_mc:?}");
    assert!(
        check(
            json!({"contains": {"type": "string"}, "minContains": 9007199254740993_u64}),
            json!({"contains": {"type": "string"}, "minContains": 9007199254740992_u64}),
        )
        .is_empty()
    );
}

#[test]
fn negative_i64_u64_max_and_mixed_int_float_bounds_compare_exact() {
    // Negative integers beyond -2^53.
    let neg_narrow = check(
        json!({"minimum": -9007199254740993_i64}),
        json!({"minimum": -9007199254740992_i64}),
    );
    assert_eq!(neg_narrow.len(), 1, "{neg_narrow:?}");
    assert!(
        check(
            json!({"minimum": -9007199254740992_i64}),
            json!({"minimum": -9007199254740993_i64}),
        )
        .is_empty()
    );

    // u64::MAX vs u64::MAX - 1.
    let u64_narrow = check(
        json!({"maximum": u64::MAX}),
        json!({"maximum": u64::MAX - 1}),
    );
    assert_eq!(u64_narrow.len(), 1, "{u64_narrow:?}");
    assert!(
        check(
            json!({"maximum": u64::MAX - 1}),
            json!({"maximum": u64::MAX}),
        )
        .is_empty()
    );

    // Mixed integer vs float across 2^53 and fractional boundaries.
    assert_eq!(
        check(
            json!({"minimum": 9007199254740992.0_f64}),
            json!({"minimum": 9007199254740993_i64}),
        )
        .len(),
        1
    );
    assert!(
        check(
            json!({"minimum": 9007199254740993_i64}),
            json!({"minimum": 9007199254740992.0_f64}),
        )
        .is_empty()
    );
    assert_eq!(
        check(json!({"minimum": -5.5}), json!({"minimum": -5})).len(),
        1
    );
    assert!(check(json!({"minimum": -5}), json!({"minimum": -5.5})).is_empty());
    assert_eq!(
        check(json!({"maximum": 5.5}), json!({"maximum": 5})).len(),
        1
    );
    assert!(check(json!({"maximum": 5}), json!({"maximum": 5.5})).is_empty());
}

#[test]
fn edition_migration_refuses_lossy_integer_bound_narrowing() {
    let old = json!({
        "type": "object",
        "properties": {
            "seq": {"type": "integer", "minimum": 9007199254740992_i64}
        }
    });
    let new = json!({
        "type": "object",
        "properties": {
            "seq": {"type": "integer", "minimum": 9007199254740993_i64}
        }
    });
    let d1 = serde_json::to_vec_pretty(&json!({
        "format": "managed-ai-domain/1",
        "id": "bounds",
        "version": "1",
        "schemas": {"seq-rec": old}
    }))
    .unwrap();
    let d2 = serde_json::to_vec_pretty(&json!({
        "format": "managed-ai-domain/1",
        "id": "bounds",
        "version": "2",
        "schemas": {"seq-rec": new}
    }))
    .unwrap();
    let files = BTreeMap::from([("d1.json".to_string(), d1.clone()), ("d2.json".to_string(), d2.clone())]);
    let make_sys = |path: &str, bytes: &[u8], schema: &Value| {
        let doc: Map<String, Value> = json!({
            "format": "g60-agent-system/0.1",
            "instance_id": "ws",
            "backend": {"type": "membus-v2", "namespace": "ws", "mode": "primary"},
            "store_schema": "managed-ai-store/1",
            "core_version": "0.4.2",
            "domains": [{"path": path, "sha256": digest(bytes)}],
            "schema_bindings": {"seq-rec": schema_binding_digest(schema).unwrap()}
        })
        .as_object()
        .unwrap()
        .clone();
        SystemEdition::resolve(PathBuf::from("system.json"), doc, |p| {
            files.get(p).cloned().ok_or(Error::DocumentUnavailable)
        })
    };
    let current = make_sys("d1.json", &d1, &old);
    let proposed = make_sys("d2.json", &d2, &new);
    let report = check_edition_migration(&current, &proposed, &BTreeSet::new());
    assert!(!report.ok);
    assert_eq!(
        report
            .violations
            .iter()
            .map(|v| v.code)
            .collect::<Vec<_>>(),
        ["schema-incompatible"]
    );
}
