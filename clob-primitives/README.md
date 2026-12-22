# clob-primitives

[![crates.io](https://img.shields.io/crates/v/clob-primitives.svg)](https://crates.io/crates/clob-primitives)
[![Documentation](https://docs.rs/clob-primitives/badge.svg)](https://docs.rs/clob-primitives)

Shared types for [`clob-engine-core`](https://crates.io/crates/clob-engine-core): assets, markets,
and settlement batches. It also has two small helpers: `check_shape` checks that a batch is well
formed, and `apply_delta` changes a balance without overflow.

Use it in any code that reads the engine's batches, such as a settlement service or a blockchain
runtime. The crate has no blockchain code of its own.

If you only want the matching engine, start with `clob-engine-core`.

## [Change log](https://github.com/DuanTranHuy/clob-core/blob/main/clob-primitives/CHANGELOG.md)

## Usage

Add this to your `Cargo.toml`:

```toml
[dependencies]
clob-primitives = "0.1"
```

## Flags

- `std`: Uses the standard library (enabled by default). Turn it off for `no_std` builds.

## License

Licensed under the [Apache License, Version 2.0](https://github.com/DuanTranHuy/clob-core/blob/main/LICENSE).
