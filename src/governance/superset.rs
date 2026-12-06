//! Conservative JSON Schema superset checking for backward-compatible upgrades.
use serde_json::{Map, Value};
use std::collections::BTreeSet;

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
    let pa = old_obj
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let pb = new_obj
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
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
            let set = |v: Option<&Value>| -> BTreeSet<String> {
                v.and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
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
            let default = new_obj.contains_key("contains").then_some(1.0);
            match (a.and_then(Value::as_f64), b.map_or(default, Value::as_f64)) {
                (_, None) if b.is_none() => {}
                (Some(x), Some(y)) if y <= x => {}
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

/// Conservative check that every instance `old` accepts is accepted by `new`.
/// Anything this cannot prove is reported, including a dropped identity
/// keyword (`$id`, `$anchor`, `$dynamicAnchor`, `$recursiveAnchor`, `$schema`,
/// `$vocabulary`) at any schema location.
pub fn schema_accepts_superset(old: &Value, new: &Value, at: &str, out: &mut Vec<String>) {
    compare(old, new, at, out);
    report_identity_drops(old, Some(new), at, out);
}

fn compare(old: &Value, new: &Value, at: &str, out: &mut Vec<String>) {
    if old == new {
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
