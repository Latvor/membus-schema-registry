//! Content-pointer and edge-mirror reconciliation tests against stored
//! structural and non-structural relations.
use schema_registry::governance::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

fn operations_policy() -> ContentPointerPolicy {
    ContentPointerPolicy {
        parent_fields: BTreeSet::from([
            "/goal_id".to_string(),
            "/terminal_settlement/goal_id".to_string(),
            "/continuation/unaccepted_settlement/goal_id".to_string(),
        ]),
        edge_fields: BTreeMap::from([
            (
                "/continuation/handler_task".to_string(),
                "continues-with".to_string(),
            ),
            (
                "/suppression_check/suppression_id".to_string(),
                "suppressed-by".to_string(),
            ),
        ]),
        mirror_field: Some("/edge_types".to_string()),
        ..ContentPointerPolicy::default()
    }
}

fn fixture_value() -> Value {
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/operations-graph.json"
    ))
    .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn codes(r: &StructureReport) -> Vec<&'static str> {
    r.violations.iter().map(|v| v.code).collect()
}

#[test]
fn operations_fixture_reconciles_content_pointers_cleanly() {
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/operations-graph.json"
    ))
    .unwrap();
    let report = verify_content_pointers(&bytes, &operations_policy());
    assert!(report.ok, "{:#?}", report.violations);
    assert_eq!(report.records, 13);
}

#[test]
fn content_parent_mismatch_back_reference_edge_missing_and_mirror_divergence_are_refused() {
    // 1. job-render-1 goal_id -> notices (which stores no has-part to job-render-1) => content-parent-mismatch
    let mut g1 = fixture_value();
    let rec = g1["records"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["id"] == "job-render-1")
        .unwrap();
    rec["content"]["goal_id"] = json!("notices");
    let r1 = verify_content_pointers(&serde_json::to_vec(&g1).unwrap(), &operations_policy());
    assert!(!r1.ok);
    assert_eq!(codes(&r1), ["content-parent-mismatch"]);
    assert!(r1.violations[0].subject.contains("job-render-1"));

    // 2. edge_types back-reference belongs-to-goal -> release-build => content-back-reference
    let mut g2 = fixture_value();
    let rec = g2["records"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["id"] == "job-render-1")
        .unwrap();
    rec["content"]["edge_types"] =
        json!([{"predicate": "belongs-to-goal", "target": "release-build"}]);
    let r2 = verify_content_pointers(&serde_json::to_vec(&g2).unwrap(), &operations_policy());
    assert!(!r2.ok);
    let c2 = codes(&r2);
    assert!(c2.contains(&"content-back-reference"), "{c2:?}");
    assert!(c2.contains(&"edge-mirror-divergence"), "{c2:?}");

    // 3. handler_task with no stored continues-with relation => content-edge-missing
    let mut g3 = fixture_value();
    let rec = g3["records"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["id"] == "job-test-1")
        .unwrap();
    rec["relations"] = json!([]);
    let r3 = verify_content_pointers(&serde_json::to_vec(&g3).unwrap(), &operations_policy());
    assert!(!r3.ok);
    assert_eq!(codes(&r3), ["content-edge-missing"]);
    assert!(r3.violations[0].subject.contains("job-test-1"));

    // 4. edge_types mirror diverges from stored relations => edge-mirror-divergence
    let mut g4 = fixture_value();
    let rec = g4["records"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|r| r["id"] == "msg-2")
        .unwrap();
    rec["content"]["edge_types"] = json!([]);
    let r4 = verify_content_pointers(&serde_json::to_vec(&g4).unwrap(), &operations_policy());
    assert!(!r4.ok);
    assert_eq!(codes(&r4), ["edge-mirror-divergence"]);
}

#[test]
fn child_to_goal_edge_policy_supports_belongs_to_goal_direction() {
    // When a domain chooses child-stored belongs-to-goal without a has-part on the goal,
    // /goal_id is configured as an edge_field instead of a parent_field.
    let policy = ContentPointerPolicy {
        parent_fields: BTreeSet::new(),
        edge_fields: BTreeMap::from([("/goal_id".to_string(), "belongs-to-goal".to_string())]),
        mirror_field: None,
        ..ContentPointerPolicy::default()
    };
    let good = json!({
        "records": [
            {"id": "goal-1", "content": {}, "relations": []},
            {
                "id": "job-1",
                "content": {"goal_id": "goal-1"},
                "relations": [{"relation": "belongs-to-goal", "target": "goal-1"}]
            }
        ]
    });
    assert!(verify_content_pointers(&serde_json::to_vec(&good).unwrap(), &policy).ok);

    let bad = json!({
        "records": [
            {"id": "goal-1", "content": {}, "relations": []},
            {"id": "job-1", "content": {"goal_id": "goal-1"}, "relations": []}
        ]
    });
    let r = verify_content_pointers(&serde_json::to_vec(&bad).unwrap(), &policy);
    assert_eq!(codes(&r), ["content-edge-missing"]);
}
