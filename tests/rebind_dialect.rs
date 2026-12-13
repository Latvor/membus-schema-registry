//! Shared typed verdict table and CLI `--dialect` enforcement tests for
//! applied-dialect visibility on added and rebound schemas (Invariant D1).
use schema_registry::{digest, governance::*, Error};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn fixture_table() -> Value {
    let raw = include_str!("fixtures/rebind-dialect-verdicts.json");
    serde_json::from_str(raw).unwrap()
}

fn make_edition(
    files: &mut BTreeMap<String, Vec<u8>>,
    path: &str,
    version: &str,
    schema: &Value,
) -> SystemEdition {
    let dom = json!({
        "format": "managed-ai-domain/1",
        "id": "dialect-test",
        "version": version,
        "schemas": {"item": schema}
    });
    let bytes = serde_json::to_vec_pretty(&dom).unwrap();
    let pin = json!({"path": path, "sha256": digest(&bytes)});
    files.insert(path.into(), bytes);
    let doc: Map<String, Value> = json!({
        "format": "g60-agent-system/0.1",
        "instance_id": "ws",
        "backend": {"type": "membus-v2", "namespace": "ws", "mode": "primary"},
        "store_schema": "managed-ai-store/1",
        "core_version": "0.4.2",
        "domains": [pin],
        "schema_bindings": {"item": schema_binding_digest(schema).unwrap()}
    })
    .as_object()
    .unwrap()
    .clone();
    SystemEdition::resolve(PathBuf::from("system.json"), doc, |p| {
        files.get(p).cloned().ok_or(Error::DocumentUnavailable)
    })
}

#[test]
fn shared_verdict_table_matches_registry_and_dialect_advisory() {
    let table = fixture_table();
    let allowed: BTreeSet<String> = table["applied_dialect_keywords"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();

    for row in table["rows"].as_array().unwrap() {
        let name = row["name"].as_str().unwrap();
        let old = &row["old"];
        let new = &row["new"];
        let expect_reg = row["expected_registry_ok"].as_bool().unwrap();
        let expect_dialect_viol = row["expected_dialect_violation"].as_bool().unwrap();

        let mut files = BTreeMap::new();
        let cur = make_edition(&mut files, "v1.json", "1", old);
        let prop = make_edition(&mut files, "v2.json", "2", new);

        // Without dialect allow-list, behavior is unchanged.
        let r_plain = check_edition_migration(&cur, &prop, &BTreeSet::new());
        assert_eq!(r_plain.ok, expect_reg, "{name}: plain={:#?}", r_plain.violations);

        // With dialect allow-list, disallowed keywords yield schema-outside-applied-dialect.
        let opts = MigrationOptions {
            allowed_dialect_keywords: Some(allowed.clone()),
            ..MigrationOptions::default()
        };
        let r_dialect = check_edition_migration_with_options(&cur, &prop, &opts);
        let has_dialect_viol = r_dialect
            .violations
            .iter()
            .any(|v| v.code == "schema-outside-applied-dialect");
        assert_eq!(
            has_dialect_viol, expect_dialect_viol,
            "{name}: dialect={:#?}",
            r_dialect.violations
        );
    }
}

#[test]
fn cli_dialect_flag_reports_outside_applied_dialect_and_leaves_default_unchanged() {
    let table = fixture_table();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("var/cli-dialect")
        .join(stamp.to_string());
    fs::create_dir_all(&root).unwrap();

    let old = json!({"type": "object", "properties": {"title": {"type": "string"}}});
    let new = json!({"type": "object", "properties": {"title": {"type": "string", "default": "x"}}});
    let d1 = serde_json::to_vec_pretty(&json!({
        "format": "managed-ai-domain/1", "id": "d", "version": "1", "schemas": {"k": old}
    }))
    .unwrap();
    let d2 = serde_json::to_vec_pretty(&json!({
        "format": "managed-ai-domain/1", "id": "d", "version": "2", "schemas": {"k": new}
    }))
    .unwrap();
    fs::write(root.join("d1.json"), &d1).unwrap();
    fs::write(root.join("d2.json"), &d2).unwrap();

    let sys1 = root.join("sys1.json");
    let sys2 = root.join("sys2.json");
    let dialect = root.join("dialect.json");
    fs::write(
        &sys1,
        serde_json::to_vec_pretty(&json!({
            "format": "g60-agent-system/0.1", "instance_id": "ws",
            "backend": {"type": "membus-v2", "namespace": "ws", "mode": "primary"},
            "store_schema": "managed-ai-store/1", "core_version": "0.4.2",
            "domains": [{"path": "d1.json", "sha256": digest(&d1)}],
            "schema_bindings": {"k": schema_binding_digest(&old).unwrap()}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &sys2,
        serde_json::to_vec_pretty(&json!({
            "format": "g60-agent-system/0.1", "instance_id": "ws",
            "backend": {"type": "membus-v2", "namespace": "ws", "mode": "primary"},
            "store_schema": "managed-ai-store/1", "core_version": "0.4.2",
            "domains": [{"path": "d2.json", "sha256": digest(&d2)}],
            "schema_bindings": {"k": schema_binding_digest(&new).unwrap()}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &dialect,
        serde_json::to_vec_pretty(&table["applied_dialect_keywords"]).unwrap(),
    )
    .unwrap();

    let run = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_schema"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd.args(args).output().unwrap()
    };

    // Absent --dialect: passes as before.
    let ok_out = run(&[
        "check-edition",
        "--current",
        sys1.to_str().unwrap(),
        "--proposed",
        sys2.to_str().unwrap(),
    ]);
    assert!(ok_out.status.success());

    // With --dialect: flags default keyword as schema-outside-applied-dialect.
    let bad_out = run(&[
        "check-edition",
        "--current",
        sys1.to_str().unwrap(),
        "--proposed",
        sys2.to_str().unwrap(),
        "--dialect",
        dialect.to_str().unwrap(),
    ]);
    assert_eq!(bad_out.status.code(), Some(2));
    let report: Value = serde_json::from_slice(&bad_out.stdout).unwrap();
    assert!(report["violations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["code"] == "schema-outside-applied-dialect" && v["detail"].as_str().unwrap().contains("default")));

    fs::remove_dir_all(&root).unwrap();
}
