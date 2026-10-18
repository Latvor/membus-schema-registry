# Bounded registry core

The library follows PLAN sections 3–6. The frozen initial release contains the
whole KV specification from membus commit
`aded603186bc98a5c08ce5652915951c2f3c490c`, twelve harness schemas and two router
indexes from harness-capabilities commit
`cefdbacfe36c54091cf6774454be3bea3a81b7d0`. `bundles/manifest.json` gives the
explicit family, exact wire ID, unsigned version, source reference and SHA-256
for every asset. The manifest carries definitions, not binary support claims.
Queued session-host, registry, lease and request-ack definitions are absent.

Bundle files are flat assets beneath the selected bundle directory. Load checks
containment and bounded reads, then retains verified bytes in RAM. Name and wire
ID bounds are 400 UTF-8 bytes; keys are bounded at 1,024 bytes. Document payloads
are at most 1 MiB; catalogues at most 64 KiB and 128 versions per family. This
implementation additionally bounds bundles, offers and requirements to 128
entries. It uses cleared, lockfile-pinned serde/serde_json and SHA-256 crates
rather than a private JSON or cryptography implementation.

Keys hex-encode the little-endian unsigned 32-bit byte length followed by the
family's UTF-8 bytes. Leaves use `document/<encoded-name>/<major>/<minor>` and
catalogues use `catalog/<encoded-name>` in namespace `schema-registry`. Stored
JSON metadata retains the exact identity; opaque document bytes are lowercase
hex, preserving arbitrary binary and whitespace bytes. These are internal
library records, not a replacement carrier handshake. A definition's digest is
computed over document bytes alone. All library mutations request flush.

`CatalogueHead.revision` is the committed KV revision used for CAS and CLI
`--expected-catalog`. `Catalogue.catalogue_revision` is its separate monotonically
increasing per-family generation. An initially stale expected KV revision
refuses. Publication races after the initial precondition re-read and merge the same intent;
committed conflict and pending reservation remain distinct. Pending reservations
use bounded jitter inside the original deadline. Retirement performs one CAS and returns conflicts or pending reservations to its caller. A duplicate leaf with identical
identity and bytes succeeds without replacing its original attributed metadata.

Publication requires the operator's explicit release-pinned nonexpiring
namespace assertion, carrying the bundled KV-definition digest. This is an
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
so reconnect cannot retain an unverified remote cache entry.

# CLI

All commands emit JSON with `protocol: membus.schema-registry/1`. Exit zero means
the requested bounded operation returned successfully; exit one carries a named
error. `--bundle DIR` selects release assets explicitly. Online commands require
an explicit `--pipe NAME` or `--tcp IP:PORT`; no installed endpoint is guessed.
`--timeout-ms` is bounded to 1–60,000 and defaults to 5,000. TCP is only a client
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

The typed Rust interfaces are the authoritative supported API. Harness/request
carrier owners still supply tested offers, fixed bootstrap decoding and actual
receiving/dispatch integration. This core installs no daemon, migrates no existing
caller and deletes no active implementation.

Stored documents share one finite bound: twice the 1 MiB payload plus 64 KiB for the maximum JSON-escaped metadata and fixed fields. Publication checks that bound before mutation; all stored readers apply it. Absence results contain family plus optional capability (null means the family itself); required-capability refusals retain both names. Known unsent adapter rejections release fresh intent; a later local failure or server refusal never clears earlier uncertain intent.

The scoped absence representation replaces source candidate `b894810`'s string
array with objects, and the Rust required-absence variant now carries both family
and capability. Old string decoders are not established compatible. Consumers
must receive and validate the corrected library/result representation explicitly.
