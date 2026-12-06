# membus-schema-registry

> [!IMPORTANT]
> **Archived:** Standalone `membus-schema-registry` is archived. Offline schema negotiation is self-contained in consumers, and online collection cataloging is handled by `membus` v2 `CollectionCatalog` (`CF_META`). The `bundles/` schema assets are preserved in place for historical and consumer reference.

Immutable schema and protocol documents plus negotiation library and CLI over membus keys

Rust library and `schema` CLI for bounded document storage and exact-identity
negotiation. Usage and boundaries describes the built
interfaces and their source provenance. There is no resident registry process.

`Bundle::load` verifies a release manifest and exact SHA-256 document bytes once.
`negotiate` selects the highest common exact family/wire-ID/version/digest within
the requested major and minor range. Required capabilities must be implemented
by both offers; missing optional capabilities are returned as absent. Loading a
document never advertises implementation support. `SelectedContext` retains the
complete identity after carrier headers are removed. Carrier bootstrap parsing
and decoder dispatch remain with the caller.

Known loaded triples negotiate entirely in RAM, including during store outage.
Default results report `freshness: bundle` and `retirement_status: unknown`.
`Registry::negotiate_live` explicitly checks catalogue state; unavailable or
warming storage refuses that mode. There is no background revocation polling.

`Registry` publishes immutable leaves, reconciles leaf-before-catalogue
interruption, maintains a bounded catalogue by flush CAS, resolves exact leaves,
lists compatible candidates, and retires catalogue entries without deleting
documents. The adapter uses the shared membus SDK pinned in Cargo.lock; it
contains no private KV framing or store implementation. The request library has
a pinned source caller of the negotiator; carrier integration, dependency
delivery and installed adoption have separate evidence requirements.

See usage and boundaries. Build with
`cargo build --offline --locked`; run ordinary controls with
`cargo test --offline --locked`. Dependencies must already be available locally.
Native fixture qualification is explicit:

```powershell
$env:SCHEMA_TEST_MEMBUS = '<frozen shared-SDK resident executable>'
$env:SCHEMA_TEST_ROOT = '<owned qualification scratch directory>'
cargo test --offline --locked --test native -- --ignored --nocapture
```

That test starts and reaps only its own unique named-pipe resident on fresh state.
It exercises conflicting and concurrent publication, lost-reply retry,
stop/restart reconciliation, retirement and negotiation with the server stopped.
Run it under the existing finite process-ownership runner and resource queue.
Temporary fixture state and raw output belong in ignored `var/` or the supplied
qualification scratch directory. No installed endpoint or default is changed.

Architecture, contracts, and module relationships for this repository are maintained natively in Membus (`repo-membus-schema-registry`).
