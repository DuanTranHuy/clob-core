# clob-primitives

[![crates.io](https://img.shields.io/crates/v/clob-primitives.svg)](https://crates.io/crates/clob-primitives)
[![Documentation](https://docs.rs/clob-primitives/badge.svg)](https://docs.rs/clob-primitives)

The types that [`clob-engine-core`](https://crates.io/crates/clob-engine-core) shares with the
blockchain it settles on: assets, markets, and settlement batches. It also has the checks both
sides run on a batch.

If you only want the matching engine, start with `clob-engine-core`.

## [Change log](https://github.com/DuanTranHuy/clob-core/blob/main/clob-primitives/CHANGELOG.md)

## Usage

Add this to your `Cargo.toml`:

```toml
[dependencies]
clob-primitives = "0.1"
```

## Flags

- `std`: Uses the standard library (enabled by default). Turn it off to use the crate in a
  `no_std` blockchain runtime.

## License

Licensed under the [Apache License, Version 2.0](https://github.com/DuanTranHuy/clob-core/blob/main/LICENSE).
