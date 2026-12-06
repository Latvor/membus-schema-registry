# Bounded registry core

The supported Rust interfaces live in `src/lib.rs` (definitions, bundle loading
and local negotiation), `src/registry.rs` (store operations and live catalogue
selection), and `src/sdk.rs` (the shared resident-client adapter). `src/main.rs`
maps the explicit CLI commands to those interfaces. The library and CLI do not
load documentation as executable policy or create a registry service.

`CONTRACT-PINS.json` records exact Git-blob provenance for the built source,
dependency declarations and bundled manifest. It is a documentation index, not
a runtime handshake definition, capability offer, acceptance record or store
publication. Its `protocol` names the existing library/CLI result envelope
`membus.schema-registry/1`, with major 1 and minor 0; it does not introduce a
second negotiation protocol. `Cargo.toml` and `Cargo.lock` pin the shared membus
SDK to `767e078aebf2f584e464c6e87bf296267125e3cc`. That dependency identity alone
does not qualify a running resident, its retention policy or its installation.

The frozen release bundle contains the
whole KV specification, definition version 1.1 of `membus.kv/1`, from membus
commit `2ff1d9fc42ad60b0f3449e4f45fa2288e06c019c` (`docs/KV1.md`); version 1.1
restates the same version 1.0 wire framing with its additive, negotiated
features. The original twelve harness schemas and two router
indexes come from harness-capabilities commit
`cefdbacfe36c54091cf6774454be3bea3a81b7d0`. `bundles/manifest.json` gives the
explicit family, exact wire ID, unsigned version, source reference and SHA-256
for every asset. The manifest carries definitions, not binary support claims.
Session-host, agent-registry, lease and request-ack definitions are absent from
this bundle. Callers can supply their own exact definitions through
`Bundle::from_documents`; their presence never expands a binary's decoder set.

The configuration definition also includes an additive version 1.1, with the
same `oulipoly.integration-config/v1` wire ID, from harness-capabilities commit
`296682e3305f1e2a70e4e9487984c03225b72199`. Its exact owner-authored bytes in
`configuration.schema.json` mark that obsolete configuration document deprecated
and name the built operation-specific `Codec::request` interface. Version 1.0
remains byte-identical in `configuration-v1.0.schema.json`, with its original
digest and source reference. A peer offering only that historical identity can
still resolve or negotiate it; a requirement whose minimum minor is 1 refuses
that older-only offer. The newer definition requires matching caller offers.
Neither the annotation nor loading its document establishes implementation
support or live catalogue retirement. Offline results retain retirement status
`unknown`; live catalogue retirement remains an explicit store operation.

Configuration definition version 2.1 preserves the `oulipoly.integration-config/v2`
wire ID and imports the owner's built semantic checks from harness-capabilities
commit `73959a6b778b80e3e4c64e6fb8fdb37d62af2a0a`. Its description embeds the
reference, base-pool, compatibility, negotiated-version and wrapper-cycle
requirements; the JSON structural constraints remain unchanged. The original
version 2.0 bytes remain in `configuration-v2.0.schema.json` with their original
digest and source reference. Both exact identities remain independently
resolvable. Negotiating 2.1 requires matching offers; an older-only peer cannot
satisfy a minimum minor of 1. This definition refresh adds no semantic validator
or caller decoder and does not make a support offer on its behalf.

`Bundle::load` reads only the selected directory's `manifest.json` and its
listed assets. It does not read `CONTRACT-PINS.json`, whose original-manifest
entry remains historical provenance. The manifest's 17 exact
identities and source references describe frozen definition bytes, including
historical comments and references embedded by their original owners. Those
references do not govern this library. Changing even such a comment changes a
document's digest; updating an upstream definition requires an explicitly
received identity rather than editing an existing bundled version in place.
The repository's `.gitattributes` preserves bundle bytes across checkouts.

Bundle files are flat assets beneath the selected bundle directory. Load checks
containment and bounded reads, then retains verified bytes in RAM. Name and wire
ID bounds are 400 UTF-8 bytes; keys are bounded at 1,024 bytes. Document payloads
are at most 1 MiB; catalogues at most 64 KiB and 128 versions per family. This
implementation additionally bounds bundles, offers and requirements to 128
entries. A bundle's `manifest.json` is read through its own 1 MiB bound
(`MAX_MANIFEST`), not the catalogue bound, so 128 entries at the metadata maxima
load. It uses cleared, lockfile-pinned serde/serde_json and SHA-256 crates
rather than a private JSON or cryptography implementation.

`Identity` contains `family`, exact `wire_id`, `version: {major, minor}` (unsigned
32-bit components), and lowercase 64-character `sha256`. The digest covers exact
document bytes, including whitespace. A family is supplied explicitly; it is not
derived by stripping a suffix from the wire ID. JSON schema `$id` values and
binary wire IDs retain their original spelling.

`negotiate` compares caller-supplied `Offer` sets against `Requirement` values.
It selects the highest common exact identity in the requested major/minor range
that has every required capability in both offers. Selected capabilities are
the intersection, and the frame bound is the smaller offered value. Conflicting
identities for the same eligible family/version refuse with `digest_mismatch`.
A missing required family or disjoint version sets return `unsupported_protocol`;
a missing required capability returns `required_absent` with family and
capability. Optional absences are `{family, capability}` objects; null capability
denotes the whole family. There is no implicit major downgrade or inference of
one protocol's requirements from another protocol's payload.

`SelectedContext::validate_dispatch` compares the complete selected identity
with the caller's expected identity. The struct is publicly constructible: this
comparison does not authenticate a peer, prove decoder support or enforce
downstream dispatch. The carrier owns bootstrap parsing, tested offers, required
protocol relationships and preservation of the selected context at actual use.

Keys hex-encode the little-endian unsigned 32-bit byte length followed by the
family's UTF-8 bytes. Leaves use `document/<encoded-name>/<major>/<minor>` and
catalogues use `catalog/<encoded-name>` in namespace `schema-registry`. Stored
JSON metadata retains the exact identity; opaque document bytes are lowercase
hex, preserving arbitrary binary and whitespace bytes. These are internal
library records, not a replacement carrier handshake. A definition's digest is
computed over document bytes alone. `Registry<S>` delegates storage to `Store`;
the trait does not implement or verify a resident. `SdkStore` uses the shared
client for committed reads (checking nonzero revision and OS/flush ack) and
requests flush for every CAS. A custom `Store` supplies its own storage semantics.

`CatalogueHead.revision` is the committed KV revision used for CAS and CLI
`--expected-catalog`. `Catalogue.catalogue_revision` is its separate monotonically
increasing per-family generation. An initially stale expected KV revision
refuses. Publication races after the initial precondition re-read and merge the same intent;
committed conflict and pending reservation remain distinct. Pending reservations
use bounded jitter inside the original deadline. Retirement performs one CAS and returns conflicts or pending reservations to its caller. A duplicate leaf with identical
identity and bytes succeeds without replacing its original attributed metadata.

Publication requires the operator's explicit release-pinned nonexpiring
namespace assertion, carrying the bundled KV-definition digest (the SHA-256 of
`bundles/kv1.md`, the manifest's `membus.kv` entry). This is an
assertion, not discovery of store retention policy or verification of a running
binary. Lifecycle-enabled stores with unknown retention policy refuse. No
retention-policy capability has been invented. Same-user direct KV writers can
still modify/remove records: immutability is a cooperative library convention,
not authentication or store ACL enforcement.

`SdkStore` holds an uncertain SDK `Attempt`. A different mutation cannot replace
it. Explicit reconnect must connect to the **same store endpoint and authority**;
`replace_client` cannot verify a caller-supplied client's endpoint. The caller
then uses `retry_pending` on the original attempt; SDK epoch and horizon checks
remain active. It is not safe to construct a new attempt to reset an uncertain
operation's retry horizon. If an attempt is lost or no longer retryable, reconcile
its deterministic key and original intent before deciding on any new operation.
The CLI returns uncertainty and stops; it provides no automatic reconnect or
cross-invocation replay. Caller operation IDs must be unique to their immutable
intent and retained by that caller.

A server refusal after an earlier uncertain send refuses that retry, without
necessarily settling the earlier send. The adapter retains the original attempt
and reports continuing uncertainty with the refusal as its cause. Local epoch,
horizon and deadline failures also retain earlier uncertain intent. Successful
same-attempt completion settles it; a fresh definitive refusal can release fresh
intent. An unresolved adapter may remain unable to mutate after retry becomes
impossible. The caller must preserve intent and establish its outcome under the
operation's actual semantics before deciding another operation; an absent read
alone does not prove that an earlier in-flight send cannot later commit.

Exact resolution can recover a verified unlisted leaf and reports retirement
unknown. Compatible discovery excludes retired entries and verifies each leaf;
a missing or mismatching leaf refuses. Range candidates are not proof of semantic
compatibility. Live negotiation requires loaded local definitions and active
catalogue identities, keeping local and peer implementation declarations
separate. It does not download unknown definitions, execute schemas, generate
code, or amend KV's fixed bootstrap or refusal list. No remote RAM cache is kept,
so reconnect cannot retain an unverified remote cache entry. Catalogue reads
observe state during the call; selection is not an atomic reservation against
a later retirement or a global revocation guarantee.

# CLI

All commands emit JSON with `protocol: membus.schema-registry/1`. Exit zero means
the requested bounded operation returned successfully; exit one carries a named
error. `--bundle DIR` selects release assets explicitly. Online commands require
an explicit `--pipe NAME` or `--tcp IP:PORT`; no installed endpoint is guessed.
Online `--timeout-ms` is bounded to 1–60,000 and defaults to 5,000. TCP is only a client
option; qualification uses owned local named pipes.

- `schema resolve --bundle DIR --id FAMILY --version M.m [--digest HEX]`
  first returns a verified bundle entry; unknown entries require the selected
  store. Add `--require-live-catalogue` to include actual catalogue retirement
  state even for bundled bytes. Explicit historical resolution retains retired
  documents.
- `schema negotiate --bundle DIR --local FILE --peer FILE --required FILE`
  reads JSON arrays of library `Offer` and `Requirement` values. Each offer has
  `identity`, `capabilities` and `max_frame`. Each requirement names `family`,
  `major`, `min_minor`, `max_minor`, `required`, required `capabilities`, and
  optional `optional_capabilities`. Add `--require-live-catalogue` and an endpoint
  to check retirement. No per-handshake subprocess belongs in resident callers;
  link the library there.
- `schema publish --id FAMILY --wire-id EXACT --version M.m --document FILE
  --content-kind KIND --publisher-claim TEXT --source-ref REF
  --expected-catalog REV --operation-id ID --kv-nonexpiring-definition HEX`
  also requires an endpoint. The document digest is computed from exact bytes.
- `schema compatible --id FAMILY --major M --min-minor A --max-minor B`
  requires an endpoint and returns eligible verified candidates.
- `schema retire --id FAMILY --wire-id EXACT --version M.m --digest HEX
  --expected-catalog REV --reason TEXT --operation-id ID
  --kv-nonexpiring-definition HEX` requires an endpoint and changes catalogue
  state only.
- `schema verify-structure --records FILE [--system SYSTEM_JSON]` is offline.
  FILE holds a JSON array of stored records, or `{"records": [...]}`; only each
  record's `id` and `relations` (`relation`, `target`, optional `metadata`) are
  read. A structural predicate (`has-part`, plus any a selected domain declares
  under `relation_vocabulary.inverses`) is stored once, parent -> child. Its
  inverse label (`part-of`) may appear only as `metadata.inverse`. The report
  refuses a stored inverse label, a mismatched `metadata.inverse`, a self-part,
  a duplicate structural edge, any stored child -> parent edge (a two-node
  strongly connected component) and any larger cycle through a structural edge.
  It lists every component of two or more nodes over all relations, so two runs
  show whether a change adds a component. With `--system`, the pinned domain
  editions are verified and every stored predicate must be declared by one.
- `schema check-edition --current SYSTEM_JSON --proposed SYSTEM_JSON
  [--require-predicates P1,P2]` is offline. It reads both workspace selections,
  resolves each domain pin relative to its `system.json` and verifies its
  SHA-256. The proposal is refused when it drops a domain, lowers or rewrites an
  edition version, leaves a `requires_domains` entry unselected, removes a
  predicate, declares a structural inverse label as a predicate, removes a
  schema binding, binds a digest that is not the canonical encoding of the
  selected schema (sorted keys, two-space indent, trailing newline), or re-binds
  a kind to a schema that may reject a record the old schema accepted. Only
  `domains`, `schema_bindings`, `catalogues`, `selection_account` and the
  non-decreasing `core_version` and `app_version` may change.

Both governance commands print a report with `ok` and sorted `violations`
(`code`, `subject`, `detail`) and exit 2 when `ok` is false.

The typed Rust interfaces are the authoritative supported API. Harness/request
carrier owners still supply tested offers, fixed bootstrap decoding and actual
receiving/dispatch integration. This core installs no daemon, migrates no existing
caller and deletes no active implementation.

The `membus-request` source caller pins registry commit
`ecd6ae7fe4c85c268742e948f6625ac89b7eb5d0`. Its `src/handshake.rs` builds its
own request/ack/handshake definition bundle, calls the shared negotiator and
validates the selected request-ack identity. Its detailed `negotiate` result
retains provenance and scoped absences; `select` projects that result into the
carrier's existing optional `Selected` header. This is a source integration
relationship, not evidence that a continuing installed consumer has adopted it.
The bundled harness/router documents likewise establish available bytes, not
adoption of this API by those implementations.

Stored documents share one finite bound: twice the 1 MiB payload plus 64 KiB for the maximum JSON-escaped metadata and fixed fields. Publication checks that bound before mutation; all stored readers apply it. Absence results contain family plus optional capability (null means the family itself); required-capability refusals retain both names. Known unsent adapter rejections release fresh intent; a later local failure or server refusal never clears earlier uncertain intent.

The scoped absence representation replaces source candidate `b894810`'s string
array with objects, and the Rust required-absence variant now carries both family
and capability. Old string decoders are not established compatible. Consumers
must receive and validate the corrected library/result representation explicitly.
