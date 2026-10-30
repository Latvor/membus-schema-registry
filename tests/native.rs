//! Owned Windows pipe fixture; no installed resident or other owner's state is used.
#![cfg(windows)]
use membus::{client::*, pipe_io::Pipe};
use schema_registry::{registry::*, sdk::SdkStore, *};
use std::{
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Barrier},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
type R = Registry<SdkStore<Pipe>>;
// Inject one lost reply at the transport boundary after a real mutation frame.
// The server and its commit outcome remain real, not a mocked success.
struct LostReply {
    pipe: Pipe,
    armed: bool,
    lose_read: bool,
    delay_mutation_ms: u64,
}
impl std::io::Read for LostReply {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        if self.lose_read {
            self.lose_read = false;
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "injected lost mutation reply",
            ));
        }
        std::io::Read::read(&mut self.pipe, b)
    }
}
impl std::io::Write for LostReply {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if b.get(8) == Some(&membus::CONDITIONAL_PUT) && self.delay_mutation_ms > 0 {
            let delay = std::mem::take(&mut self.delay_mutation_ms);
            thread::sleep(Duration::from_millis(delay));
        }
        let n = std::io::Write::write(&mut self.pipe, b)?;
        if self.armed && b.get(8) == Some(&membus::CONDITIONAL_PUT) && n > 8 {
            self.armed = false;
            self.lose_read = true;
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.pipe)
    }
}
impl Transport for LostReply {
    fn deadline(&mut self, until: Instant) -> std::io::Result<()> {
        Transport::deadline(&mut self.pipe, until)
    }
}
fn fault_client(pipe: &str, armed: bool) -> Client<LostReply> {
    fault_client_delayed(pipe, armed, 0)
}
fn fault_client_delayed(pipe: &str, armed: bool, delay_mutation_ms: u64) -> Client<LostReply> {
    use std::os::windows::fs::OpenOptionsExt;
    // Use the SDK's overlapped pipe transport; HELLO still goes through Client.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .custom_flags(0x40000000)
        .open(pipe)
        .unwrap();
    Client::handshake(
        LostReply {
            pipe: Pipe::new(file, 5000),
            armed,
            lose_read: false,
            delay_mutation_ms,
        },
        Options::new("lost-reply-fixture", membus::MAX_FRAME),
        d().local,
    )
    .unwrap()
}
fn d() -> Deadline {
    Deadline {
        unix_ms: membus::now_ms() + 5000,
        local: Instant::now() + Duration::from_secs(5),
    }
}
fn doc(family: &str, minor: u32, bytes: &[u8]) -> Document {
    Document {
        identity: Identity {
            family: family.into(),
            wire_id: "fixture/1".into(),
            version: Version { major: 1, minor },
            sha256: digest(bytes),
        },
        content_kind: "opaque".into(),
        source_ref: "fixture".into(),
        publisher_claim: "fixture".into(),
        bytes: bytes.into(),
    }
}
fn policy() -> PublicationPolicy {
    PublicationPolicy::ReleasePinnedNonexpiring {
        kv_definition_sha256: digest(include_bytes!("../bundles/kv1.md")),
    }
}
fn connect(pipe: &str) -> R {
    Registry {
        store: SdkStore::new(
            Client::connect_pipe(
                Path::new(pipe),
                Options::new("schema-owned-fixture", membus::MAX_FRAME),
                d().local,
            )
            .unwrap(),
            "schema-fixture".into(),
        )
        .unwrap(),
    }
}
struct Server {
    child: Child,
}
impl Server {
    fn start(root: &Path, pipe: &str, generation: u32) -> Self {
        Self::start_with_retry(root, pipe, generation, None)
    }
    fn start_with_retry(root: &Path, pipe: &str, generation: u32, retry_ms: Option<u64>) -> Self {
        let image = std::env::var_os("SCHEMA_TEST_MEMBUS")
            .expect("SCHEMA_TEST_MEMBUS must name frozen SDK resident executable");
        let mut command = Command::new(image);
        command.arg(root.join("state")).args([
            "pipe",
            pipe,
            "--heartbeat-ms",
            "0",
            "--flush-ms",
            "0",
            "--idle-ms",
            "5000",
        ]);
        if let Some(ms) = retry_ms {
            command.args(["--retry-ms", &ms.to_string()]);
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(fs::File::create(root.join(format!("server-{generation}.stdout"))).unwrap())
            .stderr(fs::File::create(root.join(format!("server-{generation}.stderr"))).unwrap())
            .creation_flags(0x08000000)
            .spawn()
            .unwrap();
        let s = Self { child };
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if Client::connect_pipe(
                Path::new(pipe),
                Options::new("schema-fixture-ready", 65536),
                d().local,
            )
            .is_ok()
            {
                break;
            }
            assert!(Instant::now() < until, "owned server did not start");
            thread::sleep(Duration::from_millis(20));
        }
        s
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            self.child.kill().unwrap()
        }
        let status = self.child.wait().unwrap();
        println!(
            "owned server pid={} stopped/waited/reaped {status}",
            self.child.id()
        );
    }
}
struct Interrupt {
    inner: SdkStore<Pipe>,
}
impl Store for Interrupt {
    fn get(&mut self, k: &str, d: Deadline) -> schema_registry::Result<Option<CommittedValue>> {
        self.inner.get(k, d)
    }
    fn cas(
        &mut self,
        k: &str,
        r: u64,
        b: &[u8],
        id: &str,
        d: Deadline,
    ) -> schema_registry::Result<u64> {
        if k.starts_with("catalog/") {
            Err(schema_registry::Error::RegistryUnavailable)
        } else {
            self.inner.cas(k, r, b, id, d)
        }
    }
}
struct Synchronized {
    inner: SdkStore<Pipe>,
    barrier: Arc<Barrier>,
    first: bool,
}
impl Store for Synchronized {
    fn get(&mut self, k: &str, d: Deadline) -> schema_registry::Result<Option<CommittedValue>> {
        let r = self.inner.get(k, d);
        if self.first && k.starts_with("catalog/") {
            self.first = false;
            self.barrier.wait();
        }
        r
    }
    fn cas(
        &mut self,
        k: &str,
        r: u64,
        b: &[u8],
        id: &str,
        d: Deadline,
    ) -> schema_registry::Result<u64> {
        self.inner.cas(k, r, b, id, d)
    }
}
#[test]
#[ignore = "explicit owned resident qualification; see README"]
fn concurrent_publication_restart_repair_retirement_and_outage() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = PathBuf::from(std::env::var_os("SCHEMA_TEST_ROOT").expect("owned scratch root"))
        .join(stamp.to_string());
    fs::create_dir_all(&root).unwrap();
    let pipe = format!(r"\\.\pipe\schema-fixture-{}-{stamp}", std::process::id());
    let mut server = Some(Server::start(&root, &pipe, 1));
    let mut small = SdkStore::new(
        Client::connect_pipe(
            Path::new(&pipe),
            Options::new("small-frame", 1024),
            d().local,
        )
        .unwrap(),
        "small".into(),
    )
    .unwrap();
    assert!(matches!(
        small.cas("unsent", 0, &vec![0; 1500], "unsent", d()),
        Err(schema_registry::Error::Store(
            membus::client::Error::Invalid("frame limit")
        ))
    ));
    assert!(small.pending().is_none());
    assert!(small.get("unsent", d()).unwrap().is_none());
    small.cas("fitting", 0, b"fits", "fitting", d()).unwrap();
    assert_eq!(small.get("fitting", d()).unwrap().unwrap().bytes, b"fits");
    assert!(
        matches!(small.cas("fitting", 0, b"conflict", "fresh-refused", d()),
        Err(schema_registry::Error::Store(membus::client::Error::Refused(r))) if r.code == 12)
    );
    assert!(small.pending().is_none());
    small
        .cas(
            "after-fresh-refusal",
            0,
            b"fits",
            "after-fresh-refusal",
            d(),
        )
        .unwrap();
    drop(small);
    let cli_document = root.join("cli-document");
    fs::write(&cli_document, include_bytes!("../bundles/kv1.md")).unwrap();
    let cli = Command::new(env!("CARGO_BIN_EXE_schema"))
        .args([
            "publish",
            "--id",
            "membus.kv",
            "--wire-id",
            "membus.kv/1",
            "--version",
            "1.1",
            "--document",
        ])
        .arg(&cli_document)
        .args([
            "--content-kind",
            "opaque",
            "--publisher-claim",
            "fixture",
            "--source-ref",
            "owned-fixture",
            "--expected-catalog",
            "0",
            "--operation-id",
            "cli-owned-publication",
            "--kv-nonexpiring-definition",
            &digest(include_bytes!("../bundles/kv1.md")),
            "--pipe",
            &pipe,
        ])
        .creation_flags(0x08000000)
        .output()
        .unwrap();
    fs::write(root.join("cli-publish.json"), &cli.stdout).unwrap();
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stdout)
    );
    let cli = Command::new(env!("CARGO_BIN_EXE_schema"))
        .args([
            "resolve",
            "--id",
            "membus.kv",
            "--version",
            "1.1",
            "--pipe",
            &pipe,
        ])
        .creation_flags(0x08000000)
        .output()
        .unwrap();
    fs::write(root.join("cli-resolve.json"), &cli.stdout).unwrap();
    assert!(cli.status.success());
    let value: serde_json::Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(
        value["document"]["identity"]["sha256"],
        digest(include_bytes!("../bundles/kv1.md"))
    );
    assert_eq!(value["protocol"], PROTOCOL);
    let returned: Document = serde_json::from_value(value["document"].clone()).unwrap();
    returned.validate().unwrap();
    assert_eq!(returned.identity.family, "membus.kv");
    assert_eq!(returned.identity.wire_id, "membus.kv/1");
    assert_eq!(returned.identity.version, Version { major: 1, minor: 1 });
    assert_eq!(returned.bytes, include_bytes!("../bundles/kv1.md"));
    println!("actual schema CLI publishes/resolves one owned schema through shared SDK");
    let uncertain = doc("uncertain", 0, b"one immutable effect");
    let mut uncertain_registry = Registry {
        store: SdkStore::new(fault_client(&pipe, true), "uncertainty".into()).unwrap(),
    };
    assert!(matches!(
        uncertain_registry.publish(&uncertain, 0, "same-operation", &policy(), d()),
        Err(schema_registry::Error::Store(
            membus::client::Error::Uncertain { .. }
        ))
    ));
    let held_id = uncertain_registry
        .store
        .pending()
        .unwrap()
        .request()
        .operation_id
        .clone();
    assert_eq!(held_id, "same-operation:leaf");
    uncertain_registry
        .store
        .replace_client(fault_client(&pipe, false));
    let held = uncertain_registry
        .store
        .pending()
        .unwrap()
        .request()
        .clone();
    let expired = Deadline {
        unix_ms: 0,
        local: Instant::now() - Duration::from_millis(1),
    };
    assert!(uncertain_registry.store.retry_pending(expired).is_err());
    assert_eq!(uncertain_registry.store.pending().unwrap().request(), &held);
    assert!(uncertain_registry
        .store
        .cas("replacement", 0, b"other", "replacement", d())
        .is_err());
    assert_eq!(uncertain_registry.store.pending().unwrap().request(), &held);
    uncertain_registry.store.retry_pending(d()).unwrap();
    uncertain_registry
        .publish(&uncertain, 0, "reconcile-catalogue", &policy(), d())
        .unwrap();
    drop(uncertain_registry);
    println!("injected lost reply after real leaf send: retained exact Attempt, reconnected, same-ID retry and catalogue reconciliation");
    // Both writers observe absent catalogue before either may publish.
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = vec![];
    for i in 0..2 {
        let p = pipe.clone();
        let b = barrier.clone();
        handles.push(thread::spawn(move || {
            let a = doc("race", 0, if i == 0 { b"A" } else { b"B" });
            let mut r = Registry {
                store: Synchronized {
                    inner: connect(&p).store,
                    barrier: b,
                    first: true,
                },
            };
            r.publish(&a, 0, &format!("conflicting-{i}"), &policy(), d())
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(results
        .iter()
        .any(|r| matches!(r, Err(schema_registry::Error::ImmutableConflict))));
    // A refusal alone does not establish that the losing writer preserved the leaf.
    // Join the successful writer to its input, then inspect committed state after both end.
    let winner_index = results.iter().position(|r| r.is_ok()).unwrap();
    let expected = doc("race", 0, if winner_index == 0 { b"A" } else { b"B" });
    let winner = results[winner_index].as_ref().unwrap();
    assert_eq!(winner.identity, expected.identity);
    let mut reader = connect(&pipe);
    let resolved = reader
        .resolve(
            "race",
            expected.identity.version,
            Some(&expected.identity.sha256),
            d(),
        )
        .unwrap();
    assert_eq!(resolved.document, expected);
    let catalogue = reader.catalogue("race", d()).unwrap();
    assert_eq!(catalogue.catalogue.versions.len(), 1);
    assert_eq!(catalogue.catalogue.versions[0].identity, expected.identity);
    drop(reader);
    println!("concurrent conflicting leaves: one winner, one immutable_conflict, winning document and catalogue preserved");
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = vec![];
    for i in 0..2 {
        let p = pipe.clone();
        let b = barrier.clone();
        handles.push(thread::spawn(move || {
            let a = doc("union", i, b"version");
            let mut r = Registry {
                store: Synchronized {
                    inner: connect(&p).store,
                    barrier: b,
                    first: true,
                },
            };
            r.publish(&a, 0, &format!("union-{i}"), &policy(), d())
                .unwrap()
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let mut r = connect(&pipe);
    assert_eq!(
        r.catalogue("union", d()).unwrap().catalogue.versions.len(),
        2
    );
    let eligible = r.compatible_range("union", 1, 0, 1, d()).unwrap();
    assert_eq!(eligible.len(), 2);
    assert_eq!(eligible[0].identity.version.minor, 0);
    assert_eq!(eligible[1].identity.version.minor, 1);
    println!("concurrent catalogue CAS preserves both distinct versions");
    let mut escaped = doc("escaped-physical", 0, &vec![7; MAX_DOCUMENT]);
    escaped.source_ref = "\u{1}".repeat(4096);
    let published = r
        .publish(&escaped, 0, "escaped-physical", &policy(), d())
        .unwrap();
    let escaped_key = document_key("escaped-physical", escaped.identity.version).unwrap();
    let escaped_revision = r.store.get(&escaped_key, d()).unwrap().unwrap().version;
    assert_eq!(
        r.resolve(
            "escaped-physical",
            escaped.identity.version,
            Some(&escaped.identity.sha256),
            d()
        )
        .unwrap()
        .document,
        escaped
    );
    assert_eq!(
        r.compatible_range("escaped-physical", 1, 0, 0, d())
            .unwrap(),
        vec![escaped.clone()]
    );
    let mut repeated = escaped.clone();
    repeated.publisher_claim = "different attribution".into();
    r.publish(
        &repeated,
        published.catalogue_revision,
        "escaped-repeat",
        &policy(),
        d(),
    )
    .unwrap();
    assert_eq!(
        r.store.get(&escaped_key, d()).unwrap().unwrap().version,
        escaped_revision
    );
    assert_eq!(
        r.resolve("escaped-physical", escaped.identity.version, None, d())
            .unwrap()
            .document,
        escaped
    );
    println!("escaped 1MiB physical publication resolves/discovers and duplicate preserves leaf revision and attribution");
    let a = doc("interrupted", 0, b"exact immutable bytes\n");
    let mut interrupted = Registry {
        store: Interrupt {
            inner: connect(&pipe).store,
        },
    };
    assert!(interrupted
        .publish(&a, 0, "interrupted", &policy(), d())
        .is_err());
    drop(interrupted);
    assert_eq!(
        r.resolve(
            "interrupted",
            a.identity.version,
            Some(&a.identity.sha256),
            d()
        )
        .unwrap()
        .document,
        a
    );
    assert_eq!(r.catalogue("interrupted", d()).unwrap().revision, 0);
    let leaf_key = document_key("interrupted", a.identity.version).unwrap();
    let leaf_revision = r.store.get(&leaf_key, d()).unwrap().unwrap().version;
    drop(r);
    drop(server.take());
    server = Some(Server::start(&root, &pipe, 2));
    let mut r = connect(&pipe);
    assert_eq!(
        r.resolve(
            "interrupted",
            a.identity.version,
            Some(&a.identity.sha256),
            d()
        )
        .unwrap()
        .document,
        a
    );
    assert_eq!(r.catalogue("interrupted", d()).unwrap().revision, 0);
    assert_eq!(
        r.store.get(&leaf_key, d()).unwrap().unwrap().version,
        leaf_revision
    );
    let p = r
        .publish(&a, 0, "repair-after-restart", &policy(), d())
        .unwrap();
    let duplicate = r
        .publish(&a, p.catalogue_revision, "duplicate", &policy(), d())
        .unwrap();
    assert_eq!(p.catalogue_revision, duplicate.catalogue_revision);
    assert_eq!(
        r.store.get(&leaf_key, d()).unwrap().unwrap().version,
        leaf_revision
    );
    println!("durable unlisted leaf survives stop/restart; re-publication repairs catalogue; duplicate writes no new revision");
    let bundle = Bundle::from_documents([a.clone()]).unwrap();
    let offers = vec![Offer {
        identity: a.identity.clone(),
        capabilities: Default::default(),
        max_frame: 4096,
    }];
    let requirements = vec![Requirement {
        family: "interrupted".into(),
        major: 1,
        min_minor: 0,
        max_minor: 0,
        required: true,
        optional_capabilities: Default::default(),
        capabilities: Default::default(),
    }];
    r.retire(
        &a.identity,
        p.catalogue_revision,
        "historical",
        "retire",
        &policy(),
        d(),
    )
    .unwrap();
    assert!(r
        .compatible_range("interrupted", 1, 0, 0, d())
        .unwrap()
        .is_empty());
    r.resolve("interrupted", a.identity.version, None, d())
        .unwrap();
    assert!(r
        .negotiate_live(&bundle, &offers, &offers, &requirements, d())
        .is_err());
    drop(r);
    drop(server.take());
    for peers in [1, 8, 32] {
        for _ in 0..peers {
            let n = negotiate(&bundle, &offers, &offers, &requirements).unwrap();
            assert_eq!(n.selected[0].retirement_status, "unknown");
            assert_eq!(n.selected[0].freshness, "bundle");
        }
    }
    assert!(matches!(
        negotiate(&Bundle::default(), &offers, &offers, &requirements),
        Err(schema_registry::Error::RegistryUnavailable)
    ));
    assert!(Client::connect_pipe(
        Path::new(&pipe),
        Options::new("outage-live-catalogue", 65536),
        d().local
    )
    .is_err());
    println!("actual server stopped: loaded known triple negotiates 1/8/32 peers in RAM; unknown refuses registry_unavailable; live catalogue connection refuses");
}

#[test]
#[ignore = "explicit owned resident qualification; see README"]
fn uncertain_server_refusal_local_horizon_and_epoch_preserve_intent() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = PathBuf::from(std::env::var_os("SCHEMA_TEST_ROOT").expect("owned scratch root"))
        .join(format!("refusal-{stamp}"));
    fs::create_dir_all(&root).unwrap();
    let pipe = format!(
        r"\\.\pipe\schema-refusal-fixture-{}-{stamp}",
        std::process::id()
    );
    let mut server = Some(Server::start_with_retry(&root, &pipe, 1, Some(2000)));
    let mut observer = connect(&pipe);
    let mut store = SdkStore::new(fault_client(&pipe, true), "refusal-intent".into()).unwrap();
    assert!(matches!(
        store.cas("original", 0, b"original effect", "original-intent", d()),
        Err(schema_registry::Error::Store(
            membus::client::Error::Uncertain { .. }
        ))
    ));
    let held = store.pending().unwrap().request().clone();
    let epoch = store.pending().unwrap().epoch();
    let observed_until = Instant::now() + Duration::from_secs(5);
    let original = loop {
        if let Some(value) = observer.store.get("original", d()).unwrap() {
            break value;
        }
        assert!(
            Instant::now() < observed_until,
            "original effect not observed"
        );
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(original.bytes, b"original effect");
    store.replace_client(fault_client_delayed(&pipe, false, 2500));
    // SDK's local horizon check precedes this transport delay and actual server13.
    let error = store.retry_pending(d()).unwrap_err();
    match error {
        schema_registry::Error::Store(membus::client::Error::Uncertain {
            epoch: actual_epoch,
            operation_id,
            cause,
        }) => {
            assert_eq!(actual_epoch, epoch);
            assert_eq!(operation_id, held.operation_id);
            assert!(matches!(*cause, membus::client::Error::Refused(ref r) if r.code == 13));
        }
        other => panic!("continuing uncertainty with actual refusal13 required: {other}"),
    }
    assert_eq!(store.pending().unwrap().request(), &held);
    assert_eq!(store.pending().unwrap().epoch(), epoch);
    assert!(matches!(
        store.cas("replacement", 0, b"forbidden", "replacement-intent", d()),
        Err(schema_registry::Error::Invalid(_))
    ));
    assert!(observer.store.get("replacement", d()).unwrap().is_none());
    let after = observer.store.get("original", d()).unwrap().unwrap();
    assert_eq!(after.bytes, original.bytes);
    assert_eq!(after.version, original.version);
    // This is the SDK's LOCAL horizon guard, distinct from the earlier server13.
    assert!(matches!(
        store.retry_pending(d()),
        Err(schema_registry::Error::Store(
            membus::client::Error::RetryWindowExpired
        ))
    ));
    assert_eq!(store.pending().unwrap().request(), &held);
    assert!(store
        .cas("replacement", 0, b"forbidden", "replacement-intent", d())
        .is_err());
    assert!(observer.store.get("replacement", d()).unwrap().is_none());
    println!("actual delayed server13 retains original uncertain request/epoch, refusal cause and replacement guard; SDK-local horizon separately retains intent");
    drop(observer);
    drop(server.take());
    server = Some(Server::start_with_retry(&root, &pipe, 2, Some(2000)));
    store.replace_client(fault_client(&pipe, false));
    assert!(
        matches!(store.retry_pending(d()), Err(schema_registry::Error::Store(membus::client::Error::EpochChanged { expected, actual })) if expected == epoch && actual != epoch)
    );
    assert_eq!(store.pending().unwrap().request(), &held);
    assert_eq!(store.pending().unwrap().epoch(), epoch);
    assert!(store
        .cas("replacement", 0, b"forbidden", "replacement-intent", d())
        .is_err());
    let mut after_restart = connect(&pipe);
    assert!(after_restart
        .store
        .get("replacement", d())
        .unwrap()
        .is_none());
    let persisted = after_restart.store.get("original", d()).unwrap().unwrap();
    assert_eq!(persisted.bytes, original.bytes);
    assert_eq!(persisted.version, original.version);
    println!("actual restart epoch change retains same original request/epoch and replacement guard; original bytes/revision unchanged");
    drop(after_restart);
    drop(store);
    drop(server.take());
}
