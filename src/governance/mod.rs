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
mod editions;
mod structure;
mod superset;

use serde::Serialize;
use std::collections::BTreeMap;

pub use editions::{
    check_edition_migration, check_edition_migration_with_options, schema_binding_digest,
    DomainChange, DomainEdition, EditionReport, EditionVersion, MigrationOptions, SystemEdition,
};
pub use structure::{
    parse_records, verify_content_pointers, verify_structure, ContentPointerPolicy,
    RecordRelations, Relation, StructurePolicy, StructureReport,
};
pub use superset::{find_disallowed_keywords, schema_accepts_superset};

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

pub(crate) fn violation(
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
