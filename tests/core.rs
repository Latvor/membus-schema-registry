use membus::client::{Ack, CommittedValue, Deadline, Refusal};
use schema_registry::{registry::*, *};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
fn d() -> Deadline {
    Deadline {
        unix_ms: membus::now_ms() + 2000,
        local: Instant::now() + Duration::from_secs(2),
    }
}
fn doc(minor: u32, bytes: &[u8]) -> Document {
    Document {
        identity: Identity {
            family: "test.family".into(),
            wire_id: "test.wire/1".into(),
            version: Version { major: 1, minor },
            sha256: digest(bytes),
        },
        content_kind: "opaque".into(),
        publisher_claim: "test".into(),
        source_ref: "fixture".into(),
        bytes: bytes.into(),
    }
}
fn offer(doc: &Document) -> Offer {
    Offer {
        identity: doc.identity.clone(),
        capabilities: Default::default(),
        max_frame: 4096,
    }
}
fn requirement() -> Requirement {
    Requirement {
        family: "test.family".into(),
        major: 1,
        min_minor: 0,
        max_minor: 9,
        required: true,
        optional_capabilities: Default::default(),
        capabilities: Default::default(),
    }
}
fn policy() -> PublicationPolicy {
    PublicationPolicy::ReleasePinnedNonexpiring {
        kv_definition_sha256: digest(include_bytes!("../bundles/kv1.md")),
    }
}
#[derive(Default)]
struct Memory {
    values: BTreeMap<String, CommittedValue>,
    rev: u64,
    writes: usize,
    fail_catalogue: bool,
}
impl Store for Memory {
    fn get(&mut self, k: &str, _: Deadline) -> Result<Option<CommittedValue>> {
        Ok(self.values.get(k).cloned())
    }
    fn cas(&mut self, k: &str, expected: u64, bytes: &[u8], _: &str, _: Deadline) -> Result<u64> {
        if k.starts_with("catalog/") && self.fail_catalogue {
            return Err(Error::RegistryUnavailable);
        }
        if self.values.get(k).map_or(0, |v| v.version) != expected {
            return Err(Error::Store(membus::client::Error::Refused(Refusal {
                code: 12,
                name: "conflict".into(),
                transient: false,
            })));
        }
        self.rev += 1;
        self.writes += 1;
        self.values.insert(
            k.into(),
            CommittedValue {
                version: self.rev,
                ack: Ack::Flush,
                bytes: bytes.into(),
            },
        );
        Ok(self.rev)
    }
}
#[test]
fn sha256_known_answers() {
    assert_eq!(
        digest(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        digest(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn optional_capability_is_absent_and_required_capability_is_named() {
    let a = doc(0, b"a");
    let b = Bundle::from_documents([a.clone()]).unwrap();
    let mut r = requirement();
    r.optional_capabilities.insert("future".into());
    assert_eq!(
        negotiate(&b, &[offer(&a)], &[offer(&a)], &[r.clone()])
            .unwrap()
            .absent,
        [Absence {
            family: "test.family".into(),
            capability: Some("future".into())
        }]
    );
    r.capabilities.insert("deadline".into());
    assert!(
        matches!(negotiate(&b,&[offer(&a)],&[offer(&a)],&[r]),Err(Error::RequiredAbsent{family,capability}) if family=="test.family" && capability=="deadline")
    );
}

#[test]
fn bundle_verifies_once_and_tampered_release_refuses_reload() {
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };
    let scratch = std::env::var_os("EVAL_LAUNCHER_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("var"));
    let root = scratch.join("bundle-tests").join(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            .to_string(),
    );
    fs::create_dir_all(&root).unwrap();
    let a = doc(0, b"original\n");
    let manifest = Manifest {
        protocol: PROTOCOL.into(),
        entries: vec![BundleEntry {
            identity: a.identity.clone(),
            file: "document".into(),
            content_kind: a.content_kind.clone(),
            source_ref: a.source_ref.clone(),
            publisher_claim: a.publisher_claim.clone(),
        }],
    };
    fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    fs::write(root.join("document"), &a.bytes).unwrap();
    let loaded = Bundle::load(&root).unwrap();
    fs::write(root.join("document"), b"tampered").unwrap();
    assert!(matches!(Bundle::load(&root), Err(Error::DigestMismatch)));
    fs::rename(root.join("document"), root.join("removed-document")).unwrap();
    negotiate(&loaded, &[offer(&a)], &[offer(&a)], &[requirement()]).unwrap();
}
fn bundle_root(tag: &str) -> std::path::PathBuf {
    use std::{
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };
    let scratch = std::env::var_os("EVAL_LAUNCHER_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("var"));
    let root = scratch.join("bundle-tests").join(format!(
        "{tag}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}
/// Writes `n` flat assets and a pretty-printed manifest whose entries sit at the
/// per-field metadata maxima; returns the manifest length in bytes.
fn write_maximal_bundle(root: &std::path::Path, n: usize) -> usize {
    let pad = |prefix: String, len: usize| format!("{prefix:x<len$}");
    let entries = (0..n)
        .map(|i| {
            let bytes = format!("entry {i}\n").into_bytes();
            let file = pad(format!("asset-{i:03}-"), 64);
            std::fs::write(root.join(&file), &bytes).unwrap();
            BundleEntry {
                identity: Identity {
                    family: pad(format!("family.{i:03}."), 400),
                    wire_id: pad(format!("wire.{i:03}/"), 400),
                    version: Version { major: 1, minor: 0 },
                    sha256: digest(&bytes),
                },
                file,
                content_kind: pad("kind.".into(), 400),
                source_ref: pad("source.".into(), 4096),
                publisher_claim: pad("claim.".into(), 1024),
            }
        })
        .collect();
    let manifest = serde_json::to_vec_pretty(&Manifest {
        protocol: PROTOCOL.into(),
        entries,
    })
    .unwrap();
    std::fs::write(root.join("manifest.json"), &manifest).unwrap();
    manifest.len()
}
#[test]
fn bundle_manifest_bound_admits_documented_entry_count() {
    let root = bundle_root("manifest-maximal");
    let len = write_maximal_bundle(&root, MAX_VERSIONS);
    // The per-family catalogue bound would refuse this manifest before parsing it.
    assert!(len > MAX_CATALOGUE);
    assert!(len <= MAX_MANIFEST && MAX_MANIFEST <= MAX_DOCUMENT);
    let b = Bundle::load(&root).unwrap();
    assert_eq!(b.identities().count(), MAX_VERSIONS);
    for i in b.identities() {
        assert_eq!(digest(&b.resolve(i).unwrap().bytes), i.sha256);
    }
    std::fs::remove_dir_all(&root).unwrap();
}
#[test]
fn bundle_manifest_refuses_extra_entry_and_oversized_bytes() {
    let root = bundle_root("manifest-extra-entry");
    assert!(write_maximal_bundle(&root, MAX_VERSIONS + 1) <= MAX_MANIFEST);
    let refusal = Bundle::load(&root).err().map(|e| e.code());
    assert_eq!(refusal, Some("invalid"));
    std::fs::remove_dir_all(&root).unwrap();

    // A valid manifest padded to exactly the bound loads; one more byte refuses unparsed.
    let root = bundle_root("manifest-padded");
    write_maximal_bundle(&root, 1);
    let mut manifest = std::fs::read(root.join("manifest.json")).unwrap();
    manifest.resize(MAX_MANIFEST, b' ');
    std::fs::write(root.join("manifest.json"), &manifest).unwrap();
    assert_eq!(Bundle::load(&root).unwrap().identities().count(), 1);
    manifest.push(b' ');
    std::fs::write(root.join("manifest.json"), &manifest).unwrap();
    assert!(matches!(Bundle::load(&root), Err(Error::DocumentTooLarge)));
    std::fs::remove_dir_all(&root).unwrap();
}
#[test]
fn highest_exact_context_and_capability_intersection() {
    let a = doc(0, b"a");
    let b = doc(1, b"b");
    let bundle = Bundle::from_documents([a.clone(), b.clone()]).unwrap();
    let mut high = offer(&b);
    high.capabilities.insert("deadline".into());
    let mut peer = high.clone();
    peer.max_frame = 1024;
    peer.capabilities.insert("optional".into());
    let r = negotiate(
        &bundle,
        &[offer(&a), high],
        &[offer(&a), peer],
        &[requirement()],
    )
    .unwrap();
    let chosen = &r.selected[0];
    assert_eq!(chosen.identity, b.identity);
    assert_eq!(chosen.max_frame, 1024);
    assert_eq!(chosen.retirement_status, "unknown");
    chosen.validate_dispatch(&b.identity).unwrap();
    assert!(chosen.validate_dispatch(&a.identity).is_err());
    assert_eq!(
        chosen.capabilities,
        std::collections::BTreeSet::from(["deadline".into()])
    );
}
#[test]
fn digest_and_wire_conflicts_refuse_before_decode() {
    let a = doc(0, b"a");
    let b = doc(0, b"b");
    let bundle = Bundle::from_documents([a.clone()]).unwrap();
    assert!(matches!(
        negotiate(&bundle, &[offer(&a)], &[offer(&b)], &[requirement()]),
        Err(Error::DigestMismatch)
    ));
    let mut wrong = a.clone();
    wrong.identity.wire_id = "other/1".into();
    assert!(matches!(
        negotiate(&bundle, &[offer(&a)], &[offer(&wrong)], &[requirement()]),
        Err(Error::DigestMismatch)
    ));
}
#[test]
fn optional_absent_required_named_and_major_cannot_downgrade() {
    let a = doc(0, b"a");
    let bundle = Bundle::from_documents([a.clone()]).unwrap();
    let mut r = requirement();
    r.required = false;
    assert_eq!(
        negotiate(&bundle, &[], &[], &[r.clone()]).unwrap().absent,
        [Absence {
            family: "test.family".into(),
            capability: None
        }]
    );
    r.required = true;
    assert!(
        matches!(negotiate(&bundle,&[],&[],&[r.clone()]),Err(Error::UnsupportedProtocol{family,..}) if family=="test.family")
    );
    r.major = 2;
    assert!(matches!(
        negotiate(&bundle, &[offer(&a)], &[offer(&a)], &[r.clone()]),
        Err(Error::UnsupportedProtocol { .. })
    ));
    r.major = 1;
    r.capabilities.insert("deadline".into());
    assert!(matches!(
        negotiate(&bundle, &[offer(&a)], &[offer(&a)], &[r]),
        Err(Error::RequiredAbsent { .. })
    ));
}
#[test]
fn unknown_matching_definition_requires_registry() {
    let a = doc(0, b"a");
    assert!(matches!(
        negotiate(
            &Bundle::default(),
            &[offer(&a)],
            &[offer(&a)],
            &[requirement()]
        ),
        Err(Error::RegistryUnavailable)
    ));
}
#[test]
fn release_bundle_pins_exact_definitions_without_advertising() {
    let b = Bundle::load(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/bundles"
    )))
    .unwrap();
    assert_eq!(b.identities().count(), 42);
    assert!(!b.identities().any(|i| i.family == "membus.request-ack"));
    let kv: Vec<_> = b.identities().filter(|i| i.family == "membus.kv").collect();
    assert_eq!(kv.len(), 1);
    assert_eq!(kv[0].wire_id, "membus.kv/1");
    assert_eq!(kv[0].version, Version { major: 1, minor: 1 });
    assert_eq!(kv[0].sha256, digest(include_bytes!("../bundles/kv1.md")));
    assert!(negotiate(&b, &[], &[], &[]).unwrap().selected.is_empty());
    for i in b.identities() {
        assert_eq!(digest(&b.resolve(i).unwrap().bytes), i.sha256);
    }
    for (major, historical_digest, current_digest, source) in [
        (
            1,
            "a032ca6c8357717e9f494fad16ff0e8ac3dd8fd46c49040f92bde20df162b486",
            "968c0db067221dd15d69c4ce790aa0ecde62e15745f20af78490c271e318ce91",
            "296682e3305f1e2a70e4e9487984c03225b72199:schemas/configuration.schema.json",
        ),
        (
            2,
            "5906b8fa8bce4d33f07ea95db28c31c5a68a58011a5c981fade75d9cd4755a8c",
            "7b4d35de5a126e31612d232f3d100f0c06f5725ea24c3339081cc5b9961da9d2",
            "73959a6b778b80e3e4c64e6fb8fdb37d62af2a0a:schemas/configuration-v2.schema.json",
        ),
    ] {
        let historical = b
            .exact(
                "oulipoly.integration-config",
                Version { major, minor: 0 },
                Some(historical_digest),
            )
            .unwrap()
            .unwrap();
        let current = b
            .exact(
                "oulipoly.integration-config",
                Version { major, minor: 1 },
                Some(current_digest),
            )
            .unwrap()
            .unwrap();
        assert_eq!(current.source_ref, source);
        assert_eq!(current.identity.wire_id, historical.identity.wire_id);
        let mut old: serde_json::Value = serde_json::from_slice(&historical.bytes).unwrap();
        let mut new: serde_json::Value = serde_json::from_slice(&current.bytes).unwrap();
        if major == 1 {
            assert_eq!(new["deprecated"], true);
            assert_ne!(old["deprecated"], true);
            assert!(new["$comment"].as_str().unwrap().contains("Codec::request"));
        } else {
            let semantics = new["description"].as_str().unwrap();
            assert!(semantics.contains("mandatory before use"));
            assert!(semantics.contains("default_alias names a defined alias"));
            assert!(semantics.contains("wrapper chains have no cycle"));
        }
        for value in [&mut old, &mut new] {
            let object = value.as_object_mut().unwrap();
            object.remove("deprecated");
            object.remove("description");
            object.remove("$comment");
        }
        assert_eq!(old, new);
    }
}

#[test]
fn research_and_graph_health_schemas_resolve_independently() {
    let bundle = Bundle::load(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/bundles"
    )))
    .unwrap();
    for name in [
        "research-study",
        "research-assumption",
        "research-hypothesis",
        "research-argument",
        "research-evidence",
        "research-counterargument",
        "research-lemma",
        "research-theorem",
        "research-proof",
        "research-conclusion",
        "research-open-question",
        "graph-health-label",
    ] {
        let family = format!("oulipoly.{name}");
        let document = bundle
            .exact(&family, Version { major: 1, minor: 0 }, None)
            .unwrap()
            .unwrap_or_else(|| panic!("missing schema {family}"));
        assert_eq!(document.content_kind, "application/json");
        assert_eq!(document.identity.wire_id, format!("{family}/v1"));
        let schema: serde_json::Value = serde_json::from_slice(&document.bytes).unwrap();
        assert_eq!(schema["$id"], document.identity.wire_id);
    }
}
#[test]
fn utf8_name_key_and_document_limits() {
    assert!(matches!(
        document_key(&"é".repeat(201), Version { major: 1, minor: 0 }),
        Err(Error::NameTooLarge)
    ));
    assert!(
        document_key(
            &"a".repeat(400),
            Version {
                major: u32::MAX,
                minor: u32::MAX
            }
        )
        .unwrap()
        .len()
            <= 1024
    );
    assert_ne!(
        catalogue_key("a/b").unwrap(),
        catalogue_key("a%2fb").unwrap()
    );
    assert!(matches!(
        doc(0, &vec![7; MAX_DOCUMENT + 1]).validate(),
        Err(Error::DocumentTooLarge)
    ));
}
#[test]
fn leaf_before_catalogue_reconciles_without_second_leaf_write() {
    let a = doc(0, b"bytes\n");
    let mut r = Registry {
        store: Memory {
            fail_catalogue: true,
            ..Default::default()
        },
    };
    assert!(r.publish(&a, 0, "first", &policy(), d()).is_err());
    assert_eq!(r.store.writes, 1);
    let mut resolved = r
        .resolve(
            &a.identity.family,
            a.identity.version,
            Some(&a.identity.sha256),
            d(),
        )
        .unwrap();
    assert_eq!(resolved.document, a);
    assert_eq!(resolved.catalogue_revision, None);
    assert_eq!(resolved.retirement_status, "unknown");
    assert!(matches!(
        r.verify_live_catalogue(&mut resolved, d()),
        Err(Error::DocumentUnavailable)
    ));
    r.store.fail_catalogue = false;
    let p = r.publish(&a, 0, "repair", &policy(), d()).unwrap();
    r.verify_live_catalogue(&mut resolved, d()).unwrap();
    assert_eq!(resolved.catalogue_revision, Some(p.catalogue_revision));
    assert_eq!(resolved.retirement_status, "active");
    assert_eq!(r.store.writes, 2);
    r.publish(&a, p.catalogue_revision, "duplicate", &policy(), d())
        .unwrap();
    assert_eq!(r.store.writes, 2);
}
#[test]
fn changed_bytes_conflict_and_digest_mismatch_on_remote_corruption() {
    let a = doc(0, b"a");
    let mut r = Registry {
        store: Memory::default(),
    };
    let p = r.publish(&a, 0, "a", &policy(), d()).unwrap();
    assert!(matches!(
        r.publish(&doc(0, b"b"), p.catalogue_revision, "b", &policy(), d()),
        Err(Error::ImmutableConflict)
    ));
    let k = document_key(&a.identity.family, a.identity.version).unwrap();
    let mut corrupt = a.clone();
    corrupt.bytes = b"changed".to_vec();
    r.store.values.get_mut(&k).unwrap().bytes = serde_json::to_vec(&corrupt).unwrap();
    assert!(matches!(
        r.resolve(&a.identity.family, a.identity.version, None, d()),
        Err(Error::DigestMismatch)
    ));
}
#[test]
fn retirement_excludes_discovery_and_live_but_keeps_historical_bundle() {
    let a = doc(0, b"a");
    let b = Bundle::from_documents([a.clone()]).unwrap();
    let mut r = Registry {
        store: Memory::default(),
    };
    let p = r.publish(&a, 0, "a", &policy(), d()).unwrap();
    r.retire(
        &a.identity,
        p.catalogue_revision,
        "old",
        "retire",
        &policy(),
        d(),
    )
    .unwrap();
    assert!(r
        .compatible_range("test.family", 1, 0, 9, d())
        .unwrap()
        .is_empty());
    r.resolve("test.family", a.identity.version, None, d())
        .unwrap();
    assert_eq!(
        negotiate(&b, &[offer(&a)], &[offer(&a)], &[requirement()])
            .unwrap()
            .selected[0]
            .retirement_status,
        "unknown"
    );
    let err = r
        .negotiate_live(&b, &[offer(&a)], &[offer(&a)], &[requirement()], d())
        .unwrap_err();
    assert!(matches!(err, Error::Retired));
    assert_eq!(err.code(), "retired");
}
#[test]
fn catalogue_bound_policy_and_revision_refuse_before_leaf_effect() {
    let a = doc(0, b"a");
    let mut r = Registry {
        store: Memory::default(),
    };
    assert!(matches!(
        r.publish(&a, 0, "a", &PublicationPolicy::LifecyclePolicyUnknown, d()),
        Err(Error::RetentionPolicyUnknown)
    ));
    assert!(matches!(
        r.publish(&a, 42, "a", &policy(), d()),
        Err(Error::CatalogueConflict { .. })
    ));
    assert_eq!(r.store.writes, 0);
    let c = Catalogue {
        catalogue_revision: 1,
        versions: (0..128)
            .map(|i| CatalogueEntry {
                identity: doc(i, b"a").identity,
                retired: false,
                reason: None,
                compatibility_refs: vec![],
            })
            .collect(),
    };
    let k = catalogue_key("test.family").unwrap();
    r.store.values.insert(
        k,
        CommittedValue {
            version: 1,
            ack: Ack::Flush,
            bytes: serde_json::to_vec(&c).unwrap(),
        },
    );
    assert!(matches!(
        r.publish(&doc(128, b"a"), 1, "a", &policy(), d()),
        Err(Error::CatalogueFull)
    ));
    assert_eq!(r.store.writes, 0);
}
#[test]
fn catalogue_missing_and_mismatched_leaves_never_become_candidates() {
    let a = doc(0, b"a");
    let mut r = Registry {
        store: Memory::default(),
    };
    r.publish(&a, 0, "a", &policy(), d()).unwrap();
    r.store
        .values
        .remove(&document_key("test.family", a.identity.version).unwrap());
    assert!(matches!(
        r.compatible_range("test.family", 1, 0, 9, d()),
        Err(Error::DocumentUnavailable)
    ));
    let wrong = doc(0, b"a different valid definition");
    wrong.validate().unwrap();
    assert_ne!(wrong.identity, a.identity);
    r.store.values.insert(
        document_key("test.family", a.identity.version).unwrap(),
        CommittedValue {
            version: 3,
            ack: Ack::Flush,
            bytes: serde_json::to_vec(&wrong).unwrap(),
        },
    );
    assert!(matches!(
        r.compatible_range("test.family", 1, 0, 9, d()),
        Err(Error::DigestMismatch)
    ));
}

#[test]
fn escaped_maximum_metadata_roundtrips_and_corrupt_bound_refuses() {
    let mut a = doc(0, &vec![7; MAX_DOCUMENT]);
    a.identity.family = "\u{1}".repeat(400);
    a.identity.wire_id = "\u{1}".repeat(400);
    a.content_kind = "\u{1}".repeat(400);
    a.publisher_claim = "\u{1}".repeat(1024);
    a.source_ref = "\u{1}".repeat(4096);
    a.validate().unwrap();
    let encoded = serde_json::to_vec(&a).unwrap();
    assert!(encoded.len() > 2 * MAX_DOCUMENT + 16384);
    assert!(encoded.len() <= MAX_STORED_DOCUMENT);
    let mut r = Registry {
        store: Memory::default(),
    };
    let p = r.publish(&a, 0, "escaped", &policy(), d()).unwrap();
    assert_eq!(
        r.resolve(
            &a.identity.family,
            a.identity.version,
            Some(&a.identity.sha256),
            d()
        )
        .unwrap()
        .document,
        a
    );
    assert_eq!(
        r.compatible_range(&a.identity.family, 1, 0, 0, d())
            .unwrap(),
        vec![a.clone()]
    );
    let mut duplicate = a.clone();
    duplicate.publisher_claim = "other attribution".into();
    r.publish(
        &duplicate,
        p.catalogue_revision,
        "duplicate",
        &policy(),
        d(),
    )
    .unwrap();
    assert_eq!(r.store.writes, 2);
    assert_eq!(
        r.resolve(&a.identity.family, a.identity.version, None, d())
            .unwrap()
            .document
            .publisher_claim,
        a.publisher_claim
    );
    let k = document_key(&a.identity.family, a.identity.version).unwrap();
    r.store.values.get_mut(&k).unwrap().bytes = vec![0; MAX_STORED_DOCUMENT + 1];
    assert!(matches!(
        r.resolve(&a.identity.family, a.identity.version, None, d()),
        Err(Error::DocumentTooLarge)
    ));
}
#[test]
fn live_filters_retired_unloaded_winner_but_validates_original_inputs() {
    let low = doc(0, b"low");
    let high = doc(1, b"high");
    let b = Bundle::from_documents([low.clone()]).unwrap();
    let mut r = Registry {
        store: Memory::default(),
    };
    let p = r.publish(&low, 0, "low", &policy(), d()).unwrap();
    let p = r
        .publish(&high, p.catalogue_revision, "high", &policy(), d())
        .unwrap();
    let offers = vec![offer(&low), offer(&high)];
    assert!(matches!(
        r.negotiate_live(&b, &offers, &offers, &[requirement()], d()),
        Err(Error::RegistryUnavailable)
    ));
    r.retire(
        &high.identity,
        p.catalogue_revision,
        "old",
        "retire",
        &policy(),
        d(),
    )
    .unwrap();
    let n = r
        .negotiate_live(&b, &offers, &offers, &[requirement()], d())
        .unwrap();
    assert_eq!(n.selected[0].identity, low.identity);
    assert_eq!(n.selected[0].freshness, "live_catalogue");
    assert_eq!(n.selected[0].retirement_status, "active");
    let mut malformed = offers.clone();
    malformed[1].max_frame = 0;
    assert!(matches!(
        r.negotiate_live(&b, &malformed, &offers, &[requirement()], d()),
        Err(Error::Invalid(_))
    ));
    let mut mismatch = offers.clone();
    mismatch[1].identity.sha256 = digest(b"conflict");
    assert!(matches!(
        r.negotiate_live(&b, &offers, &mismatch, &[requirement()], d()),
        Err(Error::DigestMismatch)
    ));
    let mut required = requirement();
    required.capabilities.insert("deadline".into());
    let mut supported = offer(&low);
    supported.capabilities.insert("deadline".into());
    for (local, peer) in [
        (vec![supported.clone()], vec![offer(&low)]),
        (vec![offer(&low)], vec![supported]),
    ] {
        assert!(matches!(
            negotiate(&b, &local, &peer, &[required.clone()]),
            Err(Error::RequiredAbsent { .. })
        ));
    }
}
#[test]
fn live_warming_and_unavailable_catalogue_are_distinct() {
    struct Down {
        warming: bool,
        calls: usize,
    }
    impl Store for Down {
        fn get(&mut self, _: &str, _: Deadline) -> Result<Option<CommittedValue>> {
            self.calls += 1;
            if self.warming {
                Err(store_error(membus::client::Error::Refused(Refusal {
                    code: 11,
                    name: "warming".into(),
                    transient: true,
                })))
            } else {
                Err(Error::RegistryUnavailable)
            }
        }
        fn cas(&mut self, _: &str, _: u64, _: &[u8], _: &str, _: Deadline) -> Result<u64> {
            panic!("no mutation")
        }
    }
    let a = doc(0, b"a");
    let b = Bundle::from_documents([a.clone()]).unwrap();
    for warming in [true, false] {
        let mut r = Registry {
            store: Down { warming, calls: 0 },
        };
        let error = r
            .negotiate_live(&b, &[offer(&a)], &[offer(&a)], &[requirement()], d())
            .unwrap_err();
        assert_eq!(
            error.code(),
            if warming {
                "registry_warming"
            } else {
                "registry_unavailable"
            }
        );
        assert_eq!(r.store.calls, 1);
    }
}
#[test]
fn cli_absence_scope_and_required_refusal_preserve_family() {
    use std::{
        fs,
        process::Command,
        time::{SystemTime, UNIX_EPOCH},
    };
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("var/cli-scope")
        .join(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                .to_string(),
        );
    fs::create_dir_all(&root).unwrap();
    let bundles = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bundles");
    let b = Bundle::load(&bundles).unwrap();
    let identities: Vec<_> = b.identities().take(2).cloned().collect();
    let offers: Vec<_> = identities
        .iter()
        .map(|i| Offer {
            identity: i.clone(),
            capabilities: Default::default(),
            max_frame: 4096,
        })
        .collect();
    let mut requirements: Vec<_> = identities
        .iter()
        .map(|i| Requirement {
            family: i.family.clone(),
            major: i.version.major,
            min_minor: i.version.minor,
            max_minor: i.version.minor,
            required: true,
            capabilities: Default::default(),
            optional_capabilities: std::collections::BTreeSet::from(["deadline".into()]),
        })
        .collect();
    let mut optional = requirement();
    optional.family = "deadline".into();
    optional.required = false;
    requirements.push(optional);
    let local = root.join("local.json");
    let req = root.join("required.json");
    fs::write(&local, serde_json::to_vec(&offers).unwrap()).unwrap();
    let run = |requirements: &Vec<Requirement>| {
        fs::write(&req, serde_json::to_vec(requirements).unwrap()).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_schema"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x08000000);
        }
        c.arg("negotiate")
            .arg("--bundle")
            .arg(&bundles)
            .arg("--local")
            .arg(&local)
            .arg("--peer")
            .arg(&local)
            .arg("--required")
            .arg(&req)
            .output()
            .unwrap()
    };
    let out = run(&requirements);
    assert!(out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["protocol"], PROTOCOL);
    assert_eq!(value["selected"].as_array().unwrap().len(), 2);
    for i in 0..2 {
        assert_eq!(
            value["selected"][i]["identity"],
            serde_json::to_value(&identities[i]).unwrap()
        );
        assert_eq!(value["selected"][i]["capabilities"], serde_json::json!([]));
        assert_eq!(value["selected"][i]["max_frame"], 4096);
        assert_eq!(value["selected"][i]["source"], "bundle");
        assert_eq!(value["selected"][i]["freshness"], "bundle");
        assert_eq!(value["selected"][i]["retirement_status"], "unknown");
        assert_eq!(value["absent"][i]["family"], identities[i].family);
        assert_eq!(value["absent"][i]["capability"], "deadline");
    }
    assert_eq!(value["absent"][2]["family"], "deadline");
    assert!(value["absent"][2]["capability"].is_null());
    requirements[0].capabilities.insert("deadline".into());
    let out = run(&requirements);
    assert!(!out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["error"], "required_absent");
    assert_eq!(value["scope"]["family"], identities[0].family);
    assert_eq!(value["scope"]["capability"], "deadline");
}

#[test]
fn cli_missing_local_file_reports_io_error_not_registry_unavailable() {
    use std::process::Command;
    let bundles = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bundles");
    let missing = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("var/nonexistent-local-offers.json");
    let mut c = Command::new(env!("CARGO_BIN_EXE_schema"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x08000000);
    }
    let out = c
        .arg("negotiate")
        .arg("--bundle")
        .arg(&bundles)
        .arg("--local")
        .arg(&missing)
        .arg("--peer")
        .arg(&missing)
        .arg("--required")
        .arg(&missing)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["error"], "io_error");
    assert_ne!(value["error"], "registry_unavailable");
}

#[test]
fn verify_live_catalogue_reports_digest_mismatch_on_divergent_bundle() {
    let live = doc(0, b"live-canonical");
    let mut r = Registry {
        store: Memory::default(),
    };
    let absent_res = Resolution {
        protocol: PROTOCOL.into(),
        document: live.clone(),
        source: "bundle".into(),
        catalogue_revision: None,
        retirement_status: "unknown".into(),
        freshness: "bundle".into(),
    };
    assert!(matches!(
        r.verify_live_catalogue(&mut absent_res.clone_for_test(), d()),
        Err(Error::DocumentUnavailable)
    ));
    let p = r.publish(&live, 0, "live", &policy(), d()).unwrap();

    // Divergent digest for same (family, version) must return DigestMismatch, not DocumentUnavailable.
    let mut bad_sha = Resolution {
        protocol: PROTOCOL.into(),
        document: doc(0, b"tampered-bundle"),
        source: "bundle".into(),
        catalogue_revision: None,
        retirement_status: "unknown".into(),
        freshness: "bundle".into(),
    };
    let err = r.verify_live_catalogue(&mut bad_sha, d()).unwrap_err();
    assert!(matches!(err, Error::DigestMismatch));
    assert_eq!(err.code(), "digest_mismatch");

    // Divergent wire_id for same (family, version) must also return DigestMismatch.
    let mut bad_wire_doc = live.clone();
    bad_wire_doc.identity.wire_id = "other.wire/1".into();
    let mut bad_wire = Resolution {
        protocol: PROTOCOL.into(),
        document: bad_wire_doc,
        source: "bundle".into(),
        catalogue_revision: None,
        retirement_status: "unknown".into(),
        freshness: "bundle".into(),
    };
    let err = r.verify_live_catalogue(&mut bad_wire, d()).unwrap_err();
    assert!(matches!(err, Error::DigestMismatch));
    assert_eq!(err.code(), "digest_mismatch");

    // Exact match annotates active, then retired after retirement.
    let mut ok = Resolution {
        protocol: PROTOCOL.into(),
        document: live.clone(),
        source: "bundle".into(),
        catalogue_revision: None,
        retirement_status: "unknown".into(),
        freshness: "bundle".into(),
    };
    r.verify_live_catalogue(&mut ok, d()).unwrap();
    assert_eq!(ok.catalogue_revision, Some(p.catalogue_revision));
    assert_eq!(ok.freshness, "live_catalogue");
    assert_eq!(ok.retirement_status, "active");

    let retired_head = r
        .retire(
            &live.identity,
            p.catalogue_revision,
            "superseded",
            "retire-live",
            &policy(),
            d(),
        )
        .unwrap();
    r.verify_live_catalogue(&mut ok, d()).unwrap();
    assert_eq!(ok.catalogue_revision, Some(retired_head.revision));
    assert_eq!(ok.freshness, "live_catalogue");
    assert_eq!(ok.retirement_status, "retired");
}

trait ResolutionTestClone {
    fn clone_for_test(&self) -> Self;
}
impl ResolutionTestClone for Resolution {
    fn clone_for_test(&self) -> Self {
        Self {
            protocol: self.protocol.clone(),
            document: self.document.clone(),
            source: self.source.clone(),
            catalogue_revision: self.catalogue_revision,
            retirement_status: self.retirement_status.clone(),
            freshness: self.freshness.clone(),
        }
    }
}

#[test]
fn retire_rejects_empty_reason_is_idempotent_and_refuses_conflict() {
    let a = doc(0, b"a");
    let mut r = Registry {
        store: Memory::default(),
    };
    let p = r.publish(&a, 0, "pub", &policy(), d()).unwrap();
    let writes_after_publish = r.store.writes;

    // Empty reason rejected without touching store.
    assert!(matches!(
        r.retire(&a.identity, p.catalogue_revision, "", "r0", &policy(), d()),
        Err(Error::Invalid("reason"))
    ));
    assert_eq!(r.store.writes, writes_after_publish);

    // First retirement succeeds and advances revision.
    let h1 = r
        .retire(
            &a.identity,
            p.catalogue_revision,
            "deprecated-v1",
            "r1",
            &policy(),
            d(),
        )
        .unwrap();
    let writes_after_retire = r.store.writes;
    assert_eq!(writes_after_retire, writes_after_publish + 1);
    assert!(h1.catalogue.versions[0].retired);
    assert_eq!(
        h1.catalogue.versions[0].reason.as_deref(),
        Some("deprecated-v1")
    );

    // Identical repeat retirement is idempotent: no write and no revision bump.
    let h2 = r
        .retire(
            &a.identity,
            h1.revision,
            "deprecated-v1",
            "r2",
            &policy(),
            d(),
        )
        .unwrap();
    assert_eq!(r.store.writes, writes_after_retire);
    assert_eq!(h2.revision, h1.revision);
    assert_eq!(
        h2.catalogue.catalogue_revision,
        h1.catalogue.catalogue_revision
    );

    // Conflicting reason refuses with ImmutableConflict without modifying store.
    assert!(matches!(
        r.retire(
            &a.identity,
            h1.revision,
            "different-reason",
            "r3",
            &policy(),
            d(),
        ),
        Err(Error::ImmutableConflict)
    ));
    assert_eq!(r.store.writes, writes_after_retire);
    let head = r.catalogue(&a.identity.family, d()).unwrap();
    assert_eq!(
        head.catalogue.versions[0].reason.as_deref(),
        Some("deprecated-v1")
    );
}

#[test]
fn negotiate_live_distinguishes_retired_from_unpublished_and_preserves_digest_precedence() {
    let low = doc(0, b"low");
    let high = doc(1, b"high");
    let unpub = doc(2, b"unpub");
    let b = Bundle::from_documents([low.clone(), high.clone(), unpub.clone()]).unwrap();
    let mut r = Registry {
        store: Memory::default(),
    };
    let p = r.publish(&low, 0, "low", &policy(), d()).unwrap();
    let p = r
        .publish(&high, p.catalogue_revision, "high", &policy(), d())
        .unwrap();
    let _ = r
        .retire(
            &high.identity,
            p.catalogue_revision,
            "retired-high",
            "retire-high",
            &policy(),
            d(),
        )
        .unwrap();

    // Unpublished mutual offer is UnsupportedProtocol, not Retired.
    assert!(matches!(
        r.negotiate_live(&b, &[offer(&unpub)], &[offer(&unpub)], &[requirement()], d()),
        Err(Error::UnsupportedProtocol { .. })
    ));

    // Only retired mutual offer yields Error::Retired.
    let err = r
        .negotiate_live(&b, &[offer(&high)], &[offer(&high)], &[requirement()], d())
        .unwrap_err();
    assert!(matches!(err, Error::Retired));
    assert_eq!(err.code(), "retired");

    // Digest mismatch on retired version still takes precedence over Retired.
    let mut bad_high = offer(&high);
    bad_high.identity.sha256 = digest(b"tampered-high");
    assert!(matches!(
        r.negotiate_live(&b, &[offer(&high)], &[bad_high], &[requirement()], d()),
        Err(Error::DigestMismatch)
    ));

    // Active low lacking required cap + retired high having required cap -> Retired.
    let mut cap_req = requirement();
    cap_req.capabilities.insert("deadline".into());
    let mut high_with_cap = offer(&high);
    high_with_cap.capabilities.insert("deadline".into());
    let offers = vec![offer(&low), high_with_cap];
    let err = r
        .negotiate_live(&b, &offers, &offers, &[cap_req], d())
        .unwrap_err();
    assert!(matches!(err, Error::Retired));
    assert_eq!(err.code(), "retired");
}

#[test]
fn retire_checks_deadline_before_cas() {
    struct SlowReadStore {
        inner: Memory,
        delay: Duration,
    }
    impl Store for SlowReadStore {
        fn get(&mut self, key: &str, d: Deadline) -> Result<Option<CommittedValue>> {
            let res = self.inner.get(key, d);
            std::thread::sleep(self.delay);
            res
        }
        fn cas(
            &mut self,
            key: &str,
            expected: u64,
            bytes: &[u8],
            op: &str,
            d: Deadline,
        ) -> Result<u64> {
            self.inner.cas(key, expected, bytes, op, d)
        }
    }

    let a = doc(0, b"active");
    let mut seed = Registry {
        store: Memory::default(),
    };
    let pub_res = seed.publish(&a, 0, "p1", &policy(), d()).unwrap();
    let writes_before = seed.store.writes;

    let mut slow = Registry {
        store: SlowReadStore {
            inner: seed.store,
            delay: Duration::from_millis(30),
        },
    };
    let tight = Deadline {
        unix_ms: membus::now_ms() + 10,
        local: Instant::now() + Duration::from_millis(10),
    };
    let err = slow
        .retire(
            &a.identity,
            pub_res.catalogue_revision,
            "expired-before-cas",
            "r-timeout",
            &policy(),
            tight,
        )
        .unwrap_err();
    assert!(matches!(err, Error::Deadline));
    assert_eq!(slow.store.inner.writes, writes_before);
}
#[test]
fn publish_and_retire_are_idempotent_across_committed_catalogue_cas_with_stale_expected() {
    let a = doc(0, b"a");
    let other = doc(1, b"other");
    let mut r = Registry {
        store: Memory::default(),
    };
    let p = r.publish(&a, 0, "pub-1", &policy(), d()).unwrap();
    let writes_after_pub = r.store.writes;

    // Lost-reply retry with pre-commit expected_catalogue_revision=0 returns identical Publication without extra writes.
    let retry_pub = r.publish(&a, 0, "pub-1", &policy(), d()).unwrap();
    assert_eq!(retry_pub.protocol, p.protocol);
    assert_eq!(retry_pub.identity, p.identity);
    assert_eq!(retry_pub.catalogue_revision, p.catalogue_revision);
    assert_eq!(retry_pub.generation, p.generation);
    assert_eq!(retry_pub.retired, p.retired);
    assert_eq!(r.store.writes, writes_after_pub);

    // Different document with stale expected revision still fails closed with CatalogueConflict.
    assert!(matches!(
        r.publish(&other, 0, "pub-other", &policy(), d()),
        Err(Error::CatalogueConflict { expected: 0, actual }) if actual == p.catalogue_revision
    ));
    // Conflicting bytes for the same version with stale expected revision fails closed with ImmutableConflict.
    assert!(matches!(
        r.publish(&doc(0, b"mutated"), 0, "pub-conflict", &policy(), d()),
        Err(Error::ImmutableConflict)
    ));

    // Retire once, then replay with pre-commit expected revision -> idempotent Ok(head) without extra writes.
    let retired = r
        .retire(
            &a.identity,
            p.catalogue_revision,
            "superseded",
            "retire-1",
            &policy(),
            d(),
        )
        .unwrap();
    let writes_after_retire = r.store.writes;
    let retry_retire = r
        .retire(
            &a.identity,
            p.catalogue_revision,
            "superseded",
            "retire-1",
            &policy(),
            d(),
        )
        .unwrap();
    assert_eq!(retry_retire.revision, retired.revision);
    assert_eq!(
        retry_retire.catalogue.catalogue_revision,
        retired.catalogue.catalogue_revision
    );
    assert_eq!(
        retry_retire.catalogue.versions.len(),
        retired.catalogue.versions.len()
    );
    assert!(retry_retire.catalogue.versions[0].retired);
    assert_eq!(
        retry_retire.catalogue.versions[0].reason.as_deref(),
        Some("superseded")
    );
    assert_eq!(r.store.writes, writes_after_retire);

    // Retrying with a different reason at stale revision still fails closed.
    assert!(matches!(
        r.retire(
            &a.identity,
            p.catalogue_revision,
            "different-reason",
            "retire-2",
            &policy(),
            d(),
        ),
        Err(Error::CatalogueConflict { .. })
    ));
}

#[test]
fn negotiate_live_reports_catalogue_digest_divergence_and_preserves_original_scope() {
    let live = doc(1, b"live-canonical");
    let divergent = doc(1, b"peer-divergent");
    let unpub = doc(2, b"unpublished");
    let bundle = Bundle::from_documents([divergent.clone(), unpub.clone()]).unwrap();
    let mut r = Registry {
        store: Memory::default(),
    };
    let p = r.publish(&live, 0, "pub-live", &policy(), d()).unwrap();

    // Both peers offer v1.1 with digest X while the live catalogue holds v1.1 with digest Y.
    let err = r
        .negotiate_live(
            &bundle,
            &[offer(&divergent)],
            &[offer(&divergent)],
            &[requirement()],
            d(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::DigestMismatch));
    assert_eq!(err.code(), "digest_mismatch");

    // Divergent wire_id against the live catalogue also reports DigestMismatch.
    let mut bad_wire = live.clone();
    bad_wire.identity.wire_id = "other.wire/1".into();
    let wire_bundle = Bundle::from_documents([bad_wire.clone()]).unwrap();
    let err = r
        .negotiate_live(
            &wire_bundle,
            &[offer(&bad_wire)],
            &[offer(&bad_wire)],
            &[requirement()],
            d(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::DigestMismatch));

    // Catalogue digest divergence stays DigestMismatch even after the live version is retired.
    r.retire(
        &live.identity,
        p.catalogue_revision,
        "superseded",
        "retire-live",
        &policy(),
        d(),
    )
    .unwrap();
    let err = r
        .negotiate_live(
            &bundle,
            &[offer(&divergent)],
            &[offer(&divergent)],
            &[requirement()],
            d(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::DigestMismatch));

    // Unpublished mutual offer reports UnsupportedProtocol naming the original offers, not empty slices.
    let err = r
        .negotiate_live(
            &bundle,
            &[offer(&unpub)],
            &[offer(&unpub)],
            &[requirement()],
            d(),
        )
        .unwrap_err();
    match err {
        Error::UnsupportedProtocol {
            family,
            offered,
            peer,
        } => {
            assert_eq!(family, unpub.identity.family);
            assert_eq!(offered, vec![unpub.identity.clone()]);
            assert_eq!(peer, vec![unpub.identity.clone()]);
        }
        other => panic!("expected UnsupportedProtocol with original offers, got {other:?}"),
    }
}

#[test]
fn publish_returns_stored_first_writer_provenance_metadata_on_current_and_stale_retries() {
    let mut alice = doc(0, b"shared-bytes");
    alice.content_kind = "application/schema+json".into();
    alice.publisher_claim = "alice".into();
    alice.source_ref = "alice-ref".into();

    let mut mallory = alice.clone();
    mallory.content_kind = "text/plain".into();
    mallory.publisher_claim = "mallory".into();
    mallory.source_ref = "mallory-ref".into();

    // Offline bundle construction still refuses differing metadata for the same version.
    assert!(matches!(
        Bundle::from_documents([alice.clone(), mallory.clone()]),
        Err(Error::ImmutableConflict)
    ));

    let mut r = Registry {
        store: Memory::default(),
    };
    let p1 = r.publish(&alice, 0, "pub-alice", &policy(), d()).unwrap();
    assert_eq!(p1.content_kind, alice.content_kind);
    assert_eq!(p1.publisher_claim, alice.publisher_claim);
    assert_eq!(p1.source_ref, alice.source_ref);
    let writes = r.store.writes;

    // Republishing at current revision preserves first-writer metadata and reports it in Publication.
    let p2 = r
        .publish(&mallory, p1.catalogue_revision, "pub-mallory-cur", &policy(), d())
        .unwrap();
    assert_eq!(r.store.writes, writes);
    assert_eq!(p2.content_kind, alice.content_kind);
    assert_eq!(p2.publisher_claim, alice.publisher_claim);
    assert_eq!(p2.source_ref, alice.source_ref);

    // Republishing at stale revision 0 also reports the stored first-writer metadata.
    let p3 = r.publish(&mallory, 0, "pub-mallory-stale", &policy(), d()).unwrap();
    assert_eq!(r.store.writes, writes);
    assert_eq!(p3.content_kind, alice.content_kind);
    assert_eq!(p3.publisher_claim, alice.publisher_claim);
    assert_eq!(p3.source_ref, alice.source_ref);

    let resolved = r
        .resolve(&alice.identity.family, alice.identity.version, None, d())
        .unwrap();
    assert_eq!(resolved.document, alice);
}

#[test]
fn retire_maps_catalogue_cas_conflict_and_retries_transient_pending_conflict() {
    struct FaultyRetireStore {
        inner: Memory,
        inject_race_doc: Option<Document>,
        pending_conflicts_left: usize,
        cas_attempts: usize,
    }
    impl Store for FaultyRetireStore {
        fn get(&mut self, key: &str, d: Deadline) -> Result<Option<CommittedValue>> {
            self.inner.get(key, d)
        }
        fn cas(
            &mut self,
            key: &str,
            expected: u64,
            bytes: &[u8],
            op: &str,
            d: Deadline,
        ) -> Result<u64> {
            self.cas_attempts += 1;
            if self.pending_conflicts_left > 0 {
                self.pending_conflicts_left -= 1;
                return Err(Error::Store(membus::client::Error::Refused(Refusal {
                    code: 19,
                    name: "pending_conflict".into(),
                    transient: true,
                })));
            }
            if let Some(race_doc) = self.inject_race_doc.take() {
                // Simulate a concurrent writer committing a new version before our retire CAS lands.
                let mut raced: Catalogue =
                    serde_json::from_slice(&self.inner.values[key].bytes)?;
                raced.catalogue_revision += 1;
                raced.versions.push(CatalogueEntry {
                    identity: race_doc.identity,
                    retired: false,
                    reason: None,
                    compatibility_refs: vec![],
                });
                let raced_bytes = serde_json::to_vec(&raced)?;
                self.inner.cas(key, expected, &raced_bytes, "concurrent-pub", d)?;
            }
            self.inner.cas(key, expected, bytes, op, d)
        }
    }

    let a = doc(0, b"a");
    let b = doc(1, b"b");
    let mut seed = Registry {
        store: Memory::default(),
    };
    let p = seed.publish(&a, 0, "pub-a", &policy(), d()).unwrap();

    // Concurrent catalogue commit between read and CAS -> CatalogueConflict, not store_refusal.
    let mut raced = Registry {
        store: FaultyRetireStore {
            inner: seed.store,
            inject_race_doc: Some(b),
            pending_conflicts_left: 0,
            cas_attempts: 0,
        },
    };
    let err = raced
        .retire(
            &a.identity,
            p.catalogue_revision,
            "superseded",
            "retire-race",
            &policy(),
            d(),
        )
        .unwrap_err();
    assert_eq!(err.code(), "catalogue_conflict");
    assert!(matches!(
        err,
        Error::CatalogueConflict { expected, actual }
            if expected == p.catalogue_revision && actual == p.catalogue_revision + 1
    ));

    // One-shot transient pending_conflict (code 19) is retried within the deadline and succeeds.
    let current_head = raced.catalogue(&a.identity.family, d()).unwrap();
    raced.store.pending_conflicts_left = 1;
    raced.store.cas_attempts = 0;
    let retired = raced
        .retire(
            &a.identity,
            current_head.revision,
            "superseded",
            "retire-transient",
            &policy(),
            d(),
        )
        .unwrap();
    assert_eq!(raced.store.cas_attempts, 2);
    assert!(retired
        .catalogue
        .versions
        .iter()
        .any(|e| e.identity == a.identity && e.retired));

    // Persistent pending_conflict past the deadline returns Error::Deadline.
    let c = doc(2, b"c");
    let mut tight_seed = Registry {
        store: Memory::default(),
    };
    let pc = tight_seed.publish(&c, 0, "pub-c", &policy(), d()).unwrap();
    let mut stuck = Registry {
        store: FaultyRetireStore {
            inner: tight_seed.store,
            inject_race_doc: None,
            pending_conflicts_left: usize::MAX,
            cas_attempts: 0,
        },
    };
    let tight = Deadline {
        unix_ms: membus::now_ms() + 30,
        local: Instant::now() + Duration::from_millis(30),
    };
    let err = stuck
        .retire(
            &c.identity,
            pc.catalogue_revision,
            "timeout",
            "retire-timeout",
            &policy(),
            tight,
        )
        .unwrap_err();
    assert!(matches!(err, Error::Deadline));
}
