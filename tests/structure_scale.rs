//! Many small strongly connected components: the structural-cycle check must
//! report each one exactly once. This test asserts counts only, never time.
use schema_registry::governance::*;

const CYCLES: usize = 5_000;

/// `CYCLES` disjoint three-node cycles `i-0 -> i-1 -> i-2 -> i-0`. The first
/// edge of each cycle uses `first`, the other two use `links`.
fn cycles(first: &str) -> Vec<RecordRelations> {
    let mut records = Vec::with_capacity(CYCLES * 3);
    for i in 0..CYCLES {
        for k in 0..3 {
            let relation = if k == 0 { first } else { "links" };
            records.push(RecordRelations {
                id: format!("n{i:05}-{k}"),
                relations: vec![Relation {
                    relation: relation.into(),
                    target: format!("n{i:05}-{}", (k + 1) % 3),
                    metadata: None,
                }],
            });
        }
    }
    records
}

#[test]
fn every_cycle_with_a_structural_edge_is_reported_once() {
    let records = cycles(HAS_PART);
    let r = verify_structure(&records, &StructurePolicy::default());
    assert_eq!(r.records, CYCLES * 3);
    assert_eq!(r.edges, CYCLES * 3);
    assert_eq!(r.structural_edges, CYCLES);
    assert_eq!(r.sccs.len(), CYCLES);
    assert!(r.sccs.iter().all(|c| c.len() == 3));
    assert_eq!(r.violations.len(), CYCLES);
    assert!(r.violations.iter().all(|v| v.code == "structural-cycle"));
    assert_eq!(r.violations[0].subject, "n00000-0, n00000-1, n00000-2");
    assert!(!r.ok);
}

#[test]
fn cycles_without_a_structural_edge_are_components_only() {
    let records = cycles("links");
    let r = verify_structure(&records, &StructurePolicy::default());
    assert_eq!(r.structural_edges, 0);
    assert_eq!(r.sccs.len(), CYCLES);
    assert!(r.violations.is_empty());
    assert!(r.ok);
}
