//! Cooperative immutable leaves and bounded advisory catalogue; no store ACL claim.
use crate::*;
use membus::client::{Ack, CommittedValue, Deadline};
use std::{
    thread,
    time::{Duration, Instant},
};

pub const NAMESPACE: &str = "schema-registry";
pub trait Store {
    fn get(&mut self, key: &str, deadline: Deadline) -> Result<Option<CommittedValue>>;
    fn get_many(
        &mut self,
        keys: &[String],
        deadline: Deadline,
    ) -> Result<Vec<Option<CommittedValue>>> {
        keys.iter().map(|k| self.get(k, deadline)).collect()
    }
    fn cas(
        &mut self,
        key: &str,
        expected: u64,
        bytes: &[u8],
        operation_id: &str,
        deadline: Deadline,
    ) -> Result<u64>;
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueEntry {
    pub identity: Identity,
    pub retired: bool,
    pub reason: Option<String>,
    pub compatibility_refs: Vec<String>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalogue {
    /// Logical per-family generation; the KV revision used for CAS is on CatalogueHead.
    pub catalogue_revision: u64,
    pub versions: Vec<CatalogueEntry>,
}
#[derive(Clone, Debug, Serialize)]
pub struct CatalogueHead {
    pub revision: u64,
    pub catalogue: Catalogue,
}
/// Result of publishing an immutable leaf into the catalogue.
///
/// Leaf immutability is keyed on `(identity, bytes)`. Provenance metadata
/// (`content_kind`, `publisher_claim`, `source_ref`) is first-writer-wins on
/// the stored leaf and is always returned verbatim from the stored document.
#[derive(Debug, Serialize)]
pub struct Publication {
    pub protocol: String,
    pub identity: Identity,
    pub content_kind: String,
    pub publisher_claim: String,
    pub source_ref: String,
    pub catalogue_revision: u64,
    pub generation: u64,
    pub retired: bool,
}
pub use crate::Resolution;
/// Explicit operator assertion that the namespace is nonexpiring, bound to the
/// frozen membus.kv/1 definition bundled as `bundles/kv1.md` (its SHA-256).
/// That document is an immutable snapshot and is not advanced with the compiled
/// membus dependency, so re-review its retention semantics before moving that pin.
/// Lifecycle-enabled stores are unsupported until a real policy capability is received.
pub enum PublicationPolicy {
    ReleasePinnedNonexpiring { kv_definition_sha256: String },
    LifecyclePolicyUnknown,
}
impl PublicationPolicy {
    fn validate(&self) -> Result<()> {
        match self {
            Self::ReleasePinnedNonexpiring {
                kv_definition_sha256,
            } if kv_definition_sha256 == &digest(include_bytes!("../bundles/kv1.md")) => Ok(()),
            _ => Err(Error::RetentionPolicyUnknown),
        }
    }
}
pub fn document_key(family: &str, version: Version) -> Result<String> {
    key(
        family,
        &format!("document/{{}}/{}/{}", version.major, version.minor),
    )
}
pub fn catalogue_key(family: &str) -> Result<String> {
    key(family, "catalog/{}")
}
fn key(family: &str, template: &str) -> Result<String> {
    validate_name(family)?;
    let mut encoded = (family.len() as u32).to_le_bytes().to_vec();
    encoded.extend_from_slice(family.as_bytes());
    let k = template.replace("{}", &hex(&encoded));
    if k.len() > 1024 {
        return Err(Error::NameTooLarge);
    }
    Ok(k)
}
fn budget(d: Deadline) -> Result<()> {
    if Instant::now() >= d.local || membus::now_ms() >= d.unix_ms {
        Err(Error::Deadline)
    } else {
        Ok(())
    }
}
fn conflict(e: &Error) -> bool {
    matches!(e, Error::Store(membus::client::Error::Refused(r)) if r.code == 12 || r.code == 19)
}
fn pause(e: &Error, d: Deadline, attempt: u64) -> Result<()> {
    budget(d)?;
    if matches!(e, Error::Store(membus::client::Error::Refused(r)) if r.code == 19) {
        // Bounded jitter; no empty hot loop while another writer holds a reservation.
        let jitter = 5 + (membus::now_ms() ^ attempt.wrapping_mul(17)) % 16;
        thread::sleep(
            Duration::from_millis(jitter).min(d.local.saturating_duration_since(Instant::now())),
        );
    }
    budget(d)
}
fn operation(root: &str, suffix: &str) -> Result<String> {
    if root.is_empty() || root.len() > 800 {
        return Err(Error::Invalid("operation id"));
    }
    Ok(format!("{root}:{suffix}"))
}
pub struct Registry<S> {
    pub store: S,
}
impl<S: Store> Registry<S> {
    pub fn catalogue(&mut self, family: &str, d: Deadline) -> Result<CatalogueHead> {
        let k = catalogue_key(family)?;
        budget(d)?;
        let Some(v) = self.store.get(&k, d)? else {
            return Ok(CatalogueHead {
                revision: 0,
                catalogue: Catalogue::default(),
            });
        };
        if v.bytes.len() > MAX_CATALOGUE {
            return Err(Error::CatalogueFull);
        }
        let c: Catalogue = serde_json::from_slice(&v.bytes)?;
        if c.versions.len() > MAX_VERSIONS || c.catalogue_revision == 0 {
            return Err(Error::Invalid("catalogue"));
        }
        let mut seen = BTreeSet::new();
        for e in &c.versions {
            e.identity.validate()?;
            if e.identity.family != family
                || !seen.insert(e.identity.version)
                || e.reason.as_ref().is_some_and(|s| s.len() > 4096)
                || e.compatibility_refs.len() > MAX_VERSIONS
            {
                return Err(Error::Invalid("catalogue identity/bound"));
            }
            for r in &e.compatibility_refs {
                if r.len() > 4096 {
                    return Err(Error::Invalid("compatibility ref"));
                }
            }
        }
        Ok(CatalogueHead {
            revision: v.version,
            catalogue: c,
        })
    }
    /// Exact resolution also recovers a verified unlisted leaf after interrupted publication.
    pub fn resolve(
        &mut self,
        family: &str,
        version: Version,
        expected_digest: Option<&str>,
        d: Deadline,
    ) -> Result<Resolution> {
        let key = document_key(family, version)?;
        budget(d)?;
        let v = self.store.get(&key, d)?.ok_or(Error::DocumentUnavailable)?;
        if v.bytes.len() > MAX_STORED_DOCUMENT {
            return Err(Error::DocumentTooLarge);
        }
        let doc: Document = serde_json::from_slice(&v.bytes)?;
        doc.validate()?;
        if doc.identity.family != family
            || doc.identity.version != version
            || expected_digest.is_some_and(|h| h != doc.identity.sha256)
        {
            return Err(Error::DigestMismatch);
        }
        // Exact immutable bytes need no catalogue. This does not assert live retirement.
        Ok(Resolution {
            protocol: PROTOCOL.into(),
            document: doc,
            source: "store".into(),
            catalogue_revision: None,
            retirement_status: "unknown".into(),
            freshness: "committed_leaf".into(),
        })
    }
    pub fn verify_live_catalogue(&mut self, resolution: &mut Resolution, d: Deadline) -> Result<()> {
        let h = self.catalogue(&resolution.document.identity.family, d)?;
        let e = h
            .catalogue
            .versions
            .iter()
            .find(|e| {
                e.identity.family == resolution.document.identity.family
                    && e.identity.version == resolution.document.identity.version
            })
            .ok_or(Error::DocumentUnavailable)?;
        if e.identity != resolution.document.identity {
            return Err(Error::DigestMismatch);
        }
        resolution.catalogue_revision = Some(h.revision);
        resolution.freshness = "live_catalogue".into();
        resolution.retirement_status = if e.retired { "retired" } else { "active" }.into();
        Ok(())
    }
    pub fn publish(
        &mut self,
        doc: &Document,
        expected_catalogue_revision: u64,
        op: &str,
        policy: &PublicationPolicy,
        d: Deadline,
    ) -> Result<Publication> {
        doc.validate()?;
        policy.validate()?;
        let leaf = document_key(&doc.identity.family, doc.identity.version)?;
        let cat_key = catalogue_key(&doc.identity.family)?;
        let leaf_op = operation(op, "leaf")?;
        let bytes = serde_json::to_vec(doc)?;
        if bytes.len() > MAX_STORED_DOCUMENT {
            return Err(Error::DocumentTooLarge);
        }
        budget(d)?;
        let initial = self.catalogue(&doc.identity.family, d)?;
        if initial.revision != expected_catalogue_revision {
            if let Some(entry) = initial
                .catalogue
                .versions
                .iter()
                .find(|e| e.identity.version == doc.identity.version)
            {
                if entry.identity != doc.identity {
                    return Err(Error::ImmutableConflict);
                }
                if let Some(v) = self.store.get(&leaf, d)? {
                    if v.bytes.len() > MAX_STORED_DOCUMENT {
                        return Err(Error::DocumentTooLarge);
                    }
                    let existing: Document = serde_json::from_slice(&v.bytes)?;
                    existing.validate()?;
                    if existing.identity != doc.identity || existing.bytes != doc.bytes {
                        return Err(Error::ImmutableConflict);
                    }
                    return Ok(Publication {
                        protocol: PROTOCOL.into(),
                        identity: doc.identity.clone(),
                        content_kind: existing.content_kind,
                        publisher_claim: existing.publisher_claim,
                        source_ref: existing.source_ref,
                        catalogue_revision: initial.revision,
                        generation: initial.catalogue.catalogue_revision,
                        retired: entry.retired,
                    });
                }
            }
            return Err(Error::CatalogueConflict {
                expected: expected_catalogue_revision,
                actual: initial.revision,
            });
        }
        // Validate capacity and conflicting catalogue intent before creating a leaf.
        Self::publication_catalogue(initial.catalogue.clone(), doc)?;
        let mut tries = 0;
        let stored_doc = loop {
            budget(d)?;
            match self.store.get(&leaf, d)? {
                Some(v) => {
                    if v.bytes.len() > MAX_STORED_DOCUMENT {
                        return Err(Error::DocumentTooLarge);
                    }
                    let existing: Document = serde_json::from_slice(&v.bytes)?;
                    existing.validate()?;
                    if existing.identity != doc.identity || existing.bytes != doc.bytes {
                        return Err(Error::ImmutableConflict);
                    }
                    break existing;
                }
                None => match self.store.cas(&leaf, 0, &bytes, &leaf_op, d) {
                    Ok(_) => break doc.clone(),
                    Err(e) if conflict(&e) => {
                        tries += 1;
                        pause(&e, d, tries)?;
                    }
                    Err(e) => return Err(e),
                },
            }
        };
        let mut head = initial;
        loop {
            budget(d)?;
            let (catalogue, changed) = Self::publication_catalogue(head.catalogue.clone(), doc)?;
            let entry = catalogue
                .versions
                .iter()
                .find(|e| e.identity.version == doc.identity.version)
                .unwrap();
            if !changed {
                return Ok(Publication {
                    protocol: PROTOCOL.into(),
                    identity: doc.identity.clone(),
                    content_kind: stored_doc.content_kind,
                    publisher_claim: stored_doc.publisher_claim,
                    source_ref: stored_doc.source_ref,
                    catalogue_revision: head.revision,
                    generation: catalogue.catalogue_revision,
                    retired: entry.retired,
                });
            }
            let value = serde_json::to_vec(&catalogue)?;
            if value.len() > MAX_CATALOGUE {
                return Err(Error::CatalogueFull);
            }
            let id = operation(op, &format!("catalogue:{}", head.revision))?;
            match self.store.cas(&cat_key, head.revision, &value, &id, d) {
                Ok(rev) => {
                    return Ok(Publication {
                        protocol: PROTOCOL.into(),
                        identity: doc.identity.clone(),
                        content_kind: stored_doc.content_kind,
                        publisher_claim: stored_doc.publisher_claim,
                        source_ref: stored_doc.source_ref,
                        catalogue_revision: rev,
                        generation: catalogue.catalogue_revision,
                        retired: entry.retired,
                    })
                }
                Err(e) if conflict(&e) => {
                    tries += 1;
                    pause(&e, d, tries)?;
                    head = self.catalogue(&doc.identity.family, d)?;
                }
                Err(e) => return Err(e),
            }
        }
    }
    fn publication_catalogue(mut c: Catalogue, doc: &Document) -> Result<(Catalogue, bool)> {
        if let Some(e) = c
            .versions
            .iter()
            .find(|e| e.identity.version == doc.identity.version)
        {
            if e.identity != doc.identity {
                return Err(Error::ImmutableConflict);
            }
            return Ok((c, false));
        }
        if c.versions.len() == MAX_VERSIONS {
            return Err(Error::CatalogueFull);
        }
        c.catalogue_revision = c
            .catalogue_revision
            .checked_add(1)
            .ok_or(Error::CatalogueFull)?;
        c.versions.push(CatalogueEntry {
            identity: doc.identity.clone(),
            retired: false,
            reason: None,
            compatibility_refs: vec![],
        });
        c.versions.sort_by_key(|e| e.identity.version);
        if serde_json::to_vec(&c)?.len() > MAX_CATALOGUE {
            return Err(Error::CatalogueFull);
        }
        Ok((c, true))
    }
    pub fn retire(
        &mut self,
        identity: &Identity,
        expected: u64,
        reason: &str,
        op: &str,
        policy: &PublicationPolicy,
        d: Deadline,
    ) -> Result<CatalogueHead> {
        identity.validate()?;
        policy.validate()?;
        if reason.is_empty() {
            return Err(Error::Invalid("reason"));
        }
        if reason.len() > 4096 {
            return Err(Error::Invalid("retirement reason"));
        }
        let retire_op = operation(op, "retire")?;
        let mut head = self.catalogue(&identity.family, d)?;
        if head.revision != expected {
            if let Some(entry) = head
                .catalogue
                .versions
                .iter()
                .find(|e| e.identity.version == identity.version)
            {
                if &entry.identity == identity
                    && entry.retired
                    && entry.reason.as_deref() == Some(reason)
                {
                    return Ok(head);
                }
            }
            return Err(Error::CatalogueConflict {
                expected,
                actual: head.revision,
            });
        }
        let e = head
            .catalogue
            .versions
            .iter_mut()
            .find(|e| e.identity.version == identity.version)
            .ok_or(Error::DocumentUnavailable)?;
        if &e.identity != identity {
            return Err(Error::DigestMismatch);
        }
        if e.retired {
            if e.reason.as_deref() == Some(reason) {
                return Ok(head);
            }
            return Err(Error::ImmutableConflict);
        }
        e.retired = true;
        e.reason = Some(reason.into());
        head.catalogue.catalogue_revision = head
            .catalogue
            .catalogue_revision
            .checked_add(1)
            .ok_or(Error::CatalogueFull)?;
        let bytes = serde_json::to_vec(&head.catalogue)?;
        if bytes.len() > MAX_CATALOGUE {
            return Err(Error::CatalogueFull);
        }
        let cat_key = catalogue_key(&identity.family)?;
        let mut tries = 0;
        loop {
            budget(d)?;
            match self.store.cas(&cat_key, expected, &bytes, &retire_op, d) {
                Ok(rev) => {
                    head.revision = rev;
                    return Ok(head);
                }
                Err(e)
                    if matches!(
                        &e,
                        Error::Store(membus::client::Error::Refused(r)) if r.code == 19
                    ) =>
                {
                    tries += 1;
                    pause(&e, d, tries)?;
                }
                Err(e) if conflict(&e) => {
                    let actual_head = self.catalogue(&identity.family, d)?;
                    if let Some(entry) = actual_head
                        .catalogue
                        .versions
                        .iter()
                        .find(|e| e.identity.version == identity.version)
                    {
                        if &entry.identity == identity
                            && entry.retired
                            && entry.reason.as_deref() == Some(reason)
                        {
                            return Ok(actual_head);
                        }
                    }
                    return Err(Error::CatalogueConflict {
                        expected,
                        actual: actual_head.revision,
                    });
                }
                Err(e) => return Err(e),
            }
        }
    }
    /// Candidates only; compatible labels do not authorize decoding or implementation claims.
    pub fn compatible_range(
        &mut self,
        family: &str,
        major: u32,
        min: u32,
        max: u32,
        d: Deadline,
    ) -> Result<Vec<Document>> {
        if min > max {
            return Err(Error::Invalid("range"));
        }
        let head = self.catalogue(family, d)?;
        let eligible: Vec<_> = head
            .catalogue
            .versions
            .iter()
            .filter(|e| {
                !e.retired
                    && e.identity.version.major == major
                    && (min..=max).contains(&e.identity.version.minor)
            })
            .collect();
        let keys: Vec<_> = eligible
            .iter()
            .map(|e| document_key(family, e.identity.version))
            .collect::<Result<_>>()?;
        if keys.is_empty() {
            return Ok(vec![]);
        }
        let values = self.store.get_many(&keys, d)?;
        if values.len() != keys.len() {
            return Err(Error::Invalid("get_many association"));
        }
        let mut out = vec![];
        for (e, v) in eligible.into_iter().zip(values) {
            let v = v.ok_or(Error::DocumentUnavailable)?;
            if v.bytes.len() > MAX_STORED_DOCUMENT {
                return Err(Error::DocumentTooLarge);
            }
            let document: Document = serde_json::from_slice(&v.bytes)?;
            document.validate()?;
            if document.identity != e.identity {
                return Err(Error::DigestMismatch);
            }
            out.push(document);
        }
        Ok(out)
    }
    pub fn negotiate_live(
        &mut self,
        bundle: &Bundle,
        local: &[Offer],
        peer: &[Offer],
        requirements: &[Requirement],
        d: Deadline,
    ) -> Result<Negotiated> {
        // Validate original sets before filtering; malformed offers cannot disappear through discovery.
        validate_negotiation_inputs(local, peer, requirements)?;
        let mut eligible = BTreeSet::new();
        let mut retired = BTreeSet::new();
        let mut catalogued: BTreeMap<(String, Version), Identity> = BTreeMap::new();
        for r in requirements {
            let h = self.catalogue(&r.family, d)?;
            for e in h.catalogue.versions {
                catalogued.insert(
                    (e.identity.family.clone(), e.identity.version),
                    e.identity.clone(),
                );
                if e.retired {
                    retired.insert(e.identity);
                } else {
                    eligible.insert(e.identity);
                }
            }
            for offer in local.iter().chain(peer.iter()) {
                if offer.identity.family == r.family
                    && offer.identity.version.major == r.major
                    && (r.min_minor..=r.max_minor).contains(&offer.identity.version.minor)
                {
                    if let Some(live_id) =
                        catalogued.get(&(offer.identity.family.clone(), offer.identity.version))
                    {
                        if live_id != &offer.identity {
                            return Err(Error::DigestMismatch);
                        }
                    }
                }
            }
        }
        let filter = |offers: &[Offer]| {
            offers
                .iter()
                .filter(|o| eligible.contains(&o.identity))
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut out = match negotiate(bundle, &filter(local), &filter(peer), requirements) {
            Ok(out) => out,
            Err(
                err @ (Error::UnsupportedProtocol { .. } | Error::RequiredAbsent { .. }),
            ) => {
                let family = match &err {
                    Error::UnsupportedProtocol { family, .. }
                    | Error::RequiredAbsent { family, .. } => family.as_str(),
                    _ => unreachable!(),
                };
                if let Some(req) = requirements.iter().find(|r| r.family == family) {
                    let retired_match = local.iter().any(|a| {
                        a.identity.family == req.family
                            && a.identity.version.major == req.major
                            && (req.min_minor..=req.max_minor).contains(&a.identity.version.minor)
                            && req.capabilities.is_subset(&a.capabilities)
                            && retired.contains(&a.identity)
                            && peer.iter().any(|b| {
                                b.identity == a.identity
                                    && req.capabilities.is_subset(&b.capabilities)
                            })
                    });
                    if retired_match {
                        return Err(Error::Retired);
                    }
                }
                if let Error::UnsupportedProtocol { family, .. } = err {
                    return Err(Error::UnsupportedProtocol {
                        offered: local
                            .iter()
                            .filter(|o| o.identity.family == family)
                            .map(|o| o.identity.clone())
                            .collect(),
                        peer: peer
                            .iter()
                            .filter(|o| o.identity.family == family)
                            .map(|o| o.identity.clone())
                            .collect(),
                        family,
                    });
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        for s in &mut out.selected {
            s.freshness = "live_catalogue".into();
            s.retirement_status = "active".into();
        }
        Ok(out)
    }
}

pub fn store_error(e: membus::client::Error) -> Error {
    if matches!(&e,membus::client::Error::Refused(r) if r.code == 11) {
        Error::RegistryWarming
    } else {
        Error::Store(e)
    }
}
pub(crate) fn committed(v: &CommittedValue) -> Result<()> {
    if v.version == 0 || !matches!(v.ack, Ack::Os | Ack::Flush) {
        return Err(Error::Invalid("committed value"));
    }
    Ok(())
}
