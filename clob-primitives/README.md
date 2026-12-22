# clob-primitives

[![Build Status](https://github.com/DuanTranHuy/clob-core/actions/workflows/ci.yml/badge.svg)](https://github.com/DuanTranHuy/clob-core/actions)
[![crates.io](https://img.shields.io/crates/v/clob-primitives.svg)](https://crates.io/crates/clob-primitives)
[![Documentation](https://docs.rs/clob-primitives/badge.svg)](https://docs.rs/clob-primitives)

This crate holds the types that [`clob-engine-core`](https://crates.io/crates/clob-engine-core)
shares with other code: assets, markets, and settlement batches. A settlement batch sums up many
trades into one change per account and asset.

Use it in any code that reads the engine's batches, such as a settlement service or a blockchain
runtime. It has no blockchain code of its own. If you only want the matching engine, start with
`clob-engine-core`.

## [Change log](https://github.com/DuanTranHuy/clob-core/blob/main/clob-primitives/CHANGELOG.md)

## Features

- **Assets:** one main coin, and as many tokens as you like, each with its own number.
- **Markets:** price and amount steps, fees, price limits, and order limits.
- **Settlement batches:** who gains, who pays, and which withdrawals to pay out.
- **Batch check:** `check_shape` finds a batch that creates or loses money, or that pays the same
  withdrawal twice.
- **Safe balances:** `apply_delta` returns `None` instead of going below zero or overflowing.
- **`no_std`:** works without the standard library, for example in WebAssembly.
- No `unsafe` code, no threads, and no async.

## Usage

Add this to your `Cargo.toml`:

```toml
[dependencies]
clob-primitives = "0.1"
```

Then check each batch before you change any balance. An account can be any type; here it is a
number:

```rust
use clob_primitives::{apply_delta, check_shape, AssetKind, Batch};
use std::collections::BTreeMap;

type Balances = BTreeMap<(u64, AssetKind), u128>;

/// The balances after `batch`, or `None` if the batch is bad.
fn settle(balances: &Balances, batch: &Batch<u64>) -> Option<Balances> {
    check_shape(batch).ok()?;

    let mut after = balances.clone();
    for delta in &batch.deltas {
        let balance = after.entry((delta.account, delta.asset)).or_default();
        *balance = apply_delta(*balance, delta.amount)?;
    }
    // Next, pay out `batch.withdrawals`.
    Some(after)
}
```

## What is inside

| | Items |
| --- | --- |
| Assets and markets | `AssetKind`, `MarketConfig`, `MarketId` |
| Settlement | `Batch`, `Delta`, `WithdrawAnswer` |
| Checks | `check_shape`, `BatchShapeError`, `apply_delta` |
| Numbers and hashes | `Epoch`, `BatchId`, `Seq`, `WithdrawId`, `Root` |

Each one is explained in the [documentation](https://docs.rs/clob-primitives).

## Flags

- `std`: Uses the standard library (enabled by default). Turn it off for `no_std` builds.

## Before you use it for real money

- **Check more than the shape.** `check_shape` looks only at the batch itself. Your code must also
  check who sent it, that it is the next one (`epoch` and `batch_id`), and that somebody asked for
  each withdrawal.
- **Apply a whole batch or none of it.** If one change fails, drop them all.
- **Use the same version on both sides.** The types travel as bytes (in the SCALE format), so the
  sender and the reader must agree on their layout.

## License

Licensed under the [Apache License, Version 2.0](https://github.com/DuanTranHuy/clob-core/blob/main/LICENSE).

Test line for the release workflow.
