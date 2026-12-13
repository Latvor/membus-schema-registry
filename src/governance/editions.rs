//! Governed domain-edition loading, pin verification, and upgrade checks.
use super::{
    default_inverses,
    superset::{find_disallowed_keywords, schema_accepts_superset},
    violation, Violation, MAX_DOMAIN, MAX_SYSTEM, MONOTONIC_SYSTEM_FIELDS, MUTABLE_SYSTEM_FIELDS,
};
use crate::{digest, read_bounded, Result};
use serde::Serialize;
use serde_json::{
    ser::{Formatter, PrettyFormatter},
    Map, Serializer, Value,
};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

const MAX_AMBIGUOUS_LITERALS: usize = 16;

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Scan raw JSON bytes (already bounded by `MAX_DOMAIN`) for integer literals
/// that `serde_json` parses as `f64` while Python `json.loads` keeps them as
/// exact integers: `-0` and integers outside `i64::MIN..=u64::MAX`.
fn scan_ambiguous_int_literals(bytes: &[u8]) -> Vec<String> {
    let mut found = BTreeSet::new();
    let mut i = 0;
    let n = bytes.len();
    while i < n {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < n {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(n);
                        continue;
                    }
                    if bytes[i] == b'"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                i += 1;
                let mut has_float_marker = false;
                while i < n {
                    match bytes[i] {
                        b'0'..=b'9' => i += 1,
                        b'.' | b'e' | b'E' => {
                            has_float_marker = true;
                            i += 1;
                        }
                        b'+' | b'-' if has_float_marker => i += 1,
                        _ => break,
                    }
                }
                if !has_float_marker {
                    if let Ok(tok) = std::str::from_utf8(&bytes[start..i]) {
                        let ambiguous = if tok == "-0" {
                            true
                        } else if tok.starts_with('-') {
                            tok.parse::<i64>().is_err()
                        } else {
                            tok.parse::<u64>().is_err()
                        };
                        if ambiguous {
                            found.insert(tok.to_string());
                            if found.len() >= MAX_AMBIGUOUS_LITERALS {
                                break;
                            }
                        }
                    }
                }
            }
            _ => i += 1,
        }
    }
    found.into_iter().collect()
}

/// Formats finite IEEE-754 floats to match Python's `json.dumps` (`repr` mode:
/// shortest round-trip decimal, scientific notation for `exp < -4` or `exp >= 16`
/// with explicit exponent sign and at least two exponent digits, fixed-point with
/// `.0` otherwise).
fn format_python_f64(value: f64) -> io::Result<String> {
    if !value.is_finite() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "non-finite float in schema",
        ));
    }
    if value == 0.0 {
        return Ok(if value.is_sign_negative() {
            "-0.0".into()
        } else {
            "0.0".into()
        });
    }
    let sign = if value.is_sign_negative() { "-" } else { "" };
    let exp_str = format!("{:e}", value.abs());
    let (mantissa, exp_part) = exp_str
        .split_once('e')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing float exponent"))?;
    let exp: i32 = exp_part
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid float exponent"))?;
    let digits: String = mantissa.chars().filter(|&c| c != '.').collect();
    if !(-4..16).contains(&exp) {
        let body = if digits.len() == 1 {
            digits
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        let exp_sign = if exp >= 0 { '+' } else { '-' };
        Ok(format!("{sign}{body}e{exp_sign}{:02}", exp.unsigned_abs()))
    } else if exp < 0 {
        Ok(format!("{sign}0.{}{digits}", "0".repeat((-exp - 1) as usize)))
    } else {
        let int_len = (exp as usize) + 1;
        if int_len >= digits.len() {
            Ok(format!(
                "{sign}{digits}{}.0",
                "0".repeat(int_len - digits.len())
            ))
        } else {
            Ok(format!(
                "{sign}{}.{}",
                &digits[..int_len],
                &digits[int_len..]
            ))
        }
    }
}

struct PythonJsonFormatter<'a>(PrettyFormatter<'a>);

impl<'a> Formatter for PythonJsonFormatter<'a> {
    fn write_f32<W>(&mut self, writer: &mut W, value: f32) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        writer.write_all(format_python_f64(f64::from(value))?.as_bytes())
    }
    fn write_f64<W>(&mut self, writer: &mut W, value: f64) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        writer.write_all(format_python_f64(value)?.as_bytes())
    }
    fn begin_array<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        self.0.begin_array(writer)
    }
    fn end_array<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        self.0.end_array(writer)
    }
    fn begin_array_value<W>(&mut self, writer: &mut W, first: bool) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        self.0.begin_array_value(writer, first)
    }
    fn end_array_value<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        self.0.end_array_value(writer)
    }
    fn begin_object<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        self.0.begin_object(writer)
    }
    fn end_object<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        self.0.end_object(writer)
    }
    fn begin_object_key<W>(&mut self, writer: &mut W, first: bool) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        self.0.begin_object_key(writer, first)
    }
    fn end_object_key<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        self.0.end_object_key(writer)
    }
    fn begin_object_value<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        self.0.begin_object_value(writer)
    }
    fn end_object_value<W>(&mut self, writer: &mut W) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        self.0.end_object_value(writer)
    }
}

/// The digest a workspace binds for a schema: SHA-256 of the canonical wire
/// encoding (keys sorted, two-space indent, Python-compatible float rendering,
/// trailing newline).
pub fn schema_binding_digest(schema: &Value) -> Result<String> {
    let mut buf = Vec::new();
    let mut serializer =
        Serializer::with_formatter(&mut buf, PythonJsonFormatter(PrettyFormatter::new()));
    sorted(schema).serialize(&mut serializer)?;
    buf.push(b'\n');
    Ok(digest(&buf))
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
    pub provenance_self_loop_relations: BTreeSet<String>,
    pub inverses: BTreeMap<String, String>,
    pub requires: BTreeSet<String>,
    pub schemas: Map<String, Value>,
    pub imports: BTreeMap<String, String>,
    pub ambiguous_int_literals: Vec<String>,
}

/// A loaded `system.json` and the domain editions its pins resolve to.
#[derive(Debug, Clone)]
pub struct SystemEdition {
    pub path: PathBuf,
    /// SHA-256 of the exact `system.json` bytes read, when loaded from bytes.
    pub sha256: Option<String>,
    pub document: Map<String, Value>,
    pub domains: Vec<DomainEdition>,
    /// Pins that could not be read, parsed or verified.
    pub pin_violations: Vec<Violation>,
}

impl SystemEdition {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = read_bounded(path, MAX_SYSTEM)?;
        let sha = digest(&bytes);
        let document: Map<String, Value> = serde_json::from_slice(&bytes)?;
        let base = path.parent().unwrap_or(Path::new("."));
        Ok(Self::resolve(path.into(), document, |p| {
            read_bounded(&base.join(p), MAX_DOMAIN)
        })
        .with_sha256(sha))
    }

    pub fn with_sha256(mut self, sha256: impl Into<String>) -> Self {
        self.sha256 = Some(sha256.into());
        self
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
                sha256: None,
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
            sha256: None,
            document,
            domains,
            pin_violations,
        }
    }

    pub fn vocabulary(&self) -> BTreeSet<String> {
        self.domains
            .iter()
            .flat_map(|d| {
                d.predicates
                    .iter()
                    .chain(d.provenance_self_loop_relations.iter())
                    .cloned()
            })
            .collect()
    }

    /// Built-in structural inverses.
    pub fn inverses(&self) -> BTreeMap<String, String> {
        default_inverses()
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

fn parse_vocab_strings(
    v: Option<&Value>,
    what: &str,
) -> std::result::Result<BTreeSet<String>, String> {
    match v {
        None | Some(Value::Null) => Ok(BTreeSet::new()),
        Some(Value::Array(a)) => {
            let mut set = BTreeSet::new();
            for x in a {
                let s = x
                    .as_str()
                    .ok_or_else(|| format!("{what} must be a list of nonempty strings"))?;
                if s.trim().is_empty() {
                    return Err(format!("{what} must be a list of nonempty strings"));
                }
                if !set.insert(s.to_string()) {
                    return Err(format!("{what} contains duplicates"));
                }
            }
            Ok(set)
        }
        Some(_) => Err(format!("{what} must be an array")),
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

    let (predicates, provenance_self_loop_relations) = match d.get("relation_vocabulary") {
        None | Some(Value::Null) => (BTreeSet::new(), BTreeSet::new()),
        Some(Value::Object(vocab)) => {
            let extra: Vec<&str> = vocab
                .keys()
                .map(String::as_str)
                .filter(|k| *k != "predicates" && *k != "provenance_self_loop_relations")
                .collect();
            if !extra.is_empty() {
                return Err(format!(
                    "relation_vocabulary unknown fields: {}",
                    extra.join(", ")
                ));
            }
            let predicates =
                parse_vocab_strings(vocab.get("predicates"), "relation_vocabulary.predicates")?;
            let self_loops = parse_vocab_strings(
                vocab.get("provenance_self_loop_relations"),
                "relation_vocabulary.provenance_self_loop_relations",
            )?;
            (predicates, self_loops)
        }
        Some(_) => return Err("relation_vocabulary must be an object".into()),
    };

    let requires = match d.get("requires_domains") {
        None | Some(Value::Null) => BTreeSet::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "requires_domains must be strings".to_string())
            })
            .collect::<std::result::Result<_, _>>()?,
        Some(_) => return Err("requires_domains must be an array".into()),
    };

    let schemas = match d.get("schemas") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(o)) => o.clone(),
        Some(_) => return Err("schemas must be an object".into()),
    };

    let imports = match d.get("schema_imports") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(Value::Object(o)) => {
            let mut m = BTreeMap::new();
            for (kind, dig) in o {
                let s = dig
                    .as_str()
                    .ok_or_else(|| format!("schema_imports.{kind} must be a 64-hex sha256 string"))?;
                if !is_hex64(s) {
                    return Err(format!(
                        "schema_imports.{kind} must be a 64-hex sha256 string"
                    ));
                }
                m.insert(kind.clone(), s.to_string());
            }
            m
        }
        Some(_) => return Err("schema_imports must be an object".into()),
    };

    let ambiguous_int_literals = scan_ambiguous_int_literals(bytes);

    Ok(DomainEdition {
        path: path.into(),
        sha256: sha256.into(),
        id: id.into(),
        version,
        predicates,
        provenance_self_loop_relations,
        inverses: BTreeMap::new(),
        requires,
        schemas,
        imports,
        ambiguous_int_literals,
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

#[derive(Debug, Clone, Default)]
pub struct MigrationOptions {
    pub required_predicates: BTreeSet<String>,
    /// Optional caller-supplied JSON Schema keyword allow-list for added or
    /// rebound kinds. When set, keywords outside the list produce
    /// `schema-outside-applied-dialect`.
    pub allowed_dialect_keywords: Option<BTreeSet<String>>,
    /// Optional content-addressed schema directory (`<dir>/<sha256>`) for
    /// exact-digest body verification of imported kinds on rebind.
    pub schema_store: Option<PathBuf>,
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
    pub current_sha256: Option<String>,
    pub proposed_sha256: Option<String>,
    pub domains: Vec<DomainChange>,
    pub added_predicates: Vec<String>,
    pub added_bindings: Vec<String>,
    pub rebound_kinds: Vec<String>,
    pub structural_predicates_governed: Vec<String>,
    pub violations: Vec<Violation>,
}

fn check_system_fields(
    current: &SystemEdition,
    proposed: &SystemEdition,
    out: &mut BTreeSet<Violation>,
) {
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
            (Some((va, None)), None) => {
                out.insert(violation(
                    "unparseable-version",
                    *k,
                    format!("current edition: {va}"),
                ));
                out.insert(violation("frozen-field-changed", *k, "removed"));
            }
            (Some(_), None) => {
                out.insert(violation("frozen-field-changed", *k, "removed"));
            }
            (Some((va, None)), Some((vb, None))) => {
                out.insert(violation(
                    "unparseable-version",
                    *k,
                    format!("current edition: {va}"),
                ));
                out.insert(violation("unparseable-version", *k, vb.to_string()));
            }
            (Some((va, None)), Some((_, Some(_)))) => {
                out.insert(violation(
                    "unparseable-version",
                    *k,
                    format!("current edition: {va}"),
                ));
            }
            (_, Some((v, None))) => {
                out.insert(violation("unparseable-version", *k, v.to_string()));
            }
            _ => {}
        }
    }
}

fn check_domains<'a>(
    current: &SystemEdition,
    proposed: &'a SystemEdition,
    out: &mut BTreeSet<Violation>,
) -> (Vec<DomainChange>, BTreeMap<String, &'a DomainEdition>) {
    let before = domain_index(current, out, "current");
    let after = domain_index(proposed, out, "proposed");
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
            (None, Some(b)) => {
                if current.pin_violations.iter().any(|v| v.subject == b.path) {
                    out.insert(violation(
                        "domain-unverified",
                        id.as_str(),
                        format!(
                            "current pin '{}' failed verification, so upgrade checks could not run",
                            b.path
                        ),
                    ));
                    "unverified"
                } else {
                    "added"
                }
            }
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
                        format!(
                            "version {} has different bytes; a changed edition needs a higher version",
                            b.version
                        ),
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
    (domains, after)
}

fn check_vocabulary(
    current: &SystemEdition,
    proposed: &SystemEdition,
    _after: &BTreeMap<String, &DomainEdition>,
    required_predicates: &BTreeSet<String>,
    out: &mut BTreeSet<Violation>,
) -> (Vec<String>, Vec<String>) {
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
    let inverses = default_inverses();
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
    let added_predicates = vocab_after.difference(&vocab_before).cloned().collect();
    (added_predicates, governed)
}

struct CollectedSchemas {
    local: BTreeMap<String, (Value, Vec<String>)>,
    imports: BTreeMap<String, String>,
}

fn collect_schemas(
    s: &SystemEdition,
    out: &mut BTreeSet<Violation>,
    label: &str,
) -> CollectedSchemas {
    let mut local: BTreeMap<String, (Value, Vec<String>)> = BTreeMap::new();
    let mut imports: BTreeMap<String, String> = BTreeMap::new();
    for d in &s.domains {
        for (kind, schema) in &d.schemas {
            match local.get(kind) {
                Some((existing, _)) if existing != schema => {
                    out.insert(violation(
                        "schema-ambiguous",
                        kind.as_str(),
                        format!("{label} domain editions define this kind differently"),
                    ));
                }
                _ => {
                    local.insert(
                        kind.clone(),
                        (schema.clone(), d.ambiguous_int_literals.clone()),
                    );
                }
            }
        }
        for (kind, imp_digest) in &d.imports {
            match imports.get(kind) {
                Some(existing) if existing != imp_digest => {
                    out.insert(violation(
                        "schema-ambiguous",
                        kind.as_str(),
                        format!("{label} domain editions import this kind with different digests"),
                    ));
                }
                _ => {
                    imports.insert(kind.clone(), imp_digest.clone());
                }
            }
        }
    }
    for (kind, imp_digest) in &imports {
        if let Some((schema, _)) = local.get(kind) {
            let same = schema_binding_digest(schema).is_ok_and(|got| got == *imp_digest);
            if !same {
                out.insert(violation(
                    "schema-ambiguous",
                    kind.as_str(),
                    format!("{label} domain editions define this kind locally and import a different digest"),
                ));
            }
        }
    }
    CollectedSchemas { local, imports }
}

fn verify_binding(
    label: &str,
    kind: &str,
    want: &str,
    schemas: &CollectedSchemas,
    out: &mut BTreeSet<Violation>,
) {
    if let Some((schema, ambiguous_literals)) = schemas.local.get(kind) {
        match schema_binding_digest(schema) {
            Ok(got) if got == want => {}
            Ok(_) if !ambiguous_literals.is_empty() => {
                out.insert(violation(
                    "binding-digest-unverifiable",
                    kind,
                    format!(
                        "{label} binding {want} cannot be verified: defining domain contains integer literals [{}] that lose exact Python integer encoding under f64 parsing",
                        ambiguous_literals.join(", ")
                    ),
                ));
            }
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
        return;
    }
    if let Some(imp_digest) = schemas.imports.get(kind) {
        if imp_digest != want {
            out.insert(violation(
                "binding-digest-mismatch",
                kind,
                format!("{label} binding {want}, schema_imports pins {imp_digest}"),
            ));
        }
        return;
    }
    out.insert(violation(
        "binding-unresolved",
        kind,
        format!("no {label} domain edition defines this kind"),
    ));
}

fn load_verified_schema_from_store(store: Option<&Path>, want_digest: &str) -> Option<Value> {
    let dir = store?;
    if !is_hex64(want_digest) {
        return None;
    }
    let bytes = read_bounded(&dir.join(want_digest), MAX_DOMAIN).ok()?;
    let schema: Value = serde_json::from_slice(&bytes).ok()?;
    let got = schema_binding_digest(&schema).ok()?;
    (got == want_digest).then_some(schema)
}

fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// `schema_bindings` must be absent or an object of digest strings.
/// `SystemEdition::bindings` skips anything else, so it is reported here rather
/// than silently treated as unbound.
fn malformed_bindings(s: &SystemEdition) -> Vec<Violation> {
    match s.document.get("schema_bindings") {
        None => Vec::new(),
        Some(Value::Object(o)) => o
            .iter()
            .filter(|(_, v)| !v.is_string())
            .map(|(kind, v)| {
                violation(
                    "binding-malformed",
                    kind.as_str(),
                    format!("a binding must be a digest string, not {}", json_type(v)),
                )
            })
            .collect(),
        Some(v) => vec![violation(
            "binding-malformed",
            "schema_bindings",
            format!(
                "schema_bindings must be an object of digest strings, not {}",
                json_type(v)
            ),
        )],
    }
}

fn check_bindings(
    current: &SystemEdition,
    proposed: &SystemEdition,
    options: &MigrationOptions,
    out: &mut BTreeSet<Violation>,
) -> (Vec<String>, Vec<String>) {
    for mut v in malformed_bindings(current) {
        v.detail = format!("current edition: {}", v.detail);
        out.insert(v);
    }
    out.extend(malformed_bindings(proposed));
    let schemas_before = collect_schemas(current, out, "current");
    let schemas_after = collect_schemas(proposed, out, "proposed");
    let (bind_before, bind_after) = (current.bindings(), proposed.bindings());
    for (kind, want) in &bind_before {
        verify_binding("current", kind, want, &schemas_before, out);
    }
    for (kind, want) in &bind_after {
        verify_binding("proposed", kind, want, &schemas_after, out);
    }
    let store = options.schema_store.as_deref();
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
                let old_owned = schemas_before
                    .local
                    .get(kind)
                    .map(|(s, _)| s.clone())
                    .or_else(|| load_verified_schema_from_store(store, digest_before));
                let new_owned = schemas_after
                    .local
                    .get(kind)
                    .map(|(s, _)| s.clone())
                    .or_else(|| load_verified_schema_from_store(store, digest_after));
                match (old_owned.as_ref(), new_owned.as_ref()) {
                    (Some(old), Some(new)) => {
                        let mut problems = Vec::new();
                        schema_accepts_superset(old, new, "$", &mut problems);
                        for p in problems {
                            out.insert(violation("schema-incompatible", kind.as_str(), p));
                        }
                    }
                    _ => {
                        out.insert(violation(
                            "rebind-unverifiable",
                            kind.as_str(),
                            format!(
                                "cannot verify superset compatibility for rebind {digest_before} -> {digest_after} without both schema bodies"
                            ),
                        ));
                    }
                }
            }
            Some(_) => {}
        }
    }
    let added_bindings: Vec<String> = bind_after
        .keys()
        .filter(|k| !bind_before.contains_key(*k))
        .cloned()
        .collect();
    if let Some(allowed) = options.allowed_dialect_keywords.as_ref() {
        for kind in added_bindings.iter().chain(rebound.iter()) {
            let body = schemas_after
                .local
                .get(kind)
                .map(|(s, _)| s.clone())
                .or_else(|| {
                    bind_after
                        .get(kind)
                        .and_then(|dig| load_verified_schema_from_store(store, dig))
                });
            if let Some(schema) = body.as_ref() {
                let mut disallowed = Vec::new();
                find_disallowed_keywords(schema, allowed, "$", &mut disallowed);
                for msg in disallowed {
                    out.insert(violation(
                        "schema-outside-applied-dialect",
                        kind.as_str(),
                        msg,
                    ));
                }
            }
        }
    }
    (added_bindings, rebound)
}

/// Decide whether `proposed` may replace `current` without stranding any
/// stored record, predicate or schema binding.
pub fn check_edition_migration(
    current: &SystemEdition,
    proposed: &SystemEdition,
    required_predicates: &BTreeSet<String>,
) -> EditionReport {
    let options = MigrationOptions {
        required_predicates: required_predicates.clone(),
        allowed_dialect_keywords: None,
        schema_store: None,
    };
    check_edition_migration_with_options(current, proposed, &options)
}

/// Decide whether `proposed` may replace `current`, with optional applied
/// dialect enforcement and content-addressed schema body resolution.
pub fn check_edition_migration_with_options(
    current: &SystemEdition,
    proposed: &SystemEdition,
    options: &MigrationOptions,
) -> EditionReport {
    let mut out = BTreeSet::new();
    for v in &current.pin_violations {
        let mut v = v.clone();
        v.detail = format!("current edition: {}", v.detail);
        out.insert(v);
    }
    out.extend(proposed.pin_violations.iter().cloned());

    check_system_fields(current, proposed, &mut out);
    let (domains, after) = check_domains(current, proposed, &mut out);
    let (added_predicates, governed) = check_vocabulary(
        current,
        proposed,
        &after,
        &options.required_predicates,
        &mut out,
    );
    let (added_bindings, rebound) = check_bindings(current, proposed, options, &mut out);

    let violations: Vec<Violation> = out.into_iter().collect();
    EditionReport {
        ok: violations.is_empty(),
        instance_id: proposed
            .document
            .get("instance_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        current_sha256: current.sha256.clone(),
        proposed_sha256: proposed.sha256.clone(),
        domains,
        added_predicates,
        added_bindings,
        rebound_kinds: rebound,
        structural_predicates_governed: governed,
        violations,
    }
}
