//! Tests for integer-literal binding-digest disambiguation (`-0` and integers
//! outside `i64`/`u64` range) versus exact float parity.
use schema_registry::{digest, governance::*, Error};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

fn resolve_single_domain(raw_domain: &[u8], kind: &str, binding_sha: &str) -> SystemEdition {
    let files = BTreeMap::from([("domain.json".to_string(), raw_domain.to_vec())]);
    let doc: Map<String, Value> = json!({
        "format": "g60-agent-system/0.1",
        "instance_id": "ws",
        "backend": {"type": "membus-v2", "namespace": "ws", "mode": "primary"},
        "store_schema": "managed-ai-store/1",
        "core_version": "0.4.2",
        "domains": [{"path": "domain.json", "sha256": digest(raw_domain)}],
        "schema_bindings": { kind: binding_sha }
    })
    .as_object()
    .unwrap()
    .clone();
    SystemEdition::resolve(PathBuf::from("system.json"), doc, |p| {
        files.get(p).cloned().ok_or(Error::DocumentUnavailable)
    })
}

#[test]
fn ambiguous_integer_literals_report_binding_digest_unverifiable_never_mismatch() {
    // CPython wire_values.encode(json.loads('{"minimum": -0}')) -> '{\n  "minimum": 0\n}\n'
    const PY_NEG_ZERO_INT_SHA: &str =
        "f2215862423ab0ba031992c24a07fc40999a1f2273f30d8a4532f2b5a3bca91c";
    // CPython wire_values.encode(json.loads('{"maximum": 18446744073709551616}'))
    const PY_BIG_POS_INT_SHA: &str =
        "dab41e28488a1ca417c178c75038784514a2d6c098e7831f7de5c7df9c4e8316";
    // CPython wire_values.encode(json.loads('{"minimum": -9223372036854775809}'))
    const PY_BIG_NEG_INT_SHA: &str =
        "22285611142833d5d7c6f523ee60e36fd08bb4c78d057fd09bd7cf88bc2874a3";

    for (raw_schema, py_sha, expected_literal) in [
        (r#"{"minimum": -0}"#, PY_NEG_ZERO_INT_SHA, "-0"),
        (
            r#"{"maximum": 18446744073709551616}"#,
            PY_BIG_POS_INT_SHA,
            "18446744073709551616",
        ),
        (
            r#"{"minimum": -9223372036854775809}"#,
            PY_BIG_NEG_INT_SHA,
            "-9223372036854775809",
        ),
    ] {
        let raw_domain = format!(
            r#"{{"format":"managed-ai-domain/1","id":"ext","version":"1","schemas":{{"num":{raw_schema}}}}}"#
        );
        let sys = resolve_single_domain(raw_domain.as_bytes(), "num", py_sha);
        assert!(
            sys.domains[0]
                .ambiguous_int_literals
                .contains(&expected_literal.to_string()),
            "expected {expected_literal} in {:?}",
            sys.domains[0].ambiguous_int_literals
        );
        let report = check_edition_migration(&sys, &sys, &BTreeSet::new());
        assert!(!report.ok, "ambiguous digest must stay fail-closed");
        assert!(
            report
                .violations
                .iter()
                .all(|v| v.code == "binding-digest-unverifiable"),
            "{raw_schema}: expected binding-digest-unverifiable, got {:#?}",
            report.violations
        );
        assert!(
            report
                .violations
                .iter()
                .all(|v| v.detail.contains(expected_literal)),
            "{:#?}",
            report.violations
        );
    }
}

#[test]
fn negative_zero_float_and_standard_floats_match_exact_python_digest() {
    // CPython wire_values.encode(json.loads('{"minimum": -0.0}')) -> '{\n  "minimum": -0.0\n}\n'
    const PY_NEG_ZERO_FLOAT_SHA: &str =
        "558db7d464016b35f896359fef6bd5de35041ec558aea4b6822219ff3783f072";

    let raw_domain = br#"{"format":"managed-ai-domain/1","id":"ext","version":"1","schemas":{"f":{"minimum":-0.0}}}"#;
    let sys = resolve_single_domain(raw_domain, "f", PY_NEG_ZERO_FLOAT_SHA);
    assert!(
        sys.domains[0].ambiguous_int_literals.is_empty(),
        "float -0.0 must not be flagged as an ambiguous integer literal"
    );
    let report = check_edition_migration(&sys, &sys, &BTreeSet::new());
    assert!(report.ok, "{:#?}", report.violations);
}

#[test]
fn string_containing_ambiguous_digits_is_not_flagged_and_changed_schema_never_passes() {
    // A string literal "-0" or "18446744073709551616" is ignored by the lexical scan.
    let raw_str_domain = br#"{"format":"managed-ai-domain/1","id":"ext","version":"1","schemas":{"s":{"description":"-0 and 18446744073709551616","type":"string"}}}"#;
    let sys_str = resolve_single_domain(raw_str_domain, "s", &"0".repeat(64));
    assert!(sys_str.domains[0].ambiguous_int_literals.is_empty());
    let report_str = check_edition_migration(&sys_str, &sys_str, &BTreeSet::new());
    assert!(!report_str.ok);
    assert!(report_str
        .violations
        .iter()
        .all(|v| v.code == "binding-digest-mismatch"));

    // Regression: a genuinely wrong binding on a domain carrying an ambiguous literal never yields ok.
    let raw_bad = br#"{"format":"managed-ai-domain/1","id":"ext","version":"1","schemas":{"num":{"minimum":-0}}}"#;
    let sys_bad = resolve_single_domain(raw_bad, "num", &"a".repeat(64));
    let report_bad = check_edition_migration(&sys_bad, &sys_bad, &BTreeSet::new());
    assert!(!report_bad.ok);
}
