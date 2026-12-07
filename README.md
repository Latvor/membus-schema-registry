# membus-schema-registry

> [!IMPORTANT]
> **Status:** The standalone `store` feature (`Registry`, `sdk`, and online `schema` CLI subcommands) is archived; online collection cataloging is handled by `membus` v2 `CollectionCatalog` (`CF_META`). The offline schema-negotiation library (`default-features = false`, exposing `Bundle`, `negotiate`, `SelectedContext`, and `governance`) and offline `schema` CLI subcommands (`verify-structure`, `check-edition`, offline bundle `negotiate`/`resolve`) remain active, with the library pinned by `membus-request` (and transitively by `membus-request` consumers such as `machine-tools/rust/ccmsg` and `model-router`). The `bundles/` schema assets are preserved in place for consumer reference.

Immutable schema and protocol documents plus offline negotiation/governance library and CLI (with archived `store`-gated online registry) over membus keys

Rust library (`schema_registry`) and offline `schema` CLI for exact-identity offline schema negotiation and governance (no store dependency under `--no-default-features`) plus an archived `store`-gated online registry layer. Built interfaces and source
provenance are maintained in `src/`, `docs/CONTRACT-PINS.json`, and native
Membus (`repo-membus-schema-registry`). There is no resident registry process.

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

Build the offline library used by `membus-request` with
`cargo build --offline --locked --no-default-features` (or with default `store`
feature via `cargo build --offline --locked`); run ordinary controls with
`cargo test --offline --locked` and
`cargo test --offline --locked --no-default-features`. Dependencies must
already be available locally. Native fixture qualification is explicit:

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
