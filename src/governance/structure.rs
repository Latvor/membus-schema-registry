//! Single-directed structural graph verification and iterative SCC detection.
use super::{default_inverses, violation, Violation};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct Relation {
    pub relation: String,
    pub target: String,
    #[serde(default)]
    pub metadata: Option<Map<String, Value>>,
}

/// The relation-bearing part of a stored record; other record fields are ignored.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct RecordRelations {
    pub id: String,
    #[serde(default)]
    pub relations: Vec<Relation>,
}

/// Parse either a JSON array of records or an object with a `records` array.
pub fn parse_records(bytes: &[u8]) -> Result<Vec<RecordRelations>> {
    let value: Value = serde_json::from_slice(bytes)?;
    let list = match value {
        Value::Array(_) => value,
        Value::Object(mut o) => o.remove("records").ok_or(Error::Invalid(
            "expected an array of records or {\"records\": [...]}",
        ))?,
        _ => return Err(Error::Invalid("expected an array of records")),
    };
    Ok(serde_json::from_value(list)?)
}

#[derive(Debug, Clone)]
pub struct StructurePolicy {
    /// When present, every stored predicate must be declared here.
    pub vocabulary: Option<BTreeSet<String>>,
    /// Structural predicate -> inverse label (metadata only).
    pub inverses: BTreeMap<String, String>,
}

impl Default for StructurePolicy {
    fn default() -> Self {
        Self {
            vocabulary: None,
            inverses: default_inverses(),
        }
    }
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct StructureReport {
    pub ok: bool,
    pub records: usize,
    pub nodes: usize,
    pub edges: usize,
    pub structural_edges: usize,
    /// Every strongly connected component of two or more nodes over all stored
    /// relations, members sorted, components sorted.
    pub sccs: Vec<Vec<String>>,
    pub violations: Vec<Violation>,
}

struct Edge<'a> {
    source: &'a str,
    relation: &'a str,
    target: &'a str,
    inverse: Option<&'a Value>,
}

fn collect_sorted_edges(records: &[RecordRelations]) -> Vec<Edge<'_>> {
    let mut edges: Vec<Edge> = records
        .iter()
        .flat_map(|r| {
            r.relations.iter().map(move |rel| Edge {
                source: &r.id,
                relation: &rel.relation,
                target: &rel.target,
                inverse: rel.metadata.as_ref().and_then(|m| m.get("inverse")),
            })
        })
        .collect();
    edges.sort_by(|a, b| (a.source, a.target, a.relation).cmp(&(b.source, b.target, b.relation)));
    edges
}

fn check_edges(
    edges: &[Edge<'_>],
    policy: &StructurePolicy,
    out: &mut BTreeSet<Violation>,
) -> usize {
    let inverse_labels: BTreeMap<&str, &str> = policy
        .inverses
        .iter()
        .map(|(p, i)| (i.as_str(), p.as_str()))
        .collect();
    let mut pairs: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    for e in edges {
        let rels = pairs.entry((e.source, e.target)).or_default();
        if rels.last() != Some(&e.relation) {
            rels.push(e.relation);
        }
    }

    let mut structural = 0;
    let mut reported_pairs = BTreeSet::new();
    let mut prev: Option<(&str, &str, &str)> = None;
    let mut dup_reported = false;
    for e in edges {
        let key = (e.source, e.target, e.relation);
        let same_as_prev = prev == Some(key);
        if !same_as_prev {
            dup_reported = false;
            if policy
                .vocabulary
                .as_ref()
                .is_some_and(|vocabulary| !vocabulary.contains(e.relation))
            {
                let subject = format!("{} -[{}]-> {}", e.source, e.relation, e.target);
                out.insert(violation(
                    "undeclared-predicate",
                    subject,
                    "the predicate is not declared by any selected domain edition",
                ));
            }
            if let Some(forward) = inverse_labels.get(e.relation) {
                let subject = format!("{} -[{}]-> {}", e.source, e.relation, e.target);
                out.insert(violation(
                    "inverse-as-predicate",
                    subject,
                    format!(
                        "'{}' is the inverse label of '{forward}'; store '{forward}' once on the parent and keep '{}' in metadata.inverse",
                        e.relation, e.relation
                    ),
                ));
            }
        }
        let Some(expected_inverse) = policy.inverses.get(e.relation) else {
            prev = Some(key);
            continue;
        };
        structural += 1;
        match e.inverse {
            None => {}
            Some(Value::String(s)) if s == expected_inverse => {}
            Some(other) => {
                let subject = format!("{} -[{}]-> {}", e.source, e.relation, e.target);
                out.insert(violation(
                    "inverse-label-mismatch",
                    subject,
                    format!("metadata.inverse must be \"{expected_inverse}\", found {other}"),
                ));
            }
        }
        if same_as_prev {
            if !dup_reported {
                let subject = format!("{} -[{}]-> {}", e.source, e.relation, e.target);
                out.insert(violation(
                    "duplicate-edge",
                    subject,
                    "the same structural edge is stored more than once",
                ));
                dup_reported = true;
            }
            continue;
        }
        prev = Some(key);
        if e.source == e.target {
            let subject = format!("{} -[{}]-> {}", e.source, e.relation, e.target);
            out.insert(violation(
                "self-part",
                subject,
                "a record cannot be a part of itself",
            ));
            continue;
        }
        if let Some(reverse) = pairs.get(&(e.target, e.source)) {
            let pair = if e.source < e.target {
                (e.source, e.target)
            } else {
                (e.target, e.source)
            };
            if reported_pairs.insert(pair) {
                out.insert(violation(
                    "reverse-edge",
                    format!("{} -> {}", e.target, e.source),
                    format!(
                        "'{}' -[{}]-> '{}' is stored, so the child -> parent edge [{}] closes a strongly connected component; drop it and keep the inverse reading in metadata.inverse",
                        e.source,
                        e.relation,
                        e.target,
                        reverse.join(", ")
                    ),
                ));
            }
        }
    }
    structural
}

/// A strongly connected component of two or more nodes, members sorted.
struct Component {
    members: Vec<String>,
    /// Whether some structural edge has both endpoints in this component.
    structural: bool,
}

/// Returns the node count and every component of two or more nodes, sorted.
/// Each node is mapped to its component once, so one pass over the edges
/// decides which components contain a structural edge.
fn compute_sccs(
    records: &[RecordRelations],
    edges: &[Edge<'_>],
    policy: &StructurePolicy,
) -> (usize, Vec<Component>) {
    let mut names: BTreeSet<&str> = records.iter().map(|r| r.id.as_str()).collect();
    for e in edges {
        names.insert(e.target);
    }
    let names: Vec<&str> = names.into_iter().collect();
    let index: BTreeMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (*n, i)).collect();
    let endpoints: Vec<(usize, usize)> = edges
        .iter()
        .map(|e| (index[e.source], index[e.target]))
        .collect();
    let mut adjacency = vec![Vec::new(); names.len()];
    for &(source, target) in &endpoints {
        adjacency[source].push(target);
    }
    for a in &mut adjacency {
        a.sort_unstable();
        a.dedup();
    }
    let groups: Vec<Vec<usize>> = strongly_connected(&adjacency)
        .into_iter()
        .filter(|c| c.len() > 1)
        .collect();

    const NO_COMPONENT: usize = usize::MAX;
    let mut component_of = vec![NO_COMPONENT; names.len()];
    for (c, group) in groups.iter().enumerate() {
        for &node in group {
            component_of[node] = c;
        }
    }
    let mut structural = vec![false; groups.len()];
    for (e, &(source, target)) in edges.iter().zip(&endpoints) {
        let c = component_of[source];
        if source != target
            && c != NO_COMPONENT
            && c == component_of[target]
            && !structural[c]
            && policy.inverses.contains_key(e.relation)
        {
            structural[c] = true;
        }
    }

    let mut components: Vec<Component> = groups
        .into_iter()
        .zip(structural)
        .map(|(group, structural)| {
            let mut members: Vec<String> =
                group.into_iter().map(|i| names[i].to_string()).collect();
            members.sort();
            Component {
                members,
                structural,
            }
        })
        .collect();
    // Components are disjoint, so their member lists are distinct and this
    // order equals sorting the member lists alone.
    components.sort_by(|a, b| a.members.cmp(&b.members));
    (names.len(), components)
}

pub fn verify_structure(records: &[RecordRelations], policy: &StructurePolicy) -> StructureReport {
    let mut out = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for r in records {
        if !seen.insert(r.id.as_str()) {
            out.insert(violation(
                "duplicate-record",
                &r.id,
                "the same record id appears more than once in the input",
            ));
        }
    }
    let edges = collect_sorted_edges(records);
    let structural = check_edges(&edges, policy, &mut out);
    let (nodes, components) = compute_sccs(records, &edges, policy);

    let mut sccs = Vec::with_capacity(components.len());
    for component in components {
        // Two-node components are reported above as reverse edges.
        if component.structural && component.members.len() >= 3 {
            out.insert(violation(
                "structural-cycle",
                component.members.join(", "),
                "a structural edge lies on a cycle; parts must form a directed acyclic graph",
            ));
        }
        sccs.push(component.members);
    }

    let violations: Vec<Violation> = out.into_iter().collect();
    StructureReport {
        ok: violations.is_empty(),
        records: records.len(),
        nodes,
        edges: edges.len(),
        structural_edges: structural,
        sccs,
        violations,
    }
}

/// Iterative Tarjan; returns components in reverse topological order.
fn strongly_connected(adjacency: &[Vec<usize>]) -> Vec<Vec<usize>> {
    const UNSEEN: usize = usize::MAX;
    let n = adjacency.len();
    let (mut index, mut low, mut on_stack) = (vec![UNSEEN; n], vec![0; n], vec![false; n]);
    let (mut stack, mut components, mut next) = (Vec::new(), Vec::new(), 0);
    for root in 0..n {
        if index[root] != UNSEEN {
            continue;
        }
        let mut frames = vec![(root, 0usize)];
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut child)) = frames.last_mut() {
            if let Some(&w) = adjacency[v].get(*child) {
                *child += 1;
                if index[w] == UNSEEN {
                    index[w] = next;
                    low[w] = next;
                    next += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    frames.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            frames.pop();
            if let Some(&(parent, _)) = frames.last() {
                low[parent] = low[parent].min(low[v]);
            }
            if low[v] == index[v] {
                let mut component = Vec::new();
                while let Some(w) = stack.pop() {
                    on_stack[w] = false;
                    component.push(w);
                    if w == v {
                        break;
                    }
                }
                components.push(component);
            }
        }
    }
    components
}
