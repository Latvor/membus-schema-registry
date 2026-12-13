#[cfg(feature = "store")]
use membus::client::{Client, Deadline, Options, Transport};
#[cfg(feature = "store")]
use schema_registry::{registry::*, sdk::SdkStore};
use schema_registry::{governance::*, *};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
};
#[cfg(feature = "store")]
use std::time::{Duration, Instant};

struct Args {
    command: String,
    values: BTreeMap<String, String>,
}
impl Args {
    fn parse() -> Result<Self> {
        let mut args = std::env::args().skip(1);
        let command = args.next().ok_or(Error::Invalid(
            "expected publish/resolve/compatible/retire/negotiate/verify-structure/check-edition",
        ))?;
        let mut values = BTreeMap::new();
        while let Some(flag) = args.next() {
            if !flag.starts_with("--") {
                return Err(Error::Invalid("expected --option value"));
            }
            let v = if flag == "--require-live-catalogue" {
                "true".into()
            } else {
                args.next().ok_or(Error::Invalid("missing option value"))?
            };
            if values.insert(flag, v).is_some() {
                return Err(Error::Invalid("duplicate option"));
            }
        }
        let common = ["--bundle", "--pipe", "--tcp", "--timeout-ms"];
        let allowed: &[&str] = match command.as_str() {
            "publish" => &[
                "--id",
                "--wire-id",
                "--version",
                "--document",
                "--expected-catalog",
                "--operation-id",
                "--kv-nonexpiring-definition",
                "--publisher-claim",
                "--source-ref",
                "--content-kind",
            ],
            "retire" => &[
                "--id",
                "--wire-id",
                "--version",
                "--digest",
                "--expected-catalog",
                "--operation-id",
                "--kv-nonexpiring-definition",
                "--reason",
            ],
            "resolve" => &["--id", "--version", "--digest", "--require-live-catalogue"],
            "compatible" => &["--id", "--major", "--min-minor", "--max-minor"],
            "negotiate" => &[
                "--local",
                "--peer",
                "--required",
                "--require-live-catalogue",
            ],
            "verify-structure" => &["--records", "--system"],
            "check-edition" => &[
                "--current",
                "--proposed",
                "--require-predicates",
                "--pin-store",
                "--dialect",
                "--schema-store",
            ],
            _ => return Err(Error::Invalid("unknown command")),
        };
        if values
            .keys()
            .any(|k| !common.contains(&k.as_str()) && !allowed.contains(&k.as_str()))
        {
            return Err(Error::Invalid("unknown option"));
        }
        if values.contains_key("--tcp") && values.contains_key("--pipe") {
            return Err(Error::Invalid("select one endpoint"));
        }
        Ok(Self { command, values })
    }
    fn val(&self, k: &str) -> Result<&str> {
        self.values
            .get(k)
            .map(String::as_str)
            .ok_or(Error::Invalid("missing required option"))
    }
    fn opt(&self, k: &str) -> Option<&str> {
        self.values.get(k).map(String::as_str)
    }
    #[cfg(feature = "store")]
    fn number<T: std::str::FromStr>(&self, k: &str) -> Result<T> {
        self.val(k)?
            .parse()
            .map_err(|_| Error::Invalid("unsigned integer option"))
    }
    fn version(&self) -> Result<Version> {
        let (major, minor) = self
            .val("--version")?
            .split_once('.')
            .ok_or(Error::Invalid("version M.m"))?;
        Ok(Version {
            major: major.parse().map_err(|_| Error::Invalid("major"))?,
            minor: minor.parse().map_err(|_| Error::Invalid("minor"))?,
        })
    }
}
fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
fn load_system_edition(path: &Path, pin_store: Option<&Path>) -> Result<SystemEdition> {
    let Some(store) = pin_store else {
        return SystemEdition::load(path);
    };
    let bytes = read_bounded(path, MAX_SYSTEM)?;
    let system_sha = digest(&bytes);
    let document: Map<String, Value> = serde_json::from_slice(&bytes)?;
    let mut expected_by_path: BTreeMap<String, VecDeque<String>> = BTreeMap::new();
    if let Some(pins) = document.get("domains").and_then(Value::as_array) {
        for pin in pins {
            if let (Some(p), Some(sha)) = (
                pin.get("path").and_then(Value::as_str),
                pin.get("sha256").and_then(Value::as_str),
            ) {
                expected_by_path
                    .entry(p.to_string())
                    .or_default()
                    .push_back(sha.to_string());
            }
        }
    }
    let base = path.parent().unwrap_or(Path::new("."));
    Ok(SystemEdition::resolve(path.into(), document, |p| {
        let want = expected_by_path.get_mut(p).and_then(VecDeque::pop_front);
        let primary = read_bounded(&base.join(p), MAX_DOMAIN);
        let matches_primary = primary
            .as_ref()
            .ok()
            .is_some_and(|b| want.as_deref().is_none_or(|w| digest(b) == w));
        if matches_primary {
            return primary;
        }
        if let Some(w) = want.as_deref().filter(|w| is_hex64(w)) {
            if let Ok(stored) = read_bounded(&store.join(w), MAX_DOMAIN) {
                return Ok(stored);
            }
        }
        primary
    })
    .with_sha256(system_sha))
}
fn load_dialect(path: &Path) -> Result<BTreeSet<String>> {
    let list: Vec<String> = serde_json::from_slice(&read_bounded(path, MAX_SYSTEM)?)
        .map_err(|_| Error::Invalid("dialect must be a JSON array of strings"))?;
    Ok(list.into_iter().collect())
}
fn load_json<T: serde::de::DeserializeOwned>(path: &str) -> Result<T> {
    Ok(serde_json::from_slice(&read_bounded(
        Path::new(path),
        MAX_CATALOGUE,
    )?)?)
}
fn bundle(a: &Args) -> Result<Bundle> {
    match a.opt("--bundle") {
        Some(p) => Bundle::load(Path::new(p)),
        None => Ok(Bundle::default()),
    }
}
#[cfg(feature = "store")]
fn identity(a: &Args) -> Result<Identity> {
    let i = Identity {
        family: a.val("--id")?.into(),
        wire_id: a.val("--wire-id")?.into(),
        version: a.version()?,
        sha256: a.val("--digest")?.into(),
    };
    i.validate()?;
    Ok(i)
}
#[cfg(feature = "store")]
fn deadline(a: &Args) -> Result<Deadline> {
    let ms = a
        .opt("--timeout-ms")
        .unwrap_or("5000")
        .parse::<u64>()
        .map_err(|_| Error::Invalid("timeout"))?;
    if ms == 0 || ms > 60000 {
        return Err(Error::Invalid("timeout 1..60000ms"));
    }
    Ok(Deadline {
        unix_ms: membus::now_ms() + ms,
        local: Instant::now() + Duration::from_millis(ms),
    })
}
#[cfg(feature = "store")]
fn online<T: Transport>(a: &Args, client: Client<T>, d: Deadline) -> Result<Value> {
    let mut registry = Registry {
        store: SdkStore::new(client, "schema-cli".into())?,
    };
    let policy = PublicationPolicy::ReleasePinnedNonexpiring {
        kv_definition_sha256: a.opt("--kv-nonexpiring-definition").unwrap_or("").into(),
    };
    let result = match a.command.as_str() {
        "publish" => {
            let bytes = read_bounded(Path::new(a.val("--document")?), MAX_DOCUMENT)?;
            let doc = Document {
                identity: Identity {
                    family: a.val("--id")?.into(),
                    wire_id: a.val("--wire-id")?.into(),
                    version: a.version()?,
                    sha256: digest(&bytes),
                },
                content_kind: a.val("--content-kind")?.into(),
                publisher_claim: a.val("--publisher-claim")?.into(),
                source_ref: a.val("--source-ref")?.into(),
                bytes,
            };
            serde_json::to_value(registry.publish(
                &doc,
                a.number("--expected-catalog")?,
                a.val("--operation-id")?,
                &policy,
                d,
            )?)?
        }
        "retire" => {
            json!({"protocol":PROTOCOL,"catalogue":registry.retire(&identity(a)?,a.number("--expected-catalog")?,a.val("--reason")?,a.val("--operation-id")?,&policy,d)?})
        }
        "compatible" => {
            json!({"protocol":PROTOCOL,"candidates":registry.compatible_range(a.val("--id")?,a.number("--major")?,a.number("--min-minor")?,a.number("--max-minor")?,d)?})
        }
        "resolve" => {
            let mut r = match bundle(a)?.exact(a.val("--id")?, a.version()?, a.opt("--digest"))? {
                Some(doc) => Resolution {
                    protocol: PROTOCOL.into(),
                    document: doc.clone(),
                    source: "bundle".into(),
                    catalogue_revision: None,
                    retirement_status: "unknown".into(),
                    freshness: "bundle".into(),
                },
                None => registry.resolve(a.val("--id")?, a.version()?, a.opt("--digest"), d)?,
            };
            if a.opt("--require-live-catalogue").is_some() {
                registry.verify_live_catalogue(&mut r, d)?;
            }
            serde_json::to_value(r)?
        }
        "negotiate" => serde_json::to_value(registry.negotiate_live(
            &bundle(a)?,
            &load_json::<Vec<Offer>>(a.val("--local")?)?,
            &load_json::<Vec<Offer>>(a.val("--peer")?)?,
            &load_json::<Vec<Requirement>>(a.val("--required")?)?,
            d,
        )?)?,
        _ => return Err(Error::Invalid("command")),
    };
    Ok(result)
}
/// Offline governance commands; `None` for commands that need the registry.
fn governance(a: &Args) -> Result<Option<Value>> {
    Ok(Some(match a.command.as_str() {
        "verify-structure" => {
            let records = parse_records(&read_bounded(
                Path::new(a.val("--records")?),
                MAX_GRAPH_INPUT,
            )?)?;
            let mut policy = StructurePolicy::default();
            if let Some(system) = a.opt("--system") {
                let system = SystemEdition::load(Path::new(system))?;
                if let Some(v) = system.pin_violations.first() {
                    return Err(Error::Invalid(v.code));
                }
                policy.vocabulary = Some(system.vocabulary());
                policy.inverses = system.inverses();
            }
            serde_json::to_value(verify_structure(&records, &policy))?
        }
        "check-edition" => {
            let required_predicates: BTreeSet<String> = a
                .opt("--require-predicates")
                .map(|s| {
                    s.split(',')
                        .filter(|p| !p.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let pin_store = a.opt("--pin-store").map(Path::new);
            let allowed_dialect_keywords = a
                .opt("--dialect")
                .map(|p| load_dialect(Path::new(p)))
                .transpose()?;
            let schema_store = a.opt("--schema-store").map(PathBuf::from);
            let options = MigrationOptions {
                required_predicates,
                allowed_dialect_keywords,
                schema_store,
            };
            serde_json::to_value(check_edition_migration_with_options(
                &load_system_edition(Path::new(a.val("--current")?), pin_store)?,
                &load_system_edition(Path::new(a.val("--proposed")?), pin_store)?,
                &options,
            ))?
        }
        _ => return Ok(None),
    }))
}
fn run() -> Result<Value> {
    let a = Args::parse()?;
    if let Some(report) = governance(&a)? {
        return Ok(report);
    }
    if a.opt("--require-live-catalogue").is_none() {
        match a.command.as_str() {
            "negotiate" => {
                let selection = negotiate(
                    &bundle(&a)?,
                    &load_json::<Vec<Offer>>(a.val("--local")?)?,
                    &load_json::<Vec<Offer>>(a.val("--peer")?)?,
                    &load_json::<Vec<Requirement>>(a.val("--required")?)?,
                )?;
                return Ok(serde_json::to_value(selection)?);
            }
            "resolve" => {
                if let Some(doc) =
                    bundle(&a)?.exact(a.val("--id")?, a.version()?, a.opt("--digest"))?
                {
                    return Ok(serde_json::to_value(Resolution {
                        protocol: PROTOCOL.into(),
                        document: doc.clone(),
                        source: "bundle".into(),
                        catalogue_revision: None,
                        retirement_status: "unknown".into(),
                        freshness: "bundle".into(),
                    })?);
                }
            }
            _ => {}
        }
    }
    if let Some(id) = a.opt("--id") {
        validate_name(id)?;
    }
    #[cfg(feature = "store")]
    {
        if a.command == "publish" {
            let _ = read_bounded(Path::new(a.val("--document")?), MAX_DOCUMENT)?;
        }
        let d = deadline(&a)?;
        let options = Options::new("schema-cli", membus::MAX_FRAME);
        if let Some(tcp) = a.opt("--tcp") {
            let address = tcp.parse().map_err(|_| Error::Invalid("TCP address"))?;
            let client = Client::connect_tcp(address, options, d.local).map_err(store_error)?;
            return online(&a, client, d);
        }
        #[cfg(windows)]
        if let Some(pipe) = a.opt("--pipe") {
            let client =
                Client::connect_pipe(Path::new(pipe), options, d.local).map_err(store_error)?;
            return online(&a, client, d);
        }
        #[cfg(not(windows))]
        if a.opt("--pipe").is_some() {
            return Err(Error::Invalid("named pipes require Windows"));
        }
    }
    Err(Error::RegistryUnavailable)
}
fn main() {
    match run() {
        // A governance report that found violations is printed and exits 2.
        Ok(v) => {
            println!("{v}");
            if v.get("ok") == Some(&Value::Bool(false)) {
                std::process::exit(2)
            }
        }
        Err(e) => {
            let scope = match &e {
                Error::RequiredAbsent { family, capability } => {
                    json!({"family":family,"capability":capability})
                }
                Error::UnsupportedProtocol {
                    family,
                    offered,
                    peer,
                } => json!({"family":family,"offered":offered,"peer":peer}),
                _ => Value::Null,
            };
            println!(
                "{}",
                json!({"protocol":PROTOCOL,"error":e.code(),"detail":e.to_string(),"scope":scope})
            );
            std::process::exit(1)
        }
    }
}
