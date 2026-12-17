use schema_registry::{digest, governance::*, Error, PROTOCOL};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

fn record(id: &str, relations: &[(&str, &str, Option<Value>)]) -> RecordRelations {
    RecordRelations {
        id: id.into(),
        relations: relations
            .iter()
            .map(|(relation, target, metadata)| Relation {
                relation: (*relation).into(),
                target: (*target).into(),
                metadata: metadata.as_ref().map(|m| m.as_object().unwrap().clone()),
            })
            .collect(),
    }
}
fn part(target: &str) -> (&str, &str, Option<Value>) {
    (HAS_PART, target, Some(json!({"inverse": PART_OF})))
}
fn codes(r: &StructureReport) -> Vec<&'static str> {
    r.violations.iter().map(|v| v.code).collect()
}

#[test]
fn single_directed_partonomy_passes() {
    let records = vec![
        record("parent", &[part("child-a"), part("child-b")]),
        record("child-a", &[part("leaf"), ("depends-on", "child-b", None)]),
        record("child-b", &[]),
        record("leaf", &[]),
    ];
    let r = verify_structure(&records, &StructurePolicy::default());
    assert!(r.ok, "{r:?}");
    assert_eq!((r.nodes, r.edges, r.structural_edges), (4, 4, 3));
    assert!(r.sccs.is_empty());
}

#[test]
fn reverse_child_to_parent_edge_is_an_scc_hazard() {
    let records = vec![
        record("parent", &[part("child")]),
        record("child", &[("belongs-to-goal", "parent", None)]),
    ];
    let r = verify_structure(&records, &StructurePolicy::default());
    assert!(!r.ok);
    assert_eq!(codes(&r), ["reverse-edge"]);
    assert_eq!(r.violations[0].subject, "child -> parent");
    assert_eq!(r.sccs, [vec!["child".to_string(), "parent".to_string()]]);
}

#[test]
fn mutual_has_part_is_reported_once() {
    let records = vec![record("a", &[part("b")]), record("b", &[part("a")])];
    let r = verify_structure(&records, &StructurePolicy::default());
    assert_eq!(codes(&r), ["reverse-edge"]);
}

#[test]
fn inverse_label_is_metadata_only() {
    let records = vec![
        record("child", &[(PART_OF, "parent", None)]),
        record("parent", &[]),
    ];
    let r = verify_structure(&records, &StructurePolicy::default());
    assert_eq!(codes(&r), ["inverse-as-predicate"]);

    let mislabeled = vec![record(
        "parent",
        &[(HAS_PART, "child", Some(json!({"inverse": "contains"})))],
    )];
    let r = verify_structure(&mislabeled, &StructurePolicy::default());
    assert_eq!(codes(&r), ["inverse-label-mismatch"]);

    // An edge with no metadata is still a valid single-directed edge.
    let bare = vec![record("parent", &[(HAS_PART, "child", None)])];
    assert!(verify_structure(&bare, &StructurePolicy::default()).ok);
}

#[test]
fn self_part_duplicates_and_long_cycles_are_refused() {
    let r = verify_structure(&[record("x", &[part("x")])], &StructurePolicy::default());
    assert_eq!(codes(&r), ["self-part"]);

    let r = verify_structure(
        &[record("p", &[part("c"), part("c")])],
        &StructurePolicy::default(),
    );
    assert_eq!(codes(&r), ["duplicate-edge"]);

    let records = vec![
        record("a", &[part("b")]),
        record("b", &[part("c")]),
        record("c", &[("refines", "a", None)]),
    ];
    let r = verify_structure(&records, &StructurePolicy::default());
    assert_eq!(codes(&r), ["structural-cycle"]);
    assert_eq!(r.violations[0].subject, "a, b, c");

    // A cycle with no structural edge is reported as a component, not refused.
    let records = vec![
        record("a", &[("refines", "b", None)]),
        record("b", &[("supports", "c", None)]),
        record("c", &[("refines", "a", None)]),
    ];
    let r = verify_structure(&records, &StructurePolicy::default());
    assert!(r.ok);
    assert_eq!(r.sccs.len(), 1);

    // A has-part self-loop on a node in a non-structural cycle reports self-part,
    // not structural-cycle, because the self-loop does not traverse distinct cycle members.
    let records = vec![
        record("a", &[part("a"), ("refines", "b", None)]),
        record("b", &[("supports", "c", None)]),
        record("c", &[("refines", "a", None)]),
    ];
    let r = verify_structure(&records, &StructurePolicy::default());
    assert_eq!(codes(&r), ["self-part"]);
    assert_eq!(r.sccs, [vec!["a", "b", "c"]]);
}

#[test]
fn vocabulary_policy_refuses_undeclared_predicates() {
    let policy = StructurePolicy {
        vocabulary: Some(["depends-on".to_string()].into()),
        ..StructurePolicy::default()
    };
    let r = verify_structure(&[record("p", &[part("c")])], &policy);
    assert_eq!(codes(&r), ["undeclared-predicate"]);
    let r = verify_structure(&[record("p", &[("depends-on", "c", None)])], &policy);
    assert!(r.ok);
}

#[test]
fn duplicate_record_ids_and_input_shapes() {
    let r = verify_structure(
        &[record("a", &[]), record("a", &[])],
        &StructurePolicy::default(),
    );
    assert_eq!(codes(&r), ["duplicate-record"]);
    let array = br#"[{"id":"p","kind":"cw-task","content":{},"relations":[{"relation":"has-part","target":"c","metadata":null}]}]"#;
    let wrapped = br#"{"records":[{"id":"p","relations":[{"relation":"has-part","target":"c"}]}]}"#;
    assert_eq!(
        parse_records(array).unwrap(),
        parse_records(wrapped).unwrap()
    );
    assert!(matches!(parse_records(b"{}"), Err(Error::Invalid(_))));
}

#[test]
fn deep_chains_do_not_recurse() {
    let n = 200_000;
    let records: Vec<_> = (0..n)
        .map(|i| {
            let target = format!("n{}", i + 1);
            RecordRelations {
                id: format!("n{i}"),
                relations: vec![Relation {
                    relation: HAS_PART.into(),
                    target,
                    metadata: None,
                }],
            }
        })
        .collect();
    let r = verify_structure(&records, &StructurePolicy::default());
    assert!(r.ok);
    assert_eq!(r.nodes, n + 1);
}

// ---------------------------------------------------------------- editions

#[test]
fn binding_digest_matches_the_wire_encoding() {
    // Reference: sha256(json.dumps(s, sort_keys=True, ensure_ascii=False, indent=2) + "\n").
    let schema = json!({"type":"object","additionalProperties":false,"required":["title","b"],
        "properties":{"title":{"type":"string","minLength":1,"description":"Ünïcode — “quoted”\n"},
        "b":{"enum":["x","y"],"type":"string"},"a":{"items":{},"type":"array"},
        "n":{"maximum":10,"type":"integer"}}});
    assert_eq!(
        schema_binding_digest(&schema).unwrap(),
        "4c08a9150ea86ccd2d2f0db2aacb6a7d5431ada765d9ef84ddfd7876c872255b"
    );

    // Small, boundary, subnormal, and large floats match Python's json.dumps wire encoding.
    for (case, expected) in [
        (
            json!({"minimum": 1e-05}),
            "c850a6befd88a3dcbc6a9e9e85e0ddbe00407c3545567102289812363a0d27ae",
        ),
        (
            json!({"multipleOf": 1.5e-05}),
            "1be0758d941128e3eb38ff91175f893fa431502c22c29e67b78b1d8e0049a40d",
        ),
        (
            json!({"minimum": 0.0001}),
            "78195168335def772e51a1c8359a17485bc819ef8d80afa897f2c2040753709d",
        ),
        (
            json!({"minimum": -1e-05}),
            "a239f1851b177a707989dcb65969531574c8932f2532d48f0191376e64bb7d93",
        ),
        (
            json!({"maximum": 1e16}),
            "2a04bc45e7347393095d76ca34d33aa5199d545a20733e3d3b286b6c68d2ef29",
        ),
        (
            json!({"maximum": 1.5e16}),
            "7989db9b75861b0a7e65c48e19700d7d8f45c7e77043c2ba4f25e3c152852734",
        ),
        (
            json!({"maximum": 1e15}),
            "4ca653083539a8a86b29e19046b4fad7613211c65250b0d2bab808004fccef43",
        ),
        (
            json!({"minimum": 0.5}),
            "56e196ce8e88144fa04a8bb3cae71a85b7a223a7d53e3c283d3f34a306009197",
        ),
        (
            json!({"minimum": 5e-324}),
            "bd60ceed4601295049846c73b88833d6d5f8a4845e765e91e9ecde4b626fd374",
        ),
    ] {
        assert_eq!(schema_binding_digest(&case).unwrap(), expected, "{case}");
    }
}

#[test]
fn edition_versions_order_numerically() {
    let v = |s: Value| EditionVersion::parse(&s).unwrap();
    assert!(v(json!("2.0.0")) > v(json!("1")));
    assert!(v(json!("1.10")) > v(json!("1.9")));
    assert_eq!(v(json!("2")), v(json!("2.0.0")));
    assert_eq!(v(json!(3)), v(json!("3.0")));
    for bad in [
        json!("1.x"),
        json!(""),
        json!("1..2"),
        json!(null),
        json!(-1),
    ] {
        assert!(EditionVersion::parse(&bad).is_none(), "{bad}");
    }
}

struct Fixture {
    files: BTreeMap<String, Vec<u8>>,
}
impl Fixture {
    fn new() -> Self {
        Self {
            files: BTreeMap::new(),
        }
    }
    fn domain(&mut self, path: &str, domain: Value) -> Value {
        let bytes = serde_json::to_vec_pretty(&domain).unwrap();
        let pin = json!({"path": path, "sha256": digest(&bytes)});
        self.files.insert(path.into(), bytes);
        pin
    }
    fn system(&self, pins: &[Value], bindings: Value, extra: Value) -> SystemEdition {
        let mut doc = json!({
            "format": "g60-agent-system/0.1",
            "instance_id": "ws",
            "backend": {"type": "membus-v2", "namespace": "ws", "mode": "primary"},
            "store_schema": "managed-ai-store/1",
            "core_version": "0.4.2",
            "domains": pins,
            "schema_bindings": bindings,
        });
        for (k, v) in extra.as_object().unwrap() {
            doc[k] = v.clone();
        }
        let doc: Map<String, Value> = doc.as_object().unwrap().clone();
        SystemEdition::resolve(PathBuf::from("system.json"), doc, |p| {
            self.files.get(p).cloned().ok_or(Error::DocumentUnavailable)
        })
    }
}
fn sample_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["title"],
        "properties":{"title":{"type":"string","minLength":1},
        "state":{"type":"string","enum":["open","done"]}}})
}
fn domain(id: &str, version: Value, predicates: &[&str], schema: Value) -> Value {
    json!({"format":"managed-ai-domain/1","id":id,"version":version,
        "relation_vocabulary":{"predicates":predicates,"provenance_self_loop_relations":[]},
        "schemas":{"cw-task": schema}})
}
fn bind(schema: &Value) -> Value {
    json!({"cw-task": schema_binding_digest(schema).unwrap()})
}
fn none() -> BTreeSet<String> {
    BTreeSet::new()
}
fn vcodes(r: &EditionReport) -> Vec<&'static str> {
    r.violations.iter().map(|v| v.code).collect()
}

#[test]
fn has_part_edition_upgrade_is_accepted() {
    let mut f = Fixture::new();
    let old = sample_schema();
    let mut new = sample_schema();
    new["properties"]["state"]["enum"] = json!(["open", "done", "blocked"]);
    new["properties"]["parts"] = json!({"type":"array","items":{"type":"string"}});
    let a = f.domain(
        "v1/domain.json",
        domain("work", json!("1"), &["depends-on"], old.clone()),
    );
    let b = f.domain(
        "v2/domain.json",
        domain(
            "work",
            json!("2.0.0"),
            &["depends-on", HAS_PART],
            new.clone(),
        ),
    );
    let current = f.system(&[a], bind(&old), json!({}));
    let proposed = f.system(&[b], bind(&new), json!({"core_version": "0.5.0"}));
    let r = check_edition_migration(&current, &proposed, &[HAS_PART.to_string()].into());
    assert!(r.ok, "{:#?}", r.violations);
    assert_eq!(r.domains[0].change, "upgraded");
    assert_eq!(r.added_predicates, [HAS_PART]);
    assert_eq!(r.rebound_kinds, ["cw-task"]);
    assert_eq!(r.structural_predicates_governed, [HAS_PART]);
}

#[test]
fn unchanged_edition_is_accepted_and_requirement_is_enforced() {
    let mut f = Fixture::new();
    let s = sample_schema();
    let a = f.domain(
        "d.json",
        domain("work", json!("1"), &["depends-on"], s.clone()),
    );
    let sys = f.system(&[a], bind(&s), json!({}));
    let r = check_edition_migration(&sys, &sys, &none());
    assert!(r.ok, "{:#?}", r.violations);
    assert_eq!(r.domains[0].change, "unchanged");
    let r = check_edition_migration(&sys, &sys, &[HAS_PART.to_string()].into());
    assert_eq!(vcodes(&r), ["required-predicate-missing"]);
}

#[test]
fn pins_must_verify() {
    let mut f = Fixture::new();
    let s = sample_schema();
    let a = f.domain("d.json", domain("work", json!("1"), &[], s.clone()));
    let current = f.system(std::slice::from_ref(&a), bind(&s), json!({}));
    let mut forged = a.clone();
    forged["sha256"] = json!("0".repeat(64));
    let missing = json!({"path": "gone.json", "sha256": "0".repeat(64)});
    let proposed = f.system(&[forged, missing], bind(&s), json!({}));
    let r = check_edition_migration(&current, &proposed, &none());
    let c = vcodes(&r);
    assert!(c.contains(&"pin-digest-mismatch"), "{c:?}");
    assert!(c.contains(&"pin-unreadable"), "{c:?}");
    assert!(c.contains(&"domain-removed"), "{c:?}");
    assert!(c.contains(&"binding-unresolved"), "{c:?}");
}

#[test]
fn dropping_or_rewinding_editions_is_refused() {
    let mut f = Fixture::new();
    let s = sample_schema();
    let v2 = f.domain(
        "v2.json",
        domain("work", json!("2"), &["depends-on", "refines"], s.clone()),
    );
    let v1 = f.domain(
        "v1.json",
        domain("work", json!("1"), &["depends-on", "refines"], s.clone()),
    );
    let v2b = f.domain(
        "v2b.json",
        domain("work", json!("2.0"), &["depends-on"], s.clone()),
    );
    let other = f.domain("o.json", domain("other", json!("1"), &[], s.clone()));
    let current = f.system(&[v2.clone(), other], bind(&s), json!({}));

    let r = check_edition_migration(&current, &f.system(&[v1], bind(&s), json!({})), &none());
    let c = vcodes(&r);
    assert!(
        c.contains(&"domain-downgraded") && c.contains(&"domain-removed"),
        "{c:?}"
    );

    let r = check_edition_migration(
        &f.system(&[v2], bind(&s), json!({})),
        &f.system(&[v2b], bind(&s), json!({})),
        &none(),
    );
    assert_eq!(vcodes(&r), ["edition-rewritten", "predicate-removed"]);
}

#[test]
fn identity_fields_are_frozen_and_versions_monotonic() {
    let mut f = Fixture::new();
    let s = sample_schema();
    let a = f.domain("d.json", domain("work", json!("1"), &[], s.clone()));
    let current = f.system(std::slice::from_ref(&a), bind(&s), json!({}));
    let proposed = f.system(
        &[a],
        bind(&s),
        json!({"backend": {"type": "membus-v2", "namespace": "elsewhere", "mode": "primary"},
               "core_version": "0.4.1", "selection_account": "free text may change"}),
    );
    let r = check_edition_migration(&current, &proposed, &none());
    assert_eq!(vcodes(&r), ["frozen-field-changed", "version-regressed"]);
    assert_eq!(r.violations[0].subject, "backend");
}

#[test]
fn inverse_label_may_not_be_declared() {
    let mut f = Fixture::new();
    let s = sample_schema();
    let a = f.domain("a.json", domain("work", json!("1"), &[], s.clone()));
    let b = f.domain(
        "b.json",
        domain("work", json!("2"), &[HAS_PART, PART_OF], s.clone()),
    );
    let r = check_edition_migration(
        &f.system(&[a], bind(&s), json!({})),
        &f.system(&[b], bind(&s), json!({})),
        &none(),
    );
    assert_eq!(vcodes(&r), ["inverse-declared-as-predicate"]);

    // Domain-declared relation_vocabulary.inverses is refused with domain-malformed
    // for parity with the domain selector; built-in has-part/part-of stays governed.
    let mut d = domain("work", json!("3"), &["contains-step"], s.clone());
    d["relation_vocabulary"]["inverses"] =
        json!({"contains-step": "step-of", "has-member": "member-of"});
    let c = f.domain("c.json", d);
    let a = f.domain("a.json", domain("work", json!("1"), &[], s.clone()));
    let proposed = f.system(&[c], bind(&s), json!({}));
    let r = check_edition_migration(&f.system(&[a], bind(&s), json!({})), &proposed, &none());
    let c_codes = vcodes(&r);
    assert!(c_codes.contains(&"domain-malformed"), "{c_codes:?}");
    assert_eq!(proposed.inverses(), default_inverses());
}

#[test]
fn bindings_must_resolve_and_stay_compatible() {
    let mut f = Fixture::new();
    let old = sample_schema();
    let a = f.domain("a.json", domain("work", json!("1"), &[], old.clone()));
    let current = f.system(&[a], bind(&old), json!({}));

    let mut stricter = sample_schema();
    stricter["required"] = json!(["title", "state"]);
    stricter["properties"]["state"]["enum"] = json!(["open"]);
    stricter["properties"]["title"]["minLength"] = json!(3);
    stricter["properties"]
        .as_object_mut()
        .unwrap()
        .remove("state");
    let b = f.domain("b.json", domain("work", json!("2"), &[], stricter.clone()));
    let r = check_edition_migration(
        &current,
        &f.system(&[b], bind(&stricter), json!({})),
        &none(),
    );
    let details: Vec<_> = r
        .violations
        .iter()
        .map(|v| (v.code, v.detail.as_str()))
        .collect();
    assert_eq!(
        details,
        [
            (
                "schema-incompatible",
                "$.properties.title.minLength: raises a lower bound"
            ),
            (
                "schema-incompatible",
                "$.properties: removes property 'state' while additionalProperties is false"
            ),
            (
                "schema-incompatible",
                "$.required: adds required field 'state'"
            ),
        ]
    );

    let c = f.domain("c.json", domain("work", json!("2"), &[], old.clone()));
    let wrong = json!({"cw-task": "0".repeat(64)});
    let r = check_edition_migration(
        &current,
        &f.system(std::slice::from_ref(&c), wrong, json!({})),
        &none(),
    );
    assert_eq!(vcodes(&r), ["binding-digest-mismatch"]);
    let r = check_edition_migration(&current, &f.system(&[c], json!({}), json!({})), &none());
    assert_eq!(vcodes(&r), ["binding-removed"]);
}

#[test]
fn malformed_bindings_are_refused_in_either_edition() {
    let mut f = Fixture::new();
    let s = sample_schema();
    let a = f.domain("a.json", domain("work", json!("1"), &[], s.clone()));
    let pins = std::slice::from_ref(&a);
    let empty = f.system(pins, json!({}), json!({}));

    for (bad, subject) in [
        (json!({"kind-a": 42}), "kind-a"),
        (json!({"kind-a": {"sha256": "x"}}), "kind-a"),
        (json!({"kind-a": null}), "kind-a"),
        (json!("not-an-object"), "schema_bindings"),
        (json!(["kind-a"]), "schema_bindings"),
        (json!(7), "schema_bindings"),
        (json!(true), "schema_bindings"),
        (json!(null), "schema_bindings"),
    ] {
        let malformed = f.system(pins, bad.clone(), json!({}));
        assert!(malformed.bindings().is_empty(), "{bad}");

        let r = check_edition_migration(&empty, &malformed, &none());
        assert!(!r.ok, "proposed {bad}");
        assert_eq!(vcodes(&r), ["binding-malformed"], "proposed {bad}");
        assert_eq!(r.violations[0].subject, subject, "proposed {bad}");
        assert!(
            !r.violations[0].detail.starts_with("current edition: "),
            "proposed {bad}: {:?}",
            r.violations
        );

        let r = check_edition_migration(&malformed, &empty, &none());
        assert!(!r.ok, "current {bad}");
        assert_eq!(vcodes(&r), ["binding-malformed"], "current {bad}");
        assert_eq!(r.violations[0].subject, subject, "current {bad}");
        assert!(
            r.violations[0].detail.starts_with("current edition: "),
            "current {bad}: {:?}",
            r.violations
        );
    }

    // A well-formed binding beside a malformed one keeps its value and checks.
    let mut mixed = bind(&s);
    mixed["kind-a"] = json!(42);
    let proposed = f.system(pins, mixed, json!({}));
    assert_eq!(
        proposed.bindings(),
        BTreeMap::from([("cw-task".to_string(), schema_binding_digest(&s).unwrap())])
    );
    let current = f.system(pins, bind(&s), json!({}));
    let r = check_edition_migration(&current, &proposed, &none());
    assert_eq!(vcodes(&r), ["binding-malformed"]);
    assert_eq!(r.violations[0].subject, "kind-a");

    // Replacing a valid digest with a non-string also loses the binding.
    let r = check_edition_migration(
        &current,
        &f.system(pins, json!({"cw-task": 42}), json!({})),
        &none(),
    );
    assert_eq!(vcodes(&r), ["binding-malformed", "binding-removed"]);

    // An absent schema_bindings stays valid in both positions.
    let mut absent = f.system(pins, json!({}), json!({}));
    absent.document.remove("schema_bindings");
    let r = check_edition_migration(&absent, &absent, &none());
    assert!(r.ok, "{:#?}", r.violations);
    let r = check_edition_migration(&absent, &empty, &none());
    assert!(r.ok, "{:#?}", r.violations);
}

#[test]
fn schema_superset_rules() {
    let check = |old: Value, new: Value| {
        let mut out = Vec::new();
        schema_accepts_superset(&old, &new, "$", &mut out);
        out
    };
    assert!(check(json!({"type":"string"}), json!({"type":["string","null"]})).is_empty());
    assert!(check(
        json!({"type":"string","pattern":"a"}),
        json!({"type":"string"})
    )
    .is_empty());
    assert!(check(
        json!({"maxLength":5}),
        json!({"maxLength":9,"description":"x"})
    )
    .is_empty());
    assert!(check(
        json!({"anyOf":[{"type":"string"}]}),
        json!({"anyOf":[{"type":"string"},{"type":"null"}]})
    )
    .is_empty());
    assert_eq!(
        check(json!({"type":"string"}), json!({"type":"integer"})).len(),
        1
    );
    assert_eq!(
        check(
            json!({"type":"object"}),
            json!({"type":"object","additionalProperties":false})
        )
        .len(),
        1
    );
    assert_eq!(
        check(
            json!({"type":"string"}),
            json!({"type":"string","pattern":"a"})
        )
        .len(),
        1
    );
    assert_eq!(
        check(
            json!({"items":{"type":"string"}}),
            json!({"items":{"type":"integer"}})
        )
        .len(),
        1
    );
    assert_eq!(check(json!({"maximum":5}), json!({"maximum":4})).len(), 1);
}

#[test]
fn schema_superset_reports_dropped_identity_keywords() {
    let check = |old: Value, new: Value| {
        let mut out = Vec::new();
        schema_accepts_superset(&old, &new, "$", &mut out);
        out
    };
    let reports = |old: Value, new: Value, at: &str| {
        let p = check(old, new);
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].starts_with(&format!("{at}:")), "{p:?}");
        let keyword = at.rsplit('.').next().unwrap();
        assert!(p[0].contains(&format!("drops {keyword}")), "{p:?}");
    };

    // A dropped $anchor leaves the unchanged reference to it dangling.
    reports(
        json!({"type":"object","properties":{"a":{"$anchor":"A","type":"string"},"b":{"$ref":"#A"}}}),
        json!({"type":"object","properties":{"a":{"type":"string"},"b":{"$ref":"#A"}}}),
        "$.properties.a.$anchor",
    );
    reports(
        json!({"$defs":{},"properties":{"a":{"$dynamicAnchor":"n","type":"string"},"b":{"$dynamicRef":"#n"}}}),
        json!({"$defs":{},"properties":{"a":{"type":"string"},"b":{"$dynamicRef":"#n"}}}),
        "$.properties.a.$dynamicAnchor",
    );
    // A dropped nested $id changes the base a relative reference resolves against.
    reports(
        json!({"properties":{"a":{"$id":"https://e.example/a/","properties":{"x":{"$ref":"item"}}}}}),
        json!({"properties":{"a":{"properties":{"x":{"$ref":"item"}}}}}),
        "$.properties.a.$id",
    );
    // A dropped draft-07 $schema changes how array-form items is read.
    reports(
        json!({"$schema":"http://json-schema.org/draft-07/schema#","type":"array","items":[{"type":"string"}]}),
        json!({"type":"array","items":[{"type":"string"}]}),
        "$.$schema",
    );
    reports(
        json!({"$recursiveAnchor":true,"type":"object"}),
        json!({"type":"object"}),
        "$.$recursiveAnchor",
    );
    reports(
        json!({"$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true}}),
        json!({}),
        "$.$vocabulary",
    );

    // Locations the superset comparison does not descend into are still read.
    let in_all_of = check(
        json!({"allOf":[{"$anchor":"A","type":"string"}]}),
        json!({"allOf":[{"type":"string"}]}),
    );
    assert!(
        in_all_of
            .iter()
            .any(|p| p.starts_with("$.allOf[0].$anchor:") && p.contains("drops $anchor")),
        "{in_all_of:?}"
    );
    let in_array_items = check(
        json!({"items":[{"$id":"https://e.example/i","type":"string"}]}),
        json!({"items":[{"type":"string"}]}),
    );
    assert!(
        in_array_items
            .iter()
            .any(|p| p.starts_with("$.items[0].$id:")),
        "{in_array_items:?}"
    );
    // Removing the whole property under open additionalProperties drops its anchor too.
    reports(
        json!({"properties":{"a":{"$anchor":"A"},"b":{"$ref":"#A"}}}),
        json!({"properties":{"b":{"$ref":"#A"}}}),
        "$.properties.a.$anchor",
    );
    // A boolean schema at the location keeps no identity either.
    reports(
        json!({"properties":{"a":{"$anchor":"A"}}}),
        json!({"properties":{"a":true}}),
        "$.properties.a.$anchor",
    );

    // Dropping a reference only loosens and stays silent.
    assert!(check(
        json!({"properties":{"a":{"$ref":"#/$defs/s"}},"$defs":{"s":{"type":"string"}}}),
        json!({"properties":{"a":{}},"$defs":{"s":{"type":"string"}}}),
    )
    .is_empty());
    assert!(check(
        json!({"properties":{"a":{"$dynamicRef":"#n"}}}),
        json!({"properties":{"a":{}}}),
    )
    .is_empty());
    // Equal schemas, a kept identity keyword, a property named like a keyword
    // and instance data that looks like a schema are not identity drops.
    let anchored = json!({"$id":"https://e.example/s","$anchor":"A","type":"string"});
    assert!(check(anchored.clone(), anchored).is_empty());
    assert!(check(
        json!({"$id":"https://e.example/s","type":"string"}),
        json!({"$id":"https://e.example/s","type":["string","null"]}),
    )
    .is_empty());
    assert!(check(
        json!({"type":"object","properties":{"$id":{"type":"string"}}}),
        json!({"type":"object"}),
    )
    .is_empty());
    assert!(check(
        json!({"type":"object","default":{"$id":"x"}}),
        json!({"type":"object"}),
    )
    .is_empty());
    // A changed (not dropped) identity keyword is reported once, as before.
    assert_eq!(
        check(json!({"$anchor":"A"}), json!({"$anchor":"B"})),
        ["$.$anchor: changed and cannot be proven compatible"]
    );
}

#[test]
fn rebinding_to_a_schema_that_drops_an_anchor_is_refused() {
    let mut f = Fixture::new();
    let mut old = sample_schema();
    old["properties"]["title"]["$anchor"] = json!("title");
    let mut new = sample_schema();
    new["properties"]["title"]["minLength"] = json!(0);
    let a = f.domain("a.json", domain("work", json!("1"), &[], old.clone()));
    let b = f.domain("b.json", domain("work", json!("2"), &[], new.clone()));
    let r = check_edition_migration(
        &f.system(&[a], bind(&old), json!({})),
        &f.system(&[b], bind(&new), json!({})),
        &none(),
    );
    assert_eq!(vcodes(&r), ["schema-incompatible"], "{:#?}", r.violations);
    assert!(
        r.violations[0]
            .detail
            .starts_with("$.properties.title.$anchor: drops $anchor"),
        "{:#?}",
        r.violations
    );
}

#[test]
fn schema_superset_enforces_open_and_schema_additional_properties() {
    let check = |old: Value, new: Value| {
        let mut out = Vec::new();
        schema_accepts_superset(&old, &new, "$", &mut out);
        out
    };

    // Open object: adding a typed property narrows previously accepted records.
    let open_narrow = check(
        json!({"type":"object","properties":{"title":{"type":"string"}}}),
        json!({"type":"object","properties":{"title":{"type":"string"},"count":{"type":"integer"}}}),
    );
    assert_eq!(open_narrow.len(), 1, "{open_narrow:?}");
    assert!(open_narrow[0].contains("$.properties.count"), "{open_narrow:?}");

    // Open object: adding an annotation-only / permissive property remains a superset.
    assert!(check(
        json!({"type":"object","properties":{"title":{"type":"string"}}}),
        json!({"type":"object","properties":{"title":{"type":"string"},"note":{"description":"any value"}}}),
    )
    .is_empty());

    // Schema-valued additionalProperties in old: adding a wider property passes, narrower fails.
    assert!(check(
        json!({"type":"object","additionalProperties":{"type":"string"}}),
        json!({"type":"object","additionalProperties":{"type":"string"},"properties":{"note":{"type":["string","null"]}}}),
    )
    .is_empty());
    assert_eq!(
        check(
            json!({"type":"object","additionalProperties":{"type":"string"}}),
            json!({"type":"object","additionalProperties":{"type":"string"},"properties":{"count":{"type":"integer"}}}),
        )
        .len(),
        1
    );

    // Schema-valued additionalProperties in new: removing an incompatible property fails.
    let removed_narrow = check(
        json!({"type":"object","properties":{"count":{"type":"integer"}},"additionalProperties":{"type":"string"}}),
        json!({"type":"object","additionalProperties":{"type":"string"}}),
    );
    assert_eq!(removed_narrow.len(), 1, "{removed_narrow:?}");
    assert!(removed_narrow[0].contains("$.properties.count"), "{removed_narrow:?}");

    // Schema-valued additionalProperties in new: removing a compatible property passes.
    assert!(check(
        json!({"type":"object","properties":{"tag":{"type":"string"}},"additionalProperties":{"type":"string"}}),
        json!({"type":"object","additionalProperties":{"type":"string"}}),
    )
    .is_empty());

    // Removing $defs or definitions is refused conservatively.
    let dropped_defs = check(
        json!({"type":"object","$defs":{"item":{"type":"string"}}}),
        json!({"type":"object"}),
    );
    assert_eq!(dropped_defs.len(), 1, "{dropped_defs:?}");
    assert!(dropped_defs[0].contains("$.$defs"), "{dropped_defs:?}");

    // Removing patternProperties under constrained additionalProperties is refused; under open it passes.
    let dropped_pattern_closed = check(
        json!({"type":"object","patternProperties":{"^x-":{"type":"integer"}},"additionalProperties":false}),
        json!({"type":"object","additionalProperties":false}),
    );
    assert_eq!(dropped_pattern_closed.len(), 1, "{dropped_pattern_closed:?}");
    assert!(
        dropped_pattern_closed[0].contains("$.patternProperties"),
        "{dropped_pattern_closed:?}"
    );
    assert!(check(
        json!({"type":"object","patternProperties":{"^x-":{"type":"integer"}}}),
        json!({"type":"object"}),
    )
    .is_empty());
}

#[test]
fn schema_superset_refuses_removing_keywords_that_shield_siblings() {
    let check = |old: Value, new: Value| {
        let mut out = Vec::new();
        schema_accepts_superset(&old, &new, "$", &mut out);
        out
    };

    // Closed tuple: without prefixItems, `items: false` rejects every element,
    // so [3, 4] is no longer accepted.
    let tuple = json!({"type":"array","prefixItems":[{"type":"integer"},{"type":"integer"}],"items":false,"minItems":2});
    let dropped_tuple = check(
        tuple.clone(),
        json!({"type":"array","items":false,"minItems":2}),
    );
    assert_eq!(dropped_tuple.len(), 1, "{dropped_tuple:?}");
    assert!(
        dropped_tuple[0].contains("$.prefixItems"),
        "{dropped_tuple:?}"
    );
    // A typed `items` would now also apply to the first element.
    assert_eq!(
        check(
            json!({"prefixItems":[{"type":"string"}],"items":{"type":"integer"}}),
            json!({"items":{"type":"integer"}}),
        )
        .len(),
        1
    );
    // Opening the tail or dropping both keywords still widens.
    assert!(check(
        tuple.clone(),
        json!({"type":"array","prefixItems":[{"type":"integer"},{"type":"integer"}],"minItems":2})
    )
    .is_empty());
    assert!(check(tuple, json!({"type":"array","minItems":2})).is_empty());
    // The same idiom in a released bundle schema.
    let bundled: Value = serde_json::from_str(include_str!(
        "../bundles/canvas-slice-contract-v1.schema.json"
    ))
    .unwrap();
    let mut rewritten = bundled.clone();
    rewritten["properties"]["maturity_legend"]
        .as_object_mut()
        .unwrap()
        .remove("prefixItems");
    let dropped_bundled = check(bundled, rewritten);
    assert_eq!(dropped_bundled.len(), 1, "{dropped_bundled:?}");
    assert!(
        dropped_bundled[0].contains("$.properties.maturity_legend.prefixItems"),
        "{dropped_bundled:?}"
    );

    // `contains` alone means at least one match; dropping minContains: 0 narrows.
    let dropped_min_contains = check(
        json!({"contains":{"type":"string"},"minContains":0}),
        json!({"contains":{"type":"string"}}),
    );
    assert_eq!(dropped_min_contains.len(), 1, "{dropped_min_contains:?}");
    assert!(check(
        json!({"contains":{"type":"string"},"minContains":2}),
        json!({"contains":{"type":"string"}}),
    )
    .is_empty());

    // unevaluatedProperties depends on every sibling applicator.
    let unevaluated = check(
        json!({"properties":{"x":{}},"unevaluatedProperties":false}),
        json!({"unevaluatedProperties":false}),
    );
    assert!(
        unevaluated.iter().any(|p| p.contains("unevaluated")),
        "{unevaluated:?}"
    );

    // A name matched by an old pattern was governed by that pattern, not by
    // additionalProperties, so a new typed property for it cannot be proven.
    let pattern_governed = check(
        json!({"patternProperties":{"^x":{}},"additionalProperties":false}),
        json!({"properties":{"xa":{"type":"string"}},"patternProperties":{"^x":{}},"additionalProperties":false}),
    );
    assert_eq!(pattern_governed.len(), 1, "{pattern_governed:?}");
    assert!(
        pattern_governed[0].contains("$.properties.xa"),
        "{pattern_governed:?}"
    );
    assert!(check(
        json!({"patternProperties":{"^x":{}},"additionalProperties":false}),
        json!({"properties":{"xa":{"description":"any"}},"patternProperties":{"^x":{}},"additionalProperties":false}),
    )
    .is_empty());
}

#[test]
fn conflicting_inverse_declarations_are_refused() {
    let mut f = Fixture::new();
    let s = sample_schema();
    let base = f.domain("base.json", domain("work", json!("1"), &[HAS_PART], s.clone()));

    // Domain-declared inverses are refused at parse time (domain-malformed),
    // retiring the unreachable domain-inverse override path while keeping
    // built-in has-part -> part-of immutable.
    let mut conflict_builtin = domain("work", json!("2"), &[HAS_PART], s.clone());
    conflict_builtin["relation_vocabulary"]["inverses"] = json!({HAS_PART: "belongs-to"});
    let b = f.domain("b.json", conflict_builtin);
    let r = check_edition_migration(
        &f.system(std::slice::from_ref(&base), bind(&s), json!({})),
        &f.system(&[b], bind(&s), json!({})),
        &none(),
    );
    let codes = vcodes(&r);
    assert!(codes.contains(&"domain-malformed"), "{codes:?}");

    let mut d1 = domain("work", json!("2"), &[HAS_PART, "contains-step"], s.clone());
    d1["relation_vocabulary"]["inverses"] = json!({"contains-step": "step-of"});
    let mut d2 = domain("extra", json!("1"), &["contains-step"], s.clone());
    d2["relation_vocabulary"]["inverses"] = json!({"contains-step": "inside-step"});
    let p1 = f.domain("d1.json", d1);
    let p2 = f.domain("d2.json", d2);
    let r = check_edition_migration(
        &f.system(&[base], bind(&s), json!({})),
        &f.system(&[p1, p2], bind(&s), json!({})),
        &none(),
    );
    let codes = vcodes(&r);
    assert!(codes.contains(&"domain-malformed"), "{codes:?}");
}

#[test]
fn requirements_and_ambiguity() {
    let mut f = Fixture::new();
    let s = sample_schema();
    let mut needs = domain("tools", json!("1"), &[], s.clone());
    needs["requires_domains"] = json!(["research"]);
    let mut other = sample_schema();
    other["required"] = json!([]);
    let a = f.domain("a.json", needs);
    let b = f.domain("b.json", domain("work", json!("1"), &[], other));
    let sys = f.system(&[a, b], json!({}), json!({}));
    let r = check_edition_migration(&sys, &sys, &none());
    let c = vcodes(&r);
    assert!(c.contains(&"requirement-unsatisfied"), "{c:?}");
    assert!(c.contains(&"schema-ambiguous"), "{c:?}");
}

#[test]
fn schema_superset_refuses_non_defs_reference_targets_in_changed_schemas() {
    let check = |old: Value, new: Value| {
        let mut out = Vec::new();
        schema_accepts_superset(&old, &new, "$", &mut out);
        out
    };

    // oneOf: widening a referenced non-$defs property causes previously valid
    // instances to match two branches and fail oneOf.
    let c1_old = json!({
        "type": "object",
        "properties": {
            "tag": {"enum": ["x"]},
            "val": {"oneOf": [{"$ref": "#/properties/tag"}, {"enum": ["y"]}]}
        }
    });
    let mut c1_new = c1_old.clone();
    c1_new["properties"]["tag"]["enum"] = json!(["x", "y"]);
    let c1 = check(c1_old.clone(), c1_new.clone());
    assert!(!c1.is_empty(), "oneOf via non-$defs $ref must be refused");
    assert!(
        c1.iter()
            .any(|p| p.contains("$.properties.val.oneOf[0].$ref")),
        "{c1:?}"
    );

    // The same case fails check_edition_migration as schema-incompatible.
    let mut f = Fixture::new();
    let a = f.domain("a.json", domain("work", json!("1"), &[], c1_old));
    let b = f.domain("b.json", domain("work", json!("2"), &[], c1_new.clone()));
    let r = check_edition_migration(
        &f.system(&[a], bind(&json!({
            "type": "object",
            "properties": {
                "tag": {"enum": ["x"]},
                "val": {"oneOf": [{"$ref": "#/properties/tag"}, {"enum": ["y"]}]}
            }
        })), json!({})),
        &f.system(&[b], bind(&c1_new), json!({})),
        &none(),
    );
    assert!(!r.ok);
    assert_eq!(vcodes(&r), ["schema-incompatible"]);

    // unevaluatedProperties via $ref: dropping a property on the target stops it
    // from being evaluated at the referring site.
    let c2_old = json!({
        "type": "object",
        "properties": {
            "base": {"properties": {"a": {"type": "string"}}},
            "item": {"$ref": "#/properties/base", "unevaluatedProperties": false}
        }
    });
    let mut c2_new = c2_old.clone();
    c2_new["properties"]["base"] = json!({});
    let c2 = check(c2_old, c2_new);
    assert!(
        c2.iter().any(|p| p.contains("$.properties.item.$ref")),
        "{c2:?}"
    );

    // not: {"$ref": "#"}: widening the root narrows the negated property.
    let c3_old = json!({
        "type": "object",
        "properties": {
            "a": {"type": "string"},
            "b": {"not": {"$ref": "#"}}
        }
    });
    let mut c3_new = c3_old.clone();
    c3_new["properties"]["a"]["type"] = json!(["string", "null"]);
    let c3 = check(c3_old.clone(), c3_new);
    assert!(
        c3.iter().any(|p| p.contains("$.properties.b.not.$ref")),
        "{c3:?}"
    );

    // $anchor / $dynamicRef / $recursiveRef targets outside $defs are refused on change.
    let anchor_old = json!({
        "properties": {
            "tag": {"$anchor": "T", "enum": ["x"]},
            "val": {"oneOf": [{"$ref": "#T"}, {"enum": ["y"]}]}
        }
    });
    let mut anchor_new = anchor_old.clone();
    anchor_new["properties"]["tag"]["enum"] = json!(["x", "y"]);
    assert!(!check(anchor_old, anchor_new).is_empty());

    let dyn_old = json!({
        "properties": {
            "tag": {"$dynamicAnchor": "T", "enum": ["x"]},
            "val": {"not": {"$dynamicRef": "#T"}}
        }
    });
    let mut dyn_new = dyn_old.clone();
    dyn_new["properties"]["tag"]["enum"] = json!(["x", "y"]);
    assert!(!check(dyn_old, dyn_new).is_empty());

    // Annotation-only changes on a schema with a non-$defs $ref remain valid.
    let mut annotated = c3_old.clone();
    annotated["description"] = json!("documentation update only");
    assert!(check(c3_old, annotated).is_empty());
}

#[test]
fn schema_superset_refuses_malformed_required_and_properties_and_allows_unevaluated_annotations() {
    let check = |old: Value, new: Value| {
        let mut out = Vec::new();
        schema_accepts_superset(&old, &new, "$", &mut out);
        out
    };

    // Malformed required (non-array or non-string entries) must be refused, not treated as empty.
    for bad in [json!("ab"), json!([1]), json!(true)] {
        let p = check(
            json!({"type": "object", "properties": {"a": {"type": "string"}}}),
            json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": bad}),
        );
        assert!(
            p.iter().any(|m| m.contains("$.required: malformed")),
            "bad={bad}: {p:?}"
        );
    }

    // Malformed properties (non-object) must also be refused.
    let p = check(
        json!({"type": "object"}),
        json!({"type": "object", "properties": "invalid"}),
    );
    assert!(
        p.iter().any(|m| m.contains("$.properties: malformed")),
        "{p:?}"
    );

    // Annotation-only edits under unevaluatedProperties/unevaluatedItems do not change
    // evaluated names or accepted instances and are accepted.
    assert!(check(
        json!({"properties": {"x": {"type": "string"}}, "unevaluatedProperties": false}),
        json!({"description": "clarified", "properties": {"x": {"type": "string", "title": "X"}}, "unevaluatedProperties": false}),
    )
    .is_empty());
    assert!(check(
        json!({"prefixItems": [{"type": "string"}], "unevaluatedItems": false}),
        json!({"title": "tuple", "prefixItems": [{"type": "string", "description": "first"}], "unevaluatedItems": false}),
    )
    .is_empty());
}

#[test]
fn cli_offline_governance_runs_without_store_feature() {
    use std::{
        fs,
        process::Command,
        time::{SystemTime, UNIX_EPOCH},
    };

    let run_schema = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_schema"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd.args(args).output().unwrap()
    };

    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/canvas-graph.json");
    let ok_out = run_schema(&["verify-structure", "--records", fixture.to_str().unwrap()]);
    assert!(
        ok_out.status.success(),
        "{}",
        String::from_utf8_lossy(&ok_out.stdout)
    );
    let report: Value = serde_json::from_slice(&ok_out.stdout).unwrap();
    assert_eq!(report["ok"], Value::Bool(true));

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("var/cli-governance")
        .join(stamp.to_string());
    fs::create_dir_all(&root).unwrap();

    let bad_records = root.join("bad-records.json");
    fs::write(
        &bad_records,
        br#"[{"id":"a","relations":[{"relation":"has-part","target":"a"}]}]"#,
    )
    .unwrap();
    let bad_out = run_schema(&[
        "verify-structure",
        "--records",
        bad_records.to_str().unwrap(),
    ]);
    assert_eq!(bad_out.status.code(), Some(2));
    let bad_report: Value = serde_json::from_slice(&bad_out.stdout).unwrap();
    assert_eq!(bad_report["ok"], Value::Bool(false));

    let domain_bytes = serde_json::to_vec_pretty(&domain(
        "work",
        json!("1"),
        &[HAS_PART],
        sample_schema(),
    ))
    .unwrap();
    fs::write(root.join("domain.json"), &domain_bytes).unwrap();
    let system_doc = json!({
        "format": "g60-agent-system/0.1",
        "instance_id": "ws",
        "backend": {"type": "membus-v2", "namespace": "ws", "mode": "primary"},
        "store_schema": "managed-ai-store/1",
        "core_version": "0.4.2",
        "domains": [{"path": "domain.json", "sha256": digest(&domain_bytes)}],
        "schema_bindings": bind(&sample_schema()),
    });
    let system_path = root.join("system.json");
    fs::write(&system_path, serde_json::to_vec_pretty(&system_doc).unwrap()).unwrap();
    let ed_out = run_schema(&[
        "check-edition",
        "--current",
        system_path.to_str().unwrap(),
        "--proposed",
        system_path.to_str().unwrap(),
    ]);
    assert!(
        ed_out.status.success(),
        "{}",
        String::from_utf8_lossy(&ed_out.stdout)
    );
    let ed_report: Value = serde_json::from_slice(&ed_out.stdout).unwrap();
    assert_eq!(ed_report["ok"], Value::Bool(true));

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn contract_pins_match_tracked_source_bytes() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let pins_bytes = std::fs::read(manifest_dir.join("docs/CONTRACT-PINS.json")).unwrap();
    let pins: Value = serde_json::from_slice(&pins_bytes).unwrap();
    assert_eq!(pins["protocol"], PROTOCOL);
    let contracts = pins["contracts"].as_array().unwrap();
    assert!(!contracts.is_empty());
    for entry in contracts {
        let rel = entry["source_ref"].as_str().unwrap();
        assert!(
            !rel.is_empty() && !rel.starts_with('/') && !rel.contains(".."),
            "invalid source_ref: {rel}"
        );
        let raw = std::fs::read(manifest_dir.join(rel)).unwrap();
        let canonical = if rel.starts_with("bundles/") {
            raw
        } else {
            // Normalize CRLF checkouts to canonical Git-blob LF bytes for text sources.
            let mut normalized = Vec::with_capacity(raw.len());
            let mut i = 0;
            while i < raw.len() {
                if raw[i] == b'\r' && raw.get(i + 1) == Some(&b'\n') {
                    i += 1;
                    continue;
                }
                normalized.push(raw[i]);
                i += 1;
            }
            normalized
        };
        assert_eq!(
            canonical.len() as u64,
            entry["bytes"].as_u64().unwrap(),
            "bytes mismatch for {rel}"
        );
        assert_eq!(
            digest(&canonical),
            entry["sha256"].as_str().unwrap(),
            "sha256 mismatch for {rel}"
        );
    }
}
