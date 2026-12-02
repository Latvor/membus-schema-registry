//! Offline governance for workspace record graphs and domain-edition selections.
//!
//! `verify_structure` checks stored relations against the single-directed-edge
//! invariant for structural (part/whole) predicates: `has-part` is stored once,
//! on the parent, pointing at the child. The inverse reading (`part-of`) may
//! appear only as `metadata.inverse` on that edge. A stored child -> parent edge
//! of any predicate is a reverse edge and is refused, because together with the
//! parent's edge it forms a strongly connected component.
//!
//! `check_edition_migration` compares a workspace `system.json` with a proposed
//! replacement. Every pinned domain edition is read and its SHA-256 verified;
//! domains, predicates and schema bindings may be added but not dropped; edition
//! versions may only rise; a re-bound schema must still accept every record the
//! old schema accepted; and fields that identify the workspace stay frozen.
//!
//! Both checks are pure over their inputs and report violations in a stable order.
use crate::{digest, read_bounded, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub const HAS_PART: &str = "has-part";
pub const PART_OF: &str = "part-of";
pub const MAX_SYSTEM: usize = 256 * 1024;
pub const MAX_DOMAIN: usize = 4 * 1024 * 1024;
pub const MAX_GRAPH_INPUT: usize = 64 * 1024 * 1024;

/// Top-level `system.json` fields an edition migration may change. Every other
/// field identifies the workspace or its store and must be identical.
pub const MUTABLE_SYSTEM_FIELDS: &[&str] = &[
    "app_version",
    "catalogues",
    "core_version",
    "domains",
    "schema_bindings",
    "selection_account",
];
/// Mutable fields that must not move backwards.
pub const MONOTONIC_SYSTEM_FIELDS: &[&str] = &["app_version", "core_version"];

#[derive(Serialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Violation {
    pub code: &'static str,
    pub subject: String,
    pub detail: String,
}
fn violation(
    code: &'static str,
    subject: impl Into<String>,
    detail: impl Into<String>,
) -> Violation {
    Violation {
        code,
        subject: subject.into(),
        detail: detail.into(),
    }
}

/// Structural predicates and the inverse label each may carry in metadata only.
pub fn default_inverses() -> BTreeMap<String, String> {
    BTreeMap::from([(HAS_PART.to_string(), PART_OF.to_string())])
}

// ---------------------------------------------------------------- structure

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
    let inverse_labels: BTreeMap<&str, &str> = policy
        .inverses
        .iter()
        .map(|(p, i)| (i.as_str(), p.as_str()))
        .collect();

    // Every predicate stored per ordered pair.
    let mut pairs: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    for e in &edges {
        pairs
            .entry((e.source, e.target))
            .or_default()
            .push(e.relation);
    }

    let mut structural = 0;
    let mut reported_pairs = BTreeSet::new();
    for e in &edges {
        let subject = format!("{} -[{}]-> {}", e.source, e.relation, e.target);
        if let Some(vocabulary) = &policy.vocabulary {
            if !vocabulary.contains(e.relation) {
                out.insert(violation(
                    "undeclared-predicate",
                    &subject,
                    "the predicate is not declared by any selected domain edition",
                ));
            }
        }
        if let Some(forward) = inverse_labels.get(e.relation) {
            out.insert(violation(
                "inverse-as-predicate",
                &subject,
                format!(
                    "'{}' is the inverse label of '{forward}'; store '{forward}' once on the parent and keep '{}' in metadata.inverse",
                    e.relation, e.relation
                ),
            ));
        }
        let Some(expected_inverse) = policy.inverses.get(e.relation) else {
            continue;
        };
        structural += 1;
        if e.source == e.target {
            out.insert(violation(
                "self-part",
                &subject,
                "a record cannot be a part of itself",
            ));
        }
        match e.inverse {
            None => {}
            Some(Value::String(s)) if s == expected_inverse => {}
            Some(other) => {
                out.insert(violation(
                    "inverse-label-mismatch",
                    &subject,
                    format!("metadata.inverse must be \"{expected_inverse}\", found {other}"),
                ));
            }
        }
        let forward = &pairs[&(e.source, e.target)];
        if forward.iter().filter(|r| **r == e.relation).count() > 1 {
            out.insert(violation(
                "duplicate-edge",
                &subject,
                "the same structural edge is stored more than once",
            ));
        }
        if e.source == e.target {
            continue;
        }
        if let Some(reverse) = pairs.get(&(e.target, e.source)) {
            let key = if e.source < e.target {
                (e.source, e.target)
            } else {
                (e.target, e.source)
            };
            if reported_pairs.insert(key) {
                let mut reverse = reverse.clone();
                reverse.sort_unstable();
                reverse.dedup();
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

    // Components over every stored relation.
    let mut names: BTreeSet<&str> = records.iter().map(|r| r.id.as_str()).collect();
    for e in &edges {
        names.insert(e.target);
    }
    let names: Vec<&str> = names.into_iter().collect();
    let index: BTreeMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (*n, i)).collect();
    let mut adjacency = vec![Vec::new(); names.len()];
    for e in &edges {
        adjacency[index[e.source]].push(index[e.target]);
    }
    for a in &mut adjacency {
        a.sort_unstable();
        a.dedup();
    }
    let mut sccs: Vec<Vec<String>> = strongly_connected(&adjacency)
        .into_iter()
        .filter(|c| c.len() > 1)
        .map(|c| {
            let mut m: Vec<String> = c.into_iter().map(|i| names[i].to_string()).collect();
            m.sort();
            m
        })
        .collect();
    sccs.sort();
    for component in &sccs {
        // Two-node components are reported above as reverse edges.
        if component.len() < 3 {
            continue;
        }
        let members: BTreeSet<&str> = component.iter().map(String::as_str).collect();
        if edges.iter().any(|e| {
            policy.inverses.contains_key(e.relation)
                && members.contains(e.source)
                && members.contains(e.target)
        }) {
            out.insert(violation(
                "structural-cycle",
                component.join(", "),
                "a structural edge lies on a cycle; parts must form a directed acyclic graph",
            ));
        }
    }

    let violations: Vec<Violation> = out.into_iter().collect();
    StructureReport {
        ok: violations.is_empty(),
        records: records.len(),
        nodes: names.len(),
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

// ---------------------------------------------------------------- editions

/// The digest a workspace binds for a schema: SHA-256 of the canonical wire
/// encoding (keys sorted, two-space indent, trailing newline).
pub fn schema_binding_digest(schema: &Value) -> Result<String> {
    let mut text = serde_json::to_string_pretty(&sorted(schema))?;
    text.push('\n');
    Ok(digest(text.as_bytes()))
}
fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(o) => {
            let keys: BTreeMap<&String, &Value> = o.iter().collect();
            Value::Object(
                keys.into_iter()
                    .map(|(k, v)| (k.clone(), sorted(v)))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        _ => v.clone(),
    }
}

/// Dotted numeric edition version (`1`, `2.0.0`); trailing zero segments are
/// insignificant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditionVersion(Vec<u64>);
impl EditionVersion {
    pub fn parse(v: &Value) -> Option<Self> {
        let text = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.as_u64()?.to_string(),
            _ => return None,
        };
        let mut parts = text
            .split('.')
            .map(|p| {
                (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| p.parse().ok())
                    .flatten()
            })
            .collect::<Option<Vec<u64>>>()?;
        while parts.len() > 1 && parts.last() == Some(&0) {
            parts.pop();
        }
        Some(Self(parts))
    }
}
impl PartialOrd for EditionVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for EditionVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.cmp(&other.0)
    }
}

#[derive(Debug, Clone)]
pub struct DomainEdition {
    pub path: String,
    pub sha256: String,
    pub id: String,
    pub version: Value,
    pub predicates: BTreeSet<String>,
    pub inverses: BTreeMap<String, String>,
    pub requires: BTreeSet<String>,
    pub schemas: Map<String, Value>,
}

/// A loaded `system.json` and the domain editions its pins resolve to.
#[derive(Debug, Clone)]
pub struct SystemEdition {
    pub path: PathBuf,
    pub document: Map<String, Value>,
    pub domains: Vec<DomainEdition>,
    /// Pins that could not be read, parsed or verified.
    pub pin_violations: Vec<Violation>,
}
impl SystemEdition {
    pub fn load(path: &Path) -> Result<Self> {
        let document: Map<String, Value> =
            serde_json::from_slice(&read_bounded(path, MAX_SYSTEM)?)?;
        let base = path.parent().unwrap_or(Path::new("."));
        Ok(Self::resolve(path.into(), document, |p| {
            read_bounded(&base.join(p), MAX_DOMAIN)
        }))
    }
    /// Resolve pins through `read`, which receives each pin's `path` verbatim.
    pub fn resolve(
        path: PathBuf,
        document: Map<String, Value>,
        mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Self {
        let mut domains = Vec::new();
        let mut pin_violations = Vec::new();
        let pins = document.get("domains").and_then(Value::as_array).cloned();
        let Some(pins) = pins else {
            pin_violations.push(violation(
                "domains-missing",
                "domains",
                "system.json has no domains array",
            ));
            return Self {
                path,
                document,
                domains,
                pin_violations,
            };
        };
        for (i, pin) in pins.iter().enumerate() {
            let (Some(p), Some(want)) = (
                pin.get("path").and_then(Value::as_str),
                pin.get("sha256").and_then(Value::as_str),
            ) else {
                pin_violations.push(violation(
                    "pin-malformed",
                    format!("domains[{i}]"),
                    "a pin needs string path and sha256",
                ));
                continue;
            };
            let bytes = match read(p) {
                Ok(b) => b,
                Err(e) => {
                    pin_violations.push(violation("pin-unreadable", p, e.to_string()));
                    continue;
                }
            };
            let got = digest(&bytes);
            if got != want {
                pin_violations.push(violation(
                    "pin-digest-mismatch",
                    p,
                    format!("pinned {want}, file has {got}"),
                ));
                continue;
            }
            match parse_domain(p, want, &bytes) {
                Ok(d) => domains.push(d),
                Err(detail) => pin_violations.push(violation("domain-malformed", p, detail)),
            }
        }
        Self {
            path,
            document,
            domains,
            pin_violations,
        }
    }
    pub fn vocabulary(&self) -> BTreeSet<String> {
        self.domains
            .iter()
            .flat_map(|d| d.predicates.iter().cloned())
            .collect()
    }
    /// Built-in structural inverses plus any a domain edition declares.
    pub fn inverses(&self) -> BTreeMap<String, String> {
        let mut all = default_inverses();
        for d in &self.domains {
            all.extend(d.inverses.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        all
    }
    pub fn bindings(&self) -> BTreeMap<String, String> {
        self.document
            .get("schema_bindings")
            .and_then(Value::as_object)
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn parse_domain(
    path: &str,
    sha256: &str,
    bytes: &[u8],
) -> std::result::Result<DomainEdition, String> {
    let d: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let id = d
        .get("id")
        .and_then(Value::as_str)
        .ok_or("domain has no string id")?;
    let version = d.get("version").cloned().ok_or("domain has no version")?;
    let vocabulary = d.get("relation_vocabulary");
    let strings =
        |v: Option<&Value>, what: &str| -> std::result::Result<BTreeSet<String>, String> {
            match v {
                None | Some(Value::Null) => Ok(BTreeSet::new()),
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|x| {
                        x.as_str()
                            .map(str::to_string)
                            .ok_or(format!("{what} must be strings"))
                    })
                    .collect(),
                Some(_) => Err(format!("{what} must be an array")),
            }
        };
    let predicates = strings(
        vocabulary.and_then(|v| v.get("predicates")),
        "relation_vocabulary.predicates",
    )?;
    let inverses: BTreeMap<String, String> = match vocabulary.and_then(|v| v.get("inverses")) {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(Value::Object(o)) => o
            .iter()
            .map(|(k, v)| {
                v.as_str()
                    .map(|s| (k.clone(), s.to_string()))
                    .ok_or("relation_vocabulary.inverses values must be strings".to_string())
            })
            .collect::<std::result::Result<_, _>>()?,
        Some(_) => return Err("relation_vocabulary.inverses must be an object".into()),
    };
    let requires = strings(d.get("requires_domains"), "requires_domains")?;
    let schemas = match d.get("schemas") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(o)) => o.clone(),
        Some(_) => return Err("schemas must be an object".into()),
    };
    Ok(DomainEdition {
        path: path.into(),
        sha256: sha256.into(),
        id: id.into(),
        version,
        predicates,
        inverses,
        requires,
        schemas,
    })
}

fn field_version<'a>(s: &'a SystemEdition, k: &str) -> Option<(&'a Value, Option<EditionVersion>)> {
    s.document.get(k).map(|v| (v, EditionVersion::parse(v)))
}
fn domain_index<'a>(
    s: &'a SystemEdition,
    out: &mut BTreeSet<Violation>,
    label: &str,
) -> BTreeMap<String, &'a DomainEdition> {
    let mut m = BTreeMap::new();
    for d in &s.domains {
        if m.insert(d.id.clone(), d).is_some() {
            out.insert(violation(
                "duplicate-domain",
                &d.id,
                format!("{label} edition selects the domain more than once"),
            ));
        }
    }
    m
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct DomainChange {
    pub id: String,
    pub change: &'static str,
    pub from_version: Option<Value>,
    pub to_version: Option<Value>,
    pub from_sha256: Option<String>,
    pub to_sha256: Option<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct EditionReport {
    pub ok: bool,
    pub instance_id: Option<String>,
    pub domains: Vec<DomainChange>,
    pub added_predicates: Vec<String>,
    pub added_bindings: Vec<String>,
    pub rebound_kinds: Vec<String>,
    pub structural_predicates_governed: Vec<String>,
    pub violations: Vec<Violation>,
}

/// Decide whether `proposed` may replace `current` without stranding any
/// stored record, predicate or schema binding.
pub fn check_edition_migration(
    current: &SystemEdition,
    proposed: &SystemEdition,
    required_predicates: &BTreeSet<String>,
) -> EditionReport {
    let mut out = BTreeSet::new();
    for v in &current.pin_violations {
        let mut v = v.clone();
        v.detail = format!("current edition: {}", v.detail);
        out.insert(v);
    }
    out.extend(proposed.pin_violations.iter().cloned());

    // Frozen identity fields.
    let keys: BTreeSet<&String> = current
        .document
        .keys()
        .chain(proposed.document.keys())
        .collect();
    for k in keys {
        if MUTABLE_SYSTEM_FIELDS.contains(&k.as_str()) {
            continue;
        }
        let (a, b) = (current.document.get(k), proposed.document.get(k));
        if a != b {
            out.insert(violation(
                "frozen-field-changed",
                k.as_str(),
                format!(
                    "{} -> {}",
                    a.map_or("absent".into(), Value::to_string),
                    b.map_or("absent".into(), Value::to_string)
                ),
            ));
        }
    }
    for k in MONOTONIC_SYSTEM_FIELDS {
        match (field_version(current, k), field_version(proposed, k)) {
            (Some((_, Some(a))), Some((_, Some(b)))) if b < a => {
                out.insert(violation(
                    "version-regressed",
                    *k,
                    "the proposed version is lower",
                ));
            }
            (Some(_), None) => {
                out.insert(violation("frozen-field-changed", *k, "removed"));
            }
            (_, Some((v, None))) => {
                out.insert(violation("unparseable-version", *k, v.to_string()));
            }
            _ => {}
        }
    }

    // Domain editions.
    let before = domain_index(current, &mut out, "current");
    let after = domain_index(proposed, &mut out, "proposed");
    let mut domains = Vec::new();
    for id in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        let (a, b) = (before.get(id), after.get(id));
        let change = match (a, b) {
            (Some(_), None) => {
                out.insert(violation(
                    "domain-removed",
                    id.as_str(),
                    "records governed by this domain edition would lose their schemas and predicates",
                ));
                "removed"
            }
            (None, Some(_)) => "added",
            (Some(a), Some(b)) if a.sha256 == b.sha256 => "unchanged",
            (Some(a), Some(b)) => match (
                EditionVersion::parse(&a.version),
                EditionVersion::parse(&b.version),
            ) {
                (Some(va), Some(vb)) if vb > va => "upgraded",
                (Some(va), Some(vb)) if vb == va => {
                    out.insert(violation(
                        "edition-rewritten",
                        id.as_str(),
                        format!("version {} has different bytes; a changed edition needs a higher version", b.version),
                    ));
                    "rewritten"
                }
                (Some(_), Some(_)) => {
                    out.insert(violation(
                        "domain-downgraded",
                        id.as_str(),
                        format!("{} -> {}", a.version, b.version),
                    ));
                    "downgraded"
                }
                _ => {
                    out.insert(violation(
                        "unparseable-version",
                        id.as_str(),
                        format!("{} -> {}", a.version, b.version),
                    ));
                    "unknown"
                }
            },
            (None, None) => unreachable!(),
        };
        domains.push(DomainChange {
            id: id.clone(),
            change,
            from_version: a.map(|d| d.version.clone()),
            to_version: b.map(|d| d.version.clone()),
            from_sha256: a.map(|d| d.sha256.clone()),
            to_sha256: b.map(|d| d.sha256.clone()),
        });
    }
    for d in after.values() {
        for r in &d.requires {
            if !after.contains_key(r) {
                out.insert(violation(
                    "requirement-unsatisfied",
                    &d.id,
                    format!("requires domain '{r}', which the proposed edition does not select"),
                ));
            }
        }
    }

    // Relation vocabulary.
    let (vocab_before, vocab_after) = (current.vocabulary(), proposed.vocabulary());
    for p in vocab_before.difference(&vocab_after) {
        out.insert(violation(
            "predicate-removed",
            p.as_str(),
            "stored edges using this predicate would become undeclared",
        ));
    }
    for p in required_predicates.difference(&vocab_after) {
        out.insert(violation(
            "required-predicate-missing",
            p.as_str(),
            "no proposed domain edition declares this predicate",
        ));
    }
    for d in after.values() {
        for forward in d.inverses.keys() {
            if !vocab_after.contains(forward) {
                out.insert(violation(
                    "inverse-without-predicate",
                    &d.id,
                    format!("declares an inverse for undeclared predicate '{forward}'"),
                ));
            }
        }
    }
    let inverses = proposed.inverses();
    let mut governed = Vec::new();
    for (forward, inverse) in &inverses {
        if vocab_after.contains(forward) {
            governed.push(forward.clone());
            if vocab_after.contains(inverse) {
                out.insert(violation(
                    "inverse-declared-as-predicate",
                    inverse.as_str(),
                    format!(
                        "'{inverse}' is the metadata-only inverse of '{forward}'; declaring it permits a stored child -> parent edge"
                    ),
                ));
            }
        }
    }

    // Schema bindings.
    let schemas = |s: &SystemEdition, out: &mut BTreeSet<Violation>, label: &str| {
        let mut m: BTreeMap<String, Value> = BTreeMap::new();
        for d in &s.domains {
            for (kind, schema) in &d.schemas {
                match m.get(kind) {
                    Some(existing) if existing != schema => {
                        out.insert(violation(
                            "schema-ambiguous",
                            kind.as_str(),
                            format!("{label} domain editions define this kind differently"),
                        ));
                    }
                    _ => {
                        m.insert(kind.clone(), schema.clone());
                    }
                }
            }
        }
        m
    };
    let (schemas_before, schemas_after) = (
        schemas(current, &mut out, "current"),
        schemas(proposed, &mut out, "proposed"),
    );
    let (bind_before, bind_after) = (current.bindings(), proposed.bindings());
    let check_binding = |label: &str,
                         kind: &str,
                         want: &str,
                         s: &BTreeMap<String, Value>,
                         out: &mut BTreeSet<Violation>| {
        let Some(schema) = s.get(kind) else {
            out.insert(violation(
                "binding-unresolved",
                kind,
                format!("no {label} domain edition defines this kind"),
            ));
            return;
        };
        match schema_binding_digest(schema) {
            Ok(got) if got == want => {}
            Ok(got) => {
                out.insert(violation(
                    "binding-digest-mismatch",
                    kind,
                    format!("{label} binding {want}, schema encodes to {got}"),
                ));
            }
            Err(e) => {
                out.insert(violation("binding-digest-mismatch", kind, e.to_string()));
            }
        }
    };
    for (kind, want) in &bind_before {
        check_binding("current", kind, want, &schemas_before, &mut out);
    }
    for (kind, want) in &bind_after {
        check_binding("proposed", kind, want, &schemas_after, &mut out);
    }
    let mut rebound = Vec::new();
    for (kind, digest_before) in &bind_before {
        match bind_after.get(kind) {
            None => {
                out.insert(violation(
                    "binding-removed",
                    kind.as_str(),
                    "stored records of this kind would lose their schema",
                ));
            }
            Some(digest_after) if digest_after != digest_before => {
                rebound.push(kind.clone());
                if let (Some(old), Some(new)) = (schemas_before.get(kind), schemas_after.get(kind))
                {
                    let mut problems = Vec::new();
                    schema_accepts_superset(old, new, "$", &mut problems);
                    for p in problems {
                        out.insert(violation("schema-incompatible", kind.as_str(), p));
                    }
                }
            }
            Some(_) => {}
        }
    }
    let added_bindings = bind_after
        .keys()
        .filter(|k| !bind_before.contains_key(*k))
        .cloned()
        .collect();

    let violations: Vec<Violation> = out.into_iter().collect();
    EditionReport {
        ok: violations.is_empty(),
        instance_id: proposed
            .document
            .get("instance_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        domains,
        added_predicates: vocab_after.difference(&vocab_before).cloned().collect(),
        added_bindings,
        rebound_kinds: rebound,
        structural_predicates_governed: governed,
        violations,
    }
}

const ANNOTATIONS: &[&str] = &[
    "title",
    "description",
    "$comment",
    "examples",
    "default",
    "deprecated",
];

/// Conservative check that every instance `old` accepts is accepted by `new`.
/// Anything this cannot prove is reported.
pub fn schema_accepts_superset(old: &Value, new: &Value, at: &str, out: &mut Vec<String>) {
    if old == new {
        return;
    }
    let (Some(o), Some(n)) = (old.as_object(), new.as_object()) else {
        if new != &Value::Bool(true) {
            out.push(format!("{at}: schema changed and cannot be compared"));
        }
        return;
    };
    let keys: BTreeSet<&String> = o.keys().chain(n.keys()).collect();
    for k in keys {
        let (a, b) = (o.get(k), n.get(k));
        if a == b || ANNOTATIONS.contains(&k.as_str()) {
            continue;
        }
        let here = format!("{at}.{k}");
        match k.as_str() {
            "type" => {
                let types = |v: Option<&Value>| -> Option<BTreeSet<String>> {
                    match v? {
                        Value::String(s) => Some([s.clone()].into()),
                        Value::Array(a) => {
                            a.iter().map(|x| x.as_str().map(str::to_string)).collect()
                        }
                        _ => None,
                    }
                };
                match (types(a), types(b)) {
                    (_, None) if b.is_none() => {}
                    (Some(ta), Some(tb)) if ta.is_subset(&tb) => {}
                    _ => out.push(format!("{here}: narrows or changes the type")),
                }
            }
            "required" => {
                let set = |v: Option<&Value>| -> BTreeSet<String> {
                    v.and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                for field in set(b).difference(&set(a)) {
                    out.push(format!("{here}: adds required field '{field}'"));
                }
            }
            "enum" => match (a.and_then(Value::as_array), b.and_then(Value::as_array)) {
                (_, None) if b.is_none() => {}
                (Some(ea), Some(eb)) => {
                    for x in ea.iter().filter(|x| !eb.contains(x)) {
                        out.push(format!("{here}: drops allowed value {x}"));
                    }
                }
                _ => out.push(format!("{here}: adds an enumeration")),
            },
            "properties" => {
                let empty = Map::new();
                let pa = a.and_then(Value::as_object).unwrap_or(&empty);
                let pb = b.and_then(Value::as_object).unwrap_or(&empty);
                let closed = n.get("additionalProperties") == Some(&Value::Bool(false));
                for (name, sa) in pa {
                    match pb.get(name) {
                        Some(sb) => schema_accepts_superset(sa, sb, &format!("{here}.{name}"), out),
                        None if closed => out.push(format!(
                            "{here}: removes property '{name}' while additionalProperties is false"
                        )),
                        None => {}
                    }
                }
            }
            "additionalProperties" => match b {
                None | Some(Value::Bool(true)) => {}
                Some(Value::Bool(false)) => {
                    out.push(format!("{here}: closes additional properties"))
                }
                Some(sb) => match a {
                    Some(sa) if sa.is_object() => schema_accepts_superset(sa, sb, &here, out),
                    Some(Value::Bool(false)) => {}
                    _ => out.push(format!("{here}: constrains additional properties")),
                },
            },
            "items" => match (a, b) {
                (_, None) => {}
                (Some(sa), Some(sb)) => schema_accepts_superset(sa, sb, &here, out),
                (None, Some(_)) => out.push(format!("{here}: constrains array items")),
            },
            "anyOf" | "oneOf" => match (a.and_then(Value::as_array), b.and_then(Value::as_array)) {
                (_, None) if b.is_none() => {}
                (Some(xa), Some(xb)) if k == "anyOf" && xa.iter().all(|x| xb.contains(x)) => {}
                _ => out.push(format!("{here}: changes alternatives")),
            },
            "minLength" | "minimum" | "exclusiveMinimum" | "minItems" | "minProperties" => {
                match (a.and_then(Value::as_f64), b.and_then(Value::as_f64)) {
                    (_, None) if b.is_none() => {}
                    (Some(x), Some(y)) if y <= x => {}
                    _ => out.push(format!("{here}: raises a lower bound")),
                }
            }
            "maxLength" | "maximum" | "exclusiveMaximum" | "maxItems" | "maxProperties" => {
                match (a.and_then(Value::as_f64), b.and_then(Value::as_f64)) {
                    (_, None) if b.is_none() => {}
                    (Some(x), Some(y)) if y >= x => {}
                    _ => out.push(format!("{here}: lowers an upper bound")),
                }
            }
            _ if b.is_none() => {}
            _ => out.push(format!("{here}: changed and cannot be proven compatible")),
        }
    }
}
