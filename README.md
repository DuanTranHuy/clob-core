# clob-core

A deterministic central limit order book (CLOB) core in Rust: price-time matching with
order controls, agent keys, amends, and stop orders, plus settlement batch building and
snapshot encoding. It does no I/O, reads no clock, and uses no randomness, so the caller
owns storage, networking, signatures, and the chain.

| Crate | What it is |
| --- | --- |
| [`clob-primitives`](clob-primitives/README.md) | Wire types (markets, assets, settlement batches) and pure batch validation. `no_std` without its `std` feature. |
| [`clob-engine-core`](clob-engine-core/README.md) | The matching engine, the settlement batch builder, and snapshot encoding. |

The write-ahead journal that stores records and snapshot files is not part of this
release; it stays internal for now.

## Determinism

`Engine::apply(&Record)` is the only way the state changes. Each record carries its
`seq` and `timestamp`. State lives in ordered maps, amounts are checked integers, and there
are no floats. So the same records applied to the same state give the same outputs and the
same `Engine::state_hash()` (Keccak-256 of the SCALE-encoded state) on any machine, and a
replay of the records rebuilds the state exactly. An `Err` from `apply` is fatal: stop
applying records; a replay reproduces it at the same `seq`.

## Use it

Depend on a release tag:

```toml
[dependencies]
clob-engine-core = { git = "https://github.com/DuanTranHuy/clob-core", tag = "v0.1.1" }
clob-primitives = { git = "https://github.com/DuanTranHuy/clob-core", tag = "v0.1.1" }
```

A runtime that needs `no_std` takes `clob-primitives` with `default-features = false`.

See the crate docs (`cargo doc --open`) for an `Engine::apply` example.

## Develop

The toolchain is pinned in `rust-toolchain.toml`.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --release
cargo doc --workspace --no-deps
cargo bench -p clob-engine-core --bench matching
```

Each crate has a `CHANGELOG.md`.

## License

Apache-2.0. See `LICENSE`.
