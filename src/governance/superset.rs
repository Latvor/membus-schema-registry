//! Conservative JSON Schema superset checking for backward-compatible upgrades.
use serde_json::{Map, Number, Value};
use std::{cmp::Ordering, collections::BTreeSet};

const ANNOTATIONS: &[&str] = &[
    "title",
    "description",
    "$comment",
    "examples",
    "default",
    "deprecated",
];

fn is_permissive_schema(v: &Value) -> bool {
    match v {
        Value::Bool(true) => true,
        Value::Object(o) => o.keys().all(|k| ANNOTATIONS.contains(&k.as_str())),
        _ => false,
    }
}

fn exact_int(n: &Number) -> Option<i128> {
    if let Some(i) = n.as_i64() {
        Some(i128::from(i))
    } else {
        n.as_u64().map(i128::from)
    }
}

/// Exact mathematical ordering between an `i128` and a finite `f64`.
fn cmp_i128_f64(i: i128, f: f64) -> Option<Ordering> {
    if !f.is_finite() {
        return None;
    }
    // 2^127 is exactly representable as f64; i128 covers [-2^127, 2^127 - 1].
    const TWO_POW_127: f64 = 170_141_183_460_469_231_731_687_303_715_884_105_728.0;
    if f < -TWO_POW_127 {
        return Some(Ordering::Greater);
    }
    if f >= TWO_POW_127 {
        return Some(Ordering::Less);
    }
    let trunc = f.trunc();
    let frac = f - trunc;
    let ft = trunc as i128;
    Some(match i.cmp(&ft) {
        Ordering::Equal => {
            if frac > 0.0 {
                Ordering::Less
            } else if frac < 0.0 {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
        other => other,
    })
}

/// Exact mathematical comparison of two JSON numbers without lossy `i64`/`u64`
/// to `f64` rounding. Returns `None` on non-finite values so callers fail closed.
fn compare_json_numbers(a: &Number, b: &Number) -> Option<Ordering> {
    match (exact_int(a), exact_int(b)) {
        (Some(ia), Some(ib)) => Some(ia.cmp(&ib)),
        (Some(ia), None) => cmp_i128_f64(ia, b.as_f64()?),
        (None, Some(ib)) => cmp_i128_f64(ib, a.as_f64()?).map(Ordering::reverse),
        (None, None) => {
            let (fa, fb) = (a.as_f64()?, b.as_f64()?);
            if !fa.is_finite() || !fb.is_finite() {
                return None;
            }
            fa.partial_cmp(&fb)
        }
    }
}

fn check_type(a: Option<&Value>, b: Option<&Value>, here: &str, out: &mut Vec<String>) {
    let types = |v: Option<&Value>| -> Option<BTreeSet<String>> {
        match v? {
            Value::String(s) => Some([s.clone()].into()),
            Value::Array(a) => a.iter().map(|x| x.as_str().map(str::to_string)).collect(),
            _ => None,
        }
    };
    match (types(a), types(b)) {
        (_, None) if b.is_none() => {}
        (Some(ta), Some(tb)) if ta.is_subset(&tb) => {}
        _ => out.push(format!("{here}: narrows or changes the type")),
    }
}

fn check_properties(
    old_obj: &Map<String, Value>,
    new_obj: &Map<String, Value>,
    here: &str,
    out: &mut Vec<String>,
) {
    let empty = Map::new();
    let pa = match old_obj.get("properties") {
        None => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => {
            out.push(format!(
                "{here}: malformed properties map and cannot be proven compatible"
            ));
            return;
        }
    };
    let pb = match new_obj.get("properties") {
        None => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => {
            out.push(format!(
                "{here}: malformed properties map and cannot be proven compatible"
            ));
            return;
        }
    };
    let old_additional = old_obj.get("additionalProperties");
    let new_additional = new_obj.get("additionalProperties");

    for (name, sa) in pa {
        match pb.get(name) {
            Some(sb) => compare(sa, sb, &format!("{here}.{name}"), out),
            None => match new_additional {
                Some(Value::Bool(false)) => out.push(format!(
                    "{here}: removes property '{name}' while additionalProperties is false"
                )),
                Some(sb) if !is_permissive_schema(sb) => {
                    compare(sa, sb, &format!("{here}.{name}"), out)
                }
                _ => {}
            },
        }
    }

    // A name an old pattern matched was governed by that pattern rather than by
    // additionalProperties; without matching the regex, its old constraint is unknown.
    let old_patterns = old_obj
        .get("patternProperties")
        .and_then(Value::as_object)
        .is_some_and(|p| !p.is_empty());
    for (name, sb) in pb {
        if pa.contains_key(name) {
            continue;
        }
        if old_patterns && !is_permissive_schema(sb) {
            out.push(format!(
                "{here}.{name}: adds constraining property while patternProperties may govern it"
            ));
            continue;
        }
        match old_additional {
            Some(Value::Bool(false)) => {}
            Some(sa) if !is_permissive_schema(sa) => {
                compare(sa, sb, &format!("{here}.{name}"), out)
            }
            _ if is_permissive_schema(sb) => {}
            _ => out.push(format!(
                "{here}.{name}: adds constraining property while additionalProperties was open"
            )),
        }
    }
}

fn check_additional_properties(
    a: Option<&Value>,
    b: Option<&Value>,
    here: &str,
    out: &mut Vec<String>,
) {
    match b {
        None | Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => out.push(format!("{here}: closes additional properties")),
        Some(sb) => match a {
            Some(sa) if sa.is_object() => compare(sa, sb, here, out),
            Some(Value::Bool(false)) => {}
            _ if is_permissive_schema(sb) => {}
            _ => out.push(format!("{here}: constrains additional properties")),
        },
    }
}

fn check_keyword(
    old_obj: &Map<String, Value>,
    new_obj: &Map<String, Value>,
    key: &str,
    here: &str,
    out: &mut Vec<String>,
) {
    let (a, b) = (old_obj.get(key), new_obj.get(key));
    match key {
        "type" => check_type(a, b, here, out),
        "required" => {
            let parse_required = |v: Option<&Value>| -> Option<BTreeSet<String>> {
                match v {
                    None => Some(BTreeSet::new()),
                    Some(Value::Array(arr)) => arr
                        .iter()
                        .map(|x| x.as_str().map(str::to_string))
                        .collect(),
                    Some(_) => None,
                }
            };
            match (parse_required(a), parse_required(b)) {
                (Some(ra), Some(rb)) => {
                    for field in rb.difference(&ra) {
                        out.push(format!("{here}: adds required field '{field}'"));
                    }
                }
                _ => out.push(format!(
                    "{here}: malformed required list and cannot be proven compatible"
                )),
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
        "properties" => check_properties(old_obj, new_obj, here, out),
        "additionalProperties" => check_additional_properties(a, b, here, out),
        "patternProperties" => match b {
            None if new_obj
                .get("additionalProperties")
                .is_some_and(|ap| !is_permissive_schema(ap)) =>
            {
                out.push(format!(
                    "{here}: removes patternProperties while additionalProperties is constrained"
                ));
            }
            None => {}
            Some(_) => out.push(format!("{here}: changed and cannot be proven compatible")),
        },
        // Without prefixItems, items and unevaluatedItems apply from the first element.
        "prefixItems" => match b {
            None if ["items", "unevaluatedItems"]
                .iter()
                .any(|k| new_obj.get(*k).is_some_and(|s| !is_permissive_schema(s))) =>
            {
                out.push(format!(
                    "{here}: removes prefixItems while items is constrained"
                ));
            }
            None => {}
            Some(_) => out.push(format!("{here}: changed and cannot be proven compatible")),
        },
        // `contains` without minContains requires at least one match.
        "minContains" => {
            let default_one = Number::from(1u64);
            let nb = match b {
                Some(v) => v.as_number(),
                None if new_obj.contains_key("contains") => Some(&default_one),
                None => return,
            };
            match (a.and_then(Value::as_number), nb) {
                (Some(x), Some(y))
                    if matches!(
                        compare_json_numbers(y, x),
                        Some(Ordering::Less | Ordering::Equal)
                    ) => {}
                _ => out.push(format!("{here}: raises a lower bound")),
            }
        }
        "$defs" | "definitions" => {
            out.push(format!("{here}: changed and cannot be proven compatible"));
        }
        "items" => match (a, b) {
            (_, None) => {}
            (Some(sa), Some(sb)) => compare(sa, sb, here, out),
            (None, Some(_)) => out.push(format!("{here}: constrains array items")),
        },
        "anyOf" | "oneOf" => match (a.and_then(Value::as_array), b.and_then(Value::as_array)) {
            (_, None) if b.is_none() => {}
            (Some(xa), Some(xb)) if key == "anyOf" && xa.iter().all(|x| xb.contains(x)) => {}
            _ => out.push(format!("{here}: changes alternatives")),
        },
        "minLength" | "minimum" | "exclusiveMinimum" | "minItems" | "minProperties" => {
            if b.is_none() {
                return;
            }
            match (a.and_then(Value::as_number), b.and_then(Value::as_number)) {
                (Some(x), Some(y))
                    if matches!(
                        compare_json_numbers(y, x),
                        Some(Ordering::Less | Ordering::Equal)
                    ) => {}
                _ => out.push(format!("{here}: raises a lower bound")),
            }
        }
        "maxLength" | "maximum" | "exclusiveMaximum" | "maxItems" | "maxProperties" => {
            if b.is_none() {
                return;
            }
            match (a.and_then(Value::as_number), b.and_then(Value::as_number)) {
                (Some(x), Some(y))
                    if matches!(
                        compare_json_numbers(y, x),
                        Some(Ordering::Greater | Ordering::Equal)
                    ) => {}
                _ => out.push(format!("{here}: lowers an upper bound")),
            }
        }
        _ if b.is_none() => {}
        _ => out.push(format!("{here}: changed and cannot be proven compatible")),
    }
}

/// Keywords that give a schema location its identity or dialect. A reference
/// elsewhere in the document may resolve through them, so dropping one can
/// leave an unchanged `$ref` dangling or redirect it.
const IDENTITY_KEYWORDS: &[&str] = &[
    "$id",
    "$anchor",
    "$dynamicAnchor",
    "$recursiveAnchor",
    "$schema",
    "$vocabulary",
];
/// Keywords whose value is a single subschema.
const SCHEMA_KEYWORDS: &[&str] = &[
    "additionalItems",
    "additionalProperties",
    "contains",
    "contentSchema",
    "else",
    "if",
    "items",
    "not",
    "propertyNames",
    "then",
    "unevaluatedItems",
    "unevaluatedProperties",
];
/// Keywords whose value is an array of subschemas.
const SCHEMA_ARRAY_KEYWORDS: &[&str] = &["allOf", "anyOf", "items", "oneOf", "prefixItems"];
/// Keywords whose value maps names to subschemas.
const SCHEMA_MAP_KEYWORDS: &[&str] = &[
    "$defs",
    "definitions",
    "dependencies",
    "dependentSchemas",
    "patternProperties",
    "properties",
];

/// Report every schema keyword at any schema-bearing location in `schema` that
/// is absent from `allowed`. Property names under `properties` and instance
/// data under `enum`, `const`, or `default` are never treated as keywords.
pub fn find_disallowed_keywords(
    schema: &Value,
    allowed: &BTreeSet<String>,
    at: &str,
    out: &mut Vec<String>,
) {
    let Some(o) = schema.as_object() else {
        return;
    };
    for (k, sub) in o {
        let ks = k.as_str();
        if !allowed.contains(ks) {
            out.push(format!(
                "{at}.{ks}: keyword '{ks}' is outside the applied dialect"
            ));
        }
        match sub {
            Value::Object(_) if SCHEMA_KEYWORDS.contains(&ks) => {
                find_disallowed_keywords(sub, allowed, &format!("{at}.{ks}"), out);
            }
            Value::Array(items) if SCHEMA_ARRAY_KEYWORDS.contains(&ks) => {
                for (i, s) in items.iter().enumerate() {
                    find_disallowed_keywords(s, allowed, &format!("{at}.{ks}[{i}]"), out);
                }
            }
            Value::Object(m) if SCHEMA_MAP_KEYWORDS.contains(&ks) => {
                for (name, s) in m {
                    find_disallowed_keywords(s, allowed, &format!("{at}.{ks}.{name}"), out);
                }
            }
            _ => {}
        }
    }
}

/// Report every identity keyword `old` declares at a schema location where
/// `new` (the same location, if it still exists) no longer declares it. Only
/// subschema-bearing keywords are followed, so instance data such as `enum`,
/// `const` or `default` values and property names are never read as schemas.
fn report_identity_drops(old: &Value, new: Option<&Value>, at: &str, out: &mut Vec<String>) {
    if new == Some(old) {
        return;
    }
    let Some(o) = old.as_object() else {
        return;
    };
    let n = new.and_then(Value::as_object);
    for kw in IDENTITY_KEYWORDS {
        if o.contains_key(*kw) && !n.is_some_and(|n| n.contains_key(*kw)) {
            out.push(format!(
                "{at}.{kw}: drops {kw}, which references or the dialect may depend on, and cannot be proven compatible"
            ));
        }
    }
    for (k, sub) in o {
        let theirs = n.and_then(|n| n.get(k));
        let k = k.as_str();
        match sub {
            Value::Object(_) if SCHEMA_KEYWORDS.contains(&k) => {
                report_identity_drops(sub, theirs, &format!("{at}.{k}"), out);
            }
            Value::Array(items) if SCHEMA_ARRAY_KEYWORDS.contains(&k) => {
                for (i, s) in items.iter().enumerate() {
                    let at = format!("{at}.{k}[{i}]");
                    report_identity_drops(s, theirs.and_then(|t| t.get(i)), &at, out);
                }
            }
            Value::Object(m) if SCHEMA_MAP_KEYWORDS.contains(&k) => {
                for (name, s) in m {
                    let at = format!("{at}.{k}.{name}");
                    report_identity_drops(s, theirs.and_then(|t| t.get(name)), &at, out);
                }
            }
            _ => {}
        }
    }
}

/// Reference keywords whose target can change meaning when another schema
/// location outside `$defs`/`definitions` changes.
const REF_KEYWORDS: &[&str] = &["$ref", "$dynamicRef", "$recursiveRef"];

/// True when two schemas are identical at every non-annotation schema keyword.
/// Only schema-bearing subtrees ignore `ANNOTATIONS`, so instance data (`enum`,
/// `const`, `default`) and property names are compared verbatim.
fn schema_equal_modulo_annotations(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    let (Some(oa), Some(ob)) = (a.as_object(), b.as_object()) else {
        return false;
    };
    let keys: BTreeSet<&String> = oa.keys().chain(ob.keys()).collect();
    for k in keys {
        let ks = k.as_str();
        if ANNOTATIONS.contains(&ks) {
            continue;
        }
        match (oa.get(k), ob.get(k)) {
            (Some(va), Some(vb)) => {
                if va == vb {
                    continue;
                }
                let eq = if SCHEMA_KEYWORDS.contains(&ks) {
                    schema_equal_modulo_annotations(va, vb)
                } else if SCHEMA_ARRAY_KEYWORDS.contains(&ks) {
                    match (va.as_array(), vb.as_array()) {
                        (Some(aa), Some(ab)) if aa.len() == ab.len() => aa
                            .iter()
                            .zip(ab.iter())
                            .all(|(x, y)| schema_equal_modulo_annotations(x, y)),
                        _ => false,
                    }
                } else if SCHEMA_MAP_KEYWORDS.contains(&ks) {
                    match (va.as_object(), vb.as_object()) {
                        (Some(ma), Some(mb)) if ma.len() == mb.len() => ma.iter().all(|(mk, mv)| {
                            mb.get(mk)
                                .is_some_and(|nv| schema_equal_modulo_annotations(mv, nv))
                        }),
                        _ => false,
                    }
                } else {
                    false
                };
                if !eq {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

/// Report any `$ref` pointing outside `#/$defs/` / `#/definitions/`, or any
/// `$dynamicRef`/`$recursiveRef`, anywhere in schema-bearing positions. Because
/// `$defs`/`definitions` changes are refused wholesale, a reference targeting
/// another location (such as `#/properties/...`, `#`, or an `$anchor`) could
/// see a widening change flipped to narrowing under `oneOf`, `not`, `if`,
/// `contains`+`maxContains`, or `unevaluatedProperties`.
fn report_non_defs_references(schema: &Value, at: &str, out: &mut Vec<String>) {
    let Some(o) = schema.as_object() else {
        return;
    };
    for kw in REF_KEYWORDS {
        if let Some(val) = o.get(*kw) {
            let defs_only = *kw == "$ref"
                && val
                    .as_str()
                    .is_some_and(|r| r.starts_with("#/$defs/") || r.starts_with("#/definitions/"));
            if !defs_only {
                out.push(format!(
                    "{at}.{kw}: references {val} outside $defs/definitions in a changed schema and cannot be proven compatible"
                ));
            }
        }
    }
    for (k, sub) in o {
        let k = k.as_str();
        match sub {
            Value::Object(_) if SCHEMA_KEYWORDS.contains(&k) => {
                report_non_defs_references(sub, &format!("{at}.{k}"), out);
            }
            Value::Array(items) if SCHEMA_ARRAY_KEYWORDS.contains(&k) => {
                for (i, s) in items.iter().enumerate() {
                    report_non_defs_references(s, &format!("{at}.{k}[{i}]"), out);
                }
            }
            Value::Object(m) if SCHEMA_MAP_KEYWORDS.contains(&k) => {
                for (name, s) in m {
                    report_non_defs_references(s, &format!("{at}.{k}.{name}"), out);
                }
            }
            _ => {}
        }
    }
}

/// Conservative check that every instance `old` accepts is accepted by `new`.
/// Anything this cannot prove is reported, including a dropped identity
/// keyword (`$id`, `$anchor`, `$dynamicAnchor`, `$recursiveAnchor`, `$schema`,
/// `$vocabulary`) at any schema location and any reference outside
/// `$defs`/`definitions` in a semantically changed schema.
pub fn schema_accepts_superset(old: &Value, new: &Value, at: &str, out: &mut Vec<String>) {
    let before = out.len();
    compare(old, new, at, out);
    report_identity_drops(old, Some(new), at, out);
    if out.len() == before && !schema_equal_modulo_annotations(old, new) {
        report_non_defs_references(new, at, out);
    }
}

fn compare(old: &Value, new: &Value, at: &str, out: &mut Vec<String>) {
    if schema_equal_modulo_annotations(old, new) {
        return;
    }
    let (Some(o), Some(n)) = (old.as_object(), new.as_object()) else {
        if new != &Value::Bool(true) {
            out.push(format!("{at}: schema changed and cannot be compared"));
        }
        return;
    };
    // unevaluatedProperties/unevaluatedItems depend on every sibling applicator,
    // so no other change at this level can be proven compatible under them.
    for k in ["unevaluatedProperties", "unevaluatedItems"] {
        if n.get(k).is_some_and(|s| !is_permissive_schema(s)) {
            out.push(format!(
                "{at}: changes a schema constrained by {k} and cannot be proven compatible"
            ));
        }
    }
    let keys: BTreeSet<&String> = o.keys().chain(n.keys()).collect();
    for k in keys {
        let (a, b) = (o.get(k), n.get(k));
        if a == b || ANNOTATIONS.contains(&k.as_str()) {
            continue;
        }
        let here = format!("{at}.{k}");
        check_keyword(o, n, k.as_str(), &here, out);
    }
}
