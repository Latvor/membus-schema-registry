//! Tests for check-edition liveness, verdict digest binding, unparseable
//! current monotonic system fields, and CLI `--pin-store` recovery.
use schema_registry::{digest, governance::*, Error};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn domain_bytes(id: &str, version: &str, predicates: &[&str]) -> Vec<u8> {
    serde_json::to_vec_pretty(&json!({
        "format": "managed-ai-domain/1",
        "id": id,
        "version": version,
        "relation_vocabulary": {
            "predicates": predicates,
            "provenance_self_loop_relations": []
        },
        "schemas": {}
    }))
    .unwrap()
}

fn system_doc(pins: Vec<Value>, extra: Value) -> Map<String, Value> {
    let mut doc = json!({
        "format": "g60-agent-system/0.1",
        "instance_id": "ws",
        "backend": {"type": "membus-v2", "namespace": "ws", "mode": "primary"},
        "store_schema": "managed-ai-store/1",
        "core_version": "0.4.2",
        "domains": pins,
        "schema_bindings": {}
    });
    for (k, v) in extra.as_object().unwrap() {
        doc[k] = v.clone();
    }
    doc.as_object().unwrap().clone()
}

#[test]
fn drifted_current_pin_is_unverified_never_added() {
    let old_bytes = domain_bytes("ai-system-building", "1.0.0", &["has-part"]);
    let new_bytes = domain_bytes("ai-system-building", "1.0.0", &["has-part", "depends-on"]);
    let files = BTreeMap::from([("domains/aisb.json".to_string(), new_bytes.clone())]);

    let current = SystemEdition::resolve(
        PathBuf::from("current.json"),
        system_doc(
            vec![json!({"path": "domains/aisb.json", "sha256": digest(&old_bytes)})],
            json!({}),
        ),
        |p| files.get(p).cloned().ok_or(Error::DocumentUnavailable),
    );
    let proposed = SystemEdition::resolve(
        PathBuf::from("proposed.json"),
        system_doc(
            vec![json!({"path": "domains/aisb.json", "sha256": digest(&new_bytes)})],
            json!({}),
        ),
        |p| files.get(p).cloned().ok_or(Error::DocumentUnavailable),
    );

    let report = check_edition_migration(&current, &proposed, &BTreeSet::new());
    assert!(!report.ok);
    assert!(
        report.domains.iter().all(|d| d.change != "added"),
        "drifted current domain must never be classified as added: {:#?}",
        report.domains
    );
    assert_eq!(report.domains[0].id, "ai-system-building");
    assert_eq!(report.domains[0].change, "unverified");
    let codes: Vec<_> = report.violations.iter().map(|v| v.code).collect();
    assert!(codes.contains(&"pin-digest-mismatch"), "{codes:?}");
    assert!(codes.contains(&"domain-unverified"), "{codes:?}");
}

#[test]
fn unparseable_current_monotonic_system_field_always_reports_violation() {
    let d_bytes = domain_bytes("work", "1.0.0", &[]);
    let files = BTreeMap::from([("d.json".to_string(), d_bytes.clone())]);
    let pin = vec![json!({"path": "d.json", "sha256": digest(&d_bytes)})];

    let current = SystemEdition::resolve(
        PathBuf::from("current.json"),
        system_doc(pin.clone(), json!({"core_version": "not-a-version"})),
        |p| files.get(p).cloned().ok_or(Error::DocumentUnavailable),
    );
    let proposed = SystemEdition::resolve(
        PathBuf::from("proposed.json"),
        system_doc(pin, json!({"core_version": "0.5.0"})),
        |p| files.get(p).cloned().ok_or(Error::DocumentUnavailable),
    );

    let report = check_edition_migration(&current, &proposed, &BTreeSet::new());
    assert!(!report.ok);
    assert_eq!(report.violations.len(), 1, "{:#?}", report.violations);
    assert_eq!(report.violations[0].code, "unparseable-version");
    assert_eq!(report.violations[0].subject, "core_version");
    assert!(
        report.violations[0].detail.starts_with("current edition: "),
        "{:#?}",
        report.violations
    );
}

#[test]
fn cli_pin_store_recovers_drifted_pin_and_binds_report_digests() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("var/cli-pin-store")
        .join(stamp.to_string());
    let pin_store = root.join("pins");
    fs::create_dir_all(&pin_store).unwrap();

    let aisb_old = domain_bytes("ai-system-building", "1.0.0", &["has-part"]);
    let aisb_new = domain_bytes("ai-system-building", "1.0.0", &["has-part", "depends-on"]);
    let cw_old = domain_bytes("cognition-workspaces", "1.1.0", &["refines"]);
    let cw_new = domain_bytes("cognition-workspaces", "1.2.0", &["refines", "supports"]);

    // Live mutable paths hold the new bytes; pin store holds historical current bytes.
    fs::write(root.join("aisb.json"), &aisb_new).unwrap();
    fs::write(root.join("cw.json"), &cw_new).unwrap();
    fs::write(pin_store.join(digest(&aisb_old)), &aisb_old).unwrap();
    fs::write(pin_store.join(digest(&cw_old)), &cw_old).unwrap();

    let current_bytes = serde_json::to_vec_pretty(&system_doc(
        vec![
            json!({"path": "aisb.json", "sha256": digest(&aisb_old)}),
            json!({"path": "cw.json", "sha256": digest(&cw_old)}),
        ],
        json!({}),
    ))
    .unwrap();
    let proposed_bytes = serde_json::to_vec_pretty(&system_doc(
        vec![
            json!({"path": "aisb.json", "sha256": digest(&aisb_new)}),
            json!({"path": "cw.json", "sha256": digest(&cw_new)}),
        ],
        json!({}),
    ))
    .unwrap();
    let current_path = root.join("current.json");
    let proposed_path = root.join("proposed.json");
    fs::write(&current_path, &current_bytes).unwrap();
    fs::write(&proposed_path, &proposed_bytes).unwrap();

    let run = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_schema"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd.args(args).output().unwrap()
    };

    // Positive: with --pin-store, drifted current pins resolve and diagnose
    // edition-rewritten(ai-system-building) and upgraded(cognition-workspaces).
    let with_store = run(&[
        "check-edition",
        "--current",
        current_path.to_str().unwrap(),
        "--proposed",
        proposed_path.to_str().unwrap(),
        "--pin-store",
        pin_store.to_str().unwrap(),
    ]);
    assert_eq!(with_store.status.code(), Some(2));
    let report: Value = serde_json::from_slice(&with_store.stdout).unwrap();
    assert_eq!(report["ok"], Value::Bool(false));
    assert_eq!(
        report["current_sha256"].as_str(),
        Some(digest(&current_bytes).as_str())
    );
    assert_eq!(
        report["proposed_sha256"].as_str(),
        Some(digest(&proposed_bytes).as_str())
    );
    let changes: BTreeMap<&str, &str> = report["domains"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| (d["id"].as_str().unwrap(), d["change"].as_str().unwrap()))
        .collect();
    assert_eq!(changes.get("ai-system-building"), Some(&"rewritten"));
    assert_eq!(changes.get("cognition-workspaces"), Some(&"upgraded"));
    assert!(report["violations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["code"] == "edition-rewritten" && v["subject"] == "ai-system-building"));

    // Negative: without --pin-store, domains are marked unverified, never added.
    let without_store = run(&[
        "check-edition",
        "--current",
        current_path.to_str().unwrap(),
        "--proposed",
        proposed_path.to_str().unwrap(),
    ]);
    assert_eq!(without_store.status.code(), Some(2));
    let report_no_store: Value = serde_json::from_slice(&without_store.stdout).unwrap();
    assert_eq!(report_no_store["ok"], Value::Bool(false));
    assert_eq!(
        report_no_store["current_sha256"].as_str(),
        Some(digest(&current_bytes).as_str())
    );
    for d in report_no_store["domains"].as_array().unwrap() {
        assert_eq!(d["change"], "unverified", "{d:?}");
    }

    // Tampered bytes inside --pin-store are never admitted.
    fs::write(pin_store.join(digest(&aisb_old)), b"tampered").unwrap();
    let tampered = run(&[
        "check-edition",
        "--current",
        current_path.to_str().unwrap(),
        "--proposed",
        proposed_path.to_str().unwrap(),
        "--pin-store",
        pin_store.to_str().unwrap(),
    ]);
    assert_eq!(tampered.status.code(), Some(2));
    let report_tampered: Value = serde_json::from_slice(&tampered.stdout).unwrap();
    assert!(report_tampered["violations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["code"] == "pin-digest-mismatch"));

    fs::remove_dir_all(&root).unwrap();
}
