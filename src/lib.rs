//! Immutable definitions and exact-identity negotiation. See README.md and Membus `repo-membus-schema-registry`.
pub mod governance;
#[cfg(feature = "store")]
pub mod registry;
#[cfg(feature = "store")]
pub mod sdk;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
};

pub const PROTOCOL: &str = "membus.schema-registry/1";
pub const MAX_DOCUMENT: usize = 1024 * 1024;
// Hex payload plus JSON escaping: legal metadata strings total <=6,320 UTF-8
// bytes, each expanding by at most six; fixed fields fit in the remaining room.
pub const MAX_STORED_DOCUMENT: usize = 2 * MAX_DOCUMENT + 65536;
pub const MAX_CATALOGUE: usize = 64 * 1024;
pub const MAX_VERSIONS: usize = 128;
// A bundle manifest.json, read only by Bundle::load. MAX_VERSIONS entries at the
// per-field metadata maxima need about 841 KiB, beyond the per-family catalogue bound.
pub const MAX_MANIFEST: usize = MAX_DOCUMENT;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Invalid(&'static str),
    NameTooLarge,
    DocumentTooLarge,
    CatalogueFull,
    DigestMismatch,
    ImmutableConflict,
    DocumentUnavailable,
    RegistryUnavailable,
    RegistryWarming,
    Retired,
    RetentionPolicyUnknown,
    CatalogueConflict {
        expected: u64,
        actual: u64,
    },
    RequiredAbsent {
        family: String,
        capability: String,
    },
    UnsupportedProtocol {
        family: String,
        offered: Vec<Identity>,
        peer: Vec<Identity>,
    },
    Deadline,
    #[cfg(feature = "store")]
    Store(membus::client::Error),
    Io(std::io::Error),
    Json(serde_json::Error),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}
impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NameTooLarge => "name_too_large",
            Self::DocumentTooLarge => "document_too_large",
            Self::CatalogueFull => "catalogue_full",
            Self::DigestMismatch => "digest_mismatch",
            Self::ImmutableConflict => "immutable_conflict",
            Self::DocumentUnavailable => "document_unavailable",
            Self::RegistryUnavailable => "registry_unavailable",
            Self::RegistryWarming => "registry_warming",
            Self::RequiredAbsent { .. } => "required_absent",
            Self::UnsupportedProtocol { .. } => "unsupported_protocol",
            Self::RetentionPolicyUnknown => "retention_policy_unknown",
            Self::CatalogueConflict { .. } => "catalogue_conflict",
            Self::Deadline => "deadline",
            Self::Retired => "retired",
            #[cfg(feature = "store")]
            Self::Store(membus::client::Error::Uncertain { .. }) => "uncertain",
            #[cfg(feature = "store")]
            Self::Store(membus::client::Error::Transport(_)) => "registry_unavailable",
            #[cfg(feature = "store")]
            Self::Store(_) => "store_refusal",
            Self::Io(_) => "io_error",
            Self::Json(_) | Self::Invalid(_) => "invalid",
        }
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

pub fn digest(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|b| {
            [
                DIGITS[(b >> 4) as usize] as char,
                DIGITS[(b & 15) as usize] as char,
            ]
        })
        .collect()
}
fn unhex(s: &str) -> Result<Vec<u8>> {
    if s.len() & 1 != 0
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::Invalid("lowercase hex"));
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| Error::Invalid("hex")))
        .collect()
}
pub mod byte_hex {
    use super::*;
    pub fn serialize<S: serde::Serializer>(v: &[u8], s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&hex(v))
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<Vec<u8>, D::Error> {
        unhex(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}
pub fn validate_name(name: &str) -> Result<()> {
    if name.len() > 400 {
        return Err(Error::NameTooLarge);
    }
    if name.is_empty() {
        return Err(Error::Invalid("empty name"));
    }
    Ok(())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub family: String,
    pub wire_id: String,
    pub version: Version,
    pub sha256: String,
}
impl Identity {
    pub fn validate(&self) -> Result<()> {
        validate_name(&self.family)?;
        validate_name(&self.wire_id)?;
        if self.sha256.len() != 64 || unhex(&self.sha256)?.len() != 32 {
            return Err(Error::Invalid("sha256"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub identity: Identity,
    pub content_kind: String,
    pub publisher_claim: String,
    pub source_ref: String,
    #[serde(with = "byte_hex")]
    pub bytes: Vec<u8>,
}
impl Document {
    pub fn validate(&self) -> Result<()> {
        self.identity.validate()?;
        if self.bytes.len() > MAX_DOCUMENT {
            return Err(Error::DocumentTooLarge);
        }
        if self.content_kind.len() > 400
            || self.publisher_claim.len() > 1024
            || self.source_ref.len() > 4096
        {
            return Err(Error::Invalid("document metadata bound"));
        }
        if digest(&self.bytes) != self.identity.sha256 {
            return Err(Error::DigestMismatch);
        }
        Ok(())
    }
}
#[derive(Debug, Serialize)]
pub struct Resolution {
    pub protocol: String,
    pub document: Document,
    pub source: String,
    pub catalogue_revision: Option<u64>,
    pub retirement_status: String,
    pub freshness: String,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleEntry {
    pub identity: Identity,
    pub file: String,
    pub content_kind: String,
    pub source_ref: String,
    pub publisher_claim: String,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub protocol: String,
    pub entries: Vec<BundleEntry>,
}
#[derive(Default)]
pub struct Bundle {
    docs: BTreeMap<(String, Version), Document>,
}
impl Bundle {
    pub fn from_documents(docs: impl IntoIterator<Item = Document>) -> Result<Self> {
        let mut bundle = Self::default();
        for doc in docs {
            doc.validate()?;
            let key = (doc.identity.family.clone(), doc.identity.version);
            if let Some(old) = bundle.docs.get(&key) {
                if old != &doc {
                    return Err(Error::ImmutableConflict);
                }
            } else {
                if bundle.docs.len() == MAX_VERSIONS {
                    return Err(Error::CatalogueFull);
                }
                bundle.docs.insert(key, doc);
            }
        }
        Ok(bundle)
    }
    /// Read and verify release assets once; negotiation never reopens these files.
    pub fn load(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        let bytes = read_bounded(&root.join("manifest.json"), MAX_MANIFEST)?;
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        if manifest.protocol != PROTOCOL || manifest.entries.len() > MAX_VERSIONS {
            return Err(Error::Invalid("bundle manifest"));
        }
        let mut docs = Vec::new();
        for e in manifest.entries {
            // Flat release assets only; canonical containment also excludes symlink escapes.
            if e.file.is_empty()
                || e.file.contains(['/', '\\', ':'])
                || e.file == "."
                || e.file == ".."
            {
                return Err(Error::Invalid("bundle file"));
            }
            let path = root.join(&e.file).canonicalize()?;
            if path.parent() != Some(root.as_path()) {
                return Err(Error::Invalid("bundle containment"));
            }
            docs.push(Document {
                identity: e.identity,
                content_kind: e.content_kind,
                source_ref: e.source_ref,
                publisher_claim: e.publisher_claim,
                bytes: read_bounded(&path, MAX_DOCUMENT)?,
            });
        }
        Self::from_documents(docs)
    }
    pub fn resolve(&self, id: &Identity) -> Result<&Document> {
        id.validate()?;
        let d = self
            .docs
            .get(&(id.family.clone(), id.version))
            .ok_or(Error::RegistryUnavailable)?;
        if d.identity != *id {
            return Err(Error::DigestMismatch);
        }
        Ok(d)
    }
    pub fn identities(&self) -> impl Iterator<Item = &Identity> {
        self.docs.values().map(|d| &d.identity)
    }
    pub fn exact(
        &self,
        family: &str,
        version: Version,
        sha: Option<&str>,
    ) -> Result<Option<&Document>> {
        validate_name(family)?;
        let d = self.docs.get(&(family.into(), version));
        if d.is_some_and(|d| sha.is_some_and(|s| s != d.identity.sha256)) {
            return Err(Error::DigestMismatch);
        }
        Ok(d)
    }
}
pub fn read_bounded(path: &Path, bound: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(bound as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > bound {
        return Err(Error::DocumentTooLarge);
    }
    Ok(bytes)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    pub identity: Identity,
    pub capabilities: BTreeSet<String>,
    pub max_frame: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub family: String,
    pub major: u32,
    pub min_minor: u32,
    pub max_minor: u32,
    pub required: bool,
    pub capabilities: BTreeSet<String>,
    #[serde(default)]
    pub optional_capabilities: BTreeSet<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SelectedContext {
    pub identity: Identity,
    pub capabilities: BTreeSet<String>,
    pub max_frame: u32,
    pub source: String,
    pub freshness: String,
    pub retirement_status: String,
}
impl SelectedContext {
    /// Dispatch requires the complete selected identity; callers cannot pass a bare family.
    pub fn validate_dispatch(&self, expected: &Identity) -> Result<()> {
        self.identity.validate()?;
        expected.validate()?;
        if &self.identity != expected {
            return Err(Error::DigestMismatch);
        }
        Ok(())
    }
}
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Absence {
    pub family: String,
    /// None denotes the family itself; Some names a capability in this family.
    pub capability: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Negotiated {
    pub protocol: String,
    pub selected: Vec<SelectedContext>,
    pub absent: Vec<Absence>,
}

/// Operates only on already loaded definitions and caller-declared tested offers.
/// Merely loading a definition never advertises an implementation.
pub fn negotiate(
    bundle: &Bundle,
    local: &[Offer],
    peer: &[Offer],
    requirements: &[Requirement],
) -> Result<Negotiated> {
    negotiate_inner(Some(bundle), local, peer, requirements)
}
#[cfg(feature = "store")]
pub(crate) fn validate_negotiation_inputs(
    local: &[Offer],
    peer: &[Offer],
    requirements: &[Requirement],
) -> Result<()> {
    // Preserve original-set admission checks without resolving an as-yet ineligible winner.
    negotiate_inner(None, local, peer, requirements).map(|_| ())
}
fn negotiate_inner(
    bundle: Option<&Bundle>,
    local: &[Offer],
    peer: &[Offer],
    requirements: &[Requirement],
) -> Result<Negotiated> {
    if local.len() > MAX_VERSIONS || peer.len() > MAX_VERSIONS || requirements.len() > MAX_VERSIONS
    {
        return Err(Error::Invalid("offer bound"));
    }
    for offers in [local, peer] {
        let mut seen = BTreeSet::new();
        for o in offers {
            o.identity.validate()?;
            if o.max_frame == 0 || o.capabilities.len() > MAX_VERSIONS {
                return Err(Error::Invalid("offer bounds"));
            }
            for cap in &o.capabilities {
                validate_name(cap)?;
            }
            if !seen.insert((o.identity.family.clone(), o.identity.version)) {
                return Err(Error::Invalid("duplicate offer"));
            }
        }
    }
    let mut out = Negotiated {
        protocol: PROTOCOL.into(),
        selected: vec![],
        absent: vec![],
    };
    let mut families = BTreeSet::new();
    for r in requirements {
        validate_name(&r.family)?;
        if r.min_minor > r.max_minor
            || r.capabilities.len() > MAX_VERSIONS
            || r.optional_capabilities.len() > MAX_VERSIONS
            || !families.insert(&r.family)
        {
            return Err(Error::Invalid("requirement"));
        }
        for cap in r.capabilities.iter().chain(r.optional_capabilities.iter()) {
            validate_name(cap)?;
        }
        let eligible = |o: &&Offer| {
            o.identity.family == r.family
                && o.identity.version.major == r.major
                && (r.min_minor..=r.max_minor).contains(&o.identity.version.minor)
        };
        let ours: Vec<_> = local.iter().filter(eligible).collect();
        let theirs: Vec<_> = peer.iter().filter(eligible).collect();
        for a in &ours {
            for b in &theirs {
                if a.identity.version == b.identity.version && a.identity != b.identity {
                    return Err(Error::DigestMismatch);
                }
            }
        }
        let best = ours
            .iter()
            .flat_map(|a| {
                theirs.iter().filter_map(move |b| {
                    (a.identity == b.identity
                        && r.capabilities.is_subset(&a.capabilities)
                        && r.capabilities.is_subset(&b.capabilities))
                    .then_some((*a, *b))
                })
            })
            .max_by_key(|(a, _)| a.identity.version);
        if let Some((a, b)) = best {
            if let Some(bundle) = bundle {
                bundle.resolve(&a.identity)?;
            }
            for cap in &r.optional_capabilities {
                if !a.capabilities.contains(cap) || !b.capabilities.contains(cap) {
                    out.absent.push(Absence {
                        family: r.family.clone(),
                        capability: Some(cap.clone()),
                    });
                }
            }
            out.selected.push(SelectedContext {
                identity: a.identity.clone(),
                capabilities: a
                    .capabilities
                    .intersection(&b.capabilities)
                    .cloned()
                    .collect(),
                max_frame: a.max_frame.min(b.max_frame),
                source: "bundle".into(),
                freshness: "bundle".into(),
                retirement_status: "unknown".into(),
            });
        } else if !r.required {
            out.absent.push(Absence {
                family: r.family.clone(),
                capability: None,
            });
        } else if ours.is_empty() || theirs.is_empty() {
            return Err(Error::UnsupportedProtocol {
                family: r.family.clone(),
                offered: local
                    .iter()
                    .filter(|o| o.identity.family == r.family)
                    .map(|o| o.identity.clone())
                    .collect(),
                peer: peer
                    .iter()
                    .filter(|o| o.identity.family == r.family)
                    .map(|o| o.identity.clone())
                    .collect(),
            });
        } else if let Some((a, b)) = ours
            .iter()
            .flat_map(|a| theirs.iter().map(move |b| (*a, *b)))
            .find(|(a, b)| a.identity == b.identity)
        {
            let missing = r
                .capabilities
                .iter()
                .find(|c| !a.capabilities.contains(*c) || !b.capabilities.contains(*c))
                .ok_or(Error::Invalid("required capability"))?;
            return Err(Error::RequiredAbsent {
                family: r.family.clone(),
                capability: missing.clone(),
            });
        } else {
            return Err(Error::UnsupportedProtocol {
                family: r.family.clone(),
                offered: ours.iter().map(|o| o.identity.clone()).collect(),
                peer: theirs.iter().map(|o| o.identity.clone()).collect(),
            });
        }
    }
    Ok(out)
}
