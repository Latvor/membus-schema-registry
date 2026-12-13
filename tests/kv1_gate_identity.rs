#![cfg(feature = "store")]
use membus::client::{Ack, CommittedValue, Deadline, Refusal};
use schema_registry::{registry::*, *};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const FROZEN_KV1_SHA256: &str =
    "fb0f556defbd518775ab0043ebe167a5679b5618253fd32fdd30dc617edb955f";
const COMPILED_DEP_KV1_SHA256: &str =
    "533fe80636e989c2e832058ef849505958a1b161e2629699bb7f3571a137574c";

fn deadline() -> Deadline {
    Deadline {
        unix_ms: membus::now_ms() + 2000,
        local: Instant::now() + Duration::from_secs(2),
    }
}

fn fixture_doc(bytes: &[u8]) -> Document {
    Document {
        identity: Identity {
            family: "kv1.gate.identity".into(),
            wire_id: "kv1.gate.wire/1".into(),
            version: Version { major: 1, minor: 0 },
            sha256: digest(bytes),
        },
        content_kind: "opaque".into(),
        publisher_claim: "kv1-gate-test".into(),
        source_ref: "fixture".into(),
        bytes: bytes.into(),
    }
}

#[derive(Default)]
struct CountingStore {
    values: BTreeMap<String, CommittedValue>,
    rev: u64,
    reads: usize,
    writes: usize,
}

impl Store for CountingStore {
    fn get(&mut self, k: &str, _: Deadline) -> Result<Option<CommittedValue>> {
        self.reads += 1;
        Ok(self.values.get(k).cloned())
    }

    fn cas(&mut self, k: &str, expected: u64, bytes: &[u8], _: &str, _: Deadline) -> Result<u64> {
        self.writes += 1;
        if self.values.get(k).map_or(0, |v| v.version) != expected {
            return Err(Error::Store(membus::client::Error::Refused(Refusal {
                code: 12,
                name: "conflict".into(),
                transient: false,
            })));
        }
        self.rev += 1;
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
fn publish_and_retire_refuse_compiled_dependency_and_unknown_policies_before_store_io() {
    let bundled_digest = digest(include_bytes!("../bundles/kv1.md"));
    assert_eq!(bundled_digest, FROZEN_KV1_SHA256);
    assert_ne!(bundled_digest, COMPILED_DEP_KV1_SHA256);

    let doc = fixture_doc(br#"{"type":"object"}"#);
    let refused = [
        PublicationPolicy::ReleasePinnedNonexpiring {
            kv_definition_sha256: COMPILED_DEP_KV1_SHA256.into(),
        },
        PublicationPolicy::ReleasePinnedNonexpiring {
            kv_definition_sha256: String::new(),
        },
        PublicationPolicy::LifecyclePolicyUnknown,
    ];

    for (idx, policy) in refused.iter().enumerate() {
        let mut reg = Registry { store: CountingStore::default() };
        let pub_err = reg
            .publish(&doc, 0, &format!("pub-refused-{idx}"), policy, deadline())
            .unwrap_err();
        assert!(matches!(pub_err, Error::RetentionPolicyUnknown));
        assert_eq!(reg.store.reads, 0, "publish must fail closed before any Store read");
        assert_eq!(reg.store.writes, 0, "publish must fail closed before any Store write");

        let ret_err = reg
            .retire(
                &doc.identity,
                0,
                "retired-test",
                &format!("ret-refused-{idx}"),
                policy,
                deadline(),
            )
            .unwrap_err();
        assert!(matches!(ret_err, Error::RetentionPolicyUnknown));
        assert_eq!(reg.store.reads, 0, "retire must fail closed before any Store read");
        assert_eq!(reg.store.writes, 0, "retire must fail closed before any Store write");
    }
}

#[test]
fn publish_and_retire_accept_frozen_bundled_kv1_digest_and_reach_store() {
    let doc = fixture_doc(br#"{"type":"object","title":"kv1-positive"}"#);
    let frozen_policy = PublicationPolicy::ReleasePinnedNonexpiring {
        kv_definition_sha256: FROZEN_KV1_SHA256.into(),
    };
    let mut reg = Registry { store: CountingStore::default() };

    let receipt = reg
        .publish(&doc, 0, "pub-frozen-ok", &frozen_policy, deadline())
        .expect("frozen bundled kv1.md digest must pass PublicationPolicy gate");
    assert!(reg.store.writes >= 2, "publish must write leaf and catalogue");

    let writes_after_publish = reg.store.writes;
    let cat_rev = reg
        .retire(
            &doc.identity,
            receipt.catalogue_revision,
            "superseded",
            "ret-frozen-ok",
            &frozen_policy,
            deadline(),
        )
        .expect("retire with frozen bundled kv1.md digest must pass PublicationPolicy gate");
    assert!(cat_rev.revision > receipt.catalogue_revision);
    assert!(reg.store.writes > writes_after_publish);
}
