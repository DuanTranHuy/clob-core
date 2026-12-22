# clob-core

[![Build Status](https://github.com/DuanTranHuy/clob-core/actions/workflows/ci.yml/badge.svg)](https://github.com/DuanTranHuy/clob-core/actions)
[![crates.io](https://img.shields.io/crates/v/clob-engine-core.svg)](https://crates.io/crates/clob-engine-core)
[![Documentation](https://docs.rs/clob-engine-core/badge.svg)](https://docs.rs/clob-engine-core)

The matching engine of a spot exchange, in Rust. You send it orders, deposits, and cancels.
It keeps the order book and the balances, and tells you what traded.

| Crate | What it is |
| --- | --- |
| [`clob-engine-core`](clob-engine-core) | The engine. **Start here** for features and usage. |
| [`clob-primitives`](clob-primitives) | Shared market, asset, and settlement batch types. |

## Try it

```sh
git clone https://github.com/DuanTranHuy/clob-core
cd clob-core
cargo run -p clob-engine-core --example first_trade
```

## Develop

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --release
cargo bench -p clob-engine-core --bench matching
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
