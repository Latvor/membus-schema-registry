# membus-schema-registry

Immutable schema and protocol documents plus an offline exact-identity negotiation and governance library and CLI.

Rust library (`schema_registry`) and offline `schema` CLI for exact-identity schema negotiation and governance. Built interfaces and source provenance are in `src/` and `docs/CONTRACT-PINS.json`. There is no resident registry process and no store dependency.

`Bundle::load` verifies a release manifest and exact SHA-256 document bytes once.
`negotiate` selects the highest common exact family/wire-ID/version/digest within
the requested major and minor range. Required capabilities must be implemented
by both offers; missing optional capabilities are returned as absent. Loading a
document never advertises implementation support. `SelectedContext` retains the
complete identity after carrier headers are removed. Carrier bootstrap parsing
and decoder dispatch remain with the caller.

Known loaded triples negotiate entirely in RAM. Results report
`freshness: bundle` and `retirement_status: unknown`; there is no background
revocation polling.

The `schema` CLI offers the offline subcommands `verify-structure`,
`check-edition`, and bundle `negotiate`/`resolve`. The `bundles/` directory holds
the released schema assets.

Build with `cargo build --offline --locked` and run the controls with
`cargo test --offline --locked`. Dependencies must already be available locally.
