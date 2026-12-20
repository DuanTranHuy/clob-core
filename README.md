<p align="center">
  <img src="docs/public/logo.svg" alt="An order book ladder: three ask levels above three bid levels" width="96" height="96">
</p>

<h1 align="center">clob-core</h1>

<p align="center">
  <strong>A deterministic central limit order book core in Rust.</strong><br>
  Matching, settlement batches, and snapshots. No I/O, no clock, no randomness.
</p>

<p align="center">
  <a href="docs/src/content/docs/quickstart.mdx">Quickstart</a> ·
  <a href="docs/src/content/docs">Documentation</a> ·
  <a href="clob-engine-core/README.md">Engine</a> ·
  <a href="clob-engine-core/CHANGELOG.md">Changelog</a>
</p>

A deterministic central limit order book (CLOB) core in Rust: price-time matching with
order controls, agent keys, amends, and stop orders, plus settlement batch building and
snapshot encoding. It does no I/O, reads no clock, and uses no randomness, so the caller
owns storage, networking, signatures, and the chain.

```text
records in order
       |
       v
 Engine::apply ---> outputs (fills, acks, cancels)
       |
       +---> BatchBuilder ---> net settlement batches
       +---> encode_snapshot ---> bytes you store
```

- **Deterministic.** The same records give the same state and the same state hash, on any
  machine.
- **Complete order entry.** Limit and market orders, four times in force, self-trade
  prevention, price bands, amends, stop orders, and agent keys.
- **Fast.** About 1.38 million orders per second on one core of an Apple M2 Pro in the
  `matching` bench; see the engine's README for the method.
- **Small surface.** One call changes the state: `Engine::apply(&Record)`.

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

## Documentation

The docs site is in `docs/`, a [Nimbus](https://nimbus-docs.com/) project. Its pages are
the `.mdx` files under `docs/src/content/docs/`.

```bash
cd docs
npm install
npm run dev      # http://localhost:4321/
npm run build    # the production build; needs Node 24.22 or a newer 24.x
```

CI publishes the site to Cloudflare Workers from `main` once the repository holds the
`CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID` secrets. The repository variable
`DOCS_SITE_URL` names a custom domain; without it the site uses the account's `workers.dev`
address.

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
