# clob-engine-core

[![Build Status](https://github.com/DuanTranHuy/clob-core/actions/workflows/ci.yml/badge.svg)](https://github.com/DuanTranHuy/clob-core/actions)
[![crates.io](https://img.shields.io/crates/v/clob-engine-core.svg)](https://crates.io/crates/clob-engine-core)
[![Documentation](https://docs.rs/clob-engine-core/badge.svg)](https://docs.rs/clob-engine-core)

This crate is the matcher of a spot exchange. It keeps the order books and the stop orders, and
holds the money that they lock. You send it orders with the money that pays for them. It tells
you what traded, and gives back the money that no order needs.

It does no I/O and reads no clock, so replaying the same records gives the same result. You bring
the accounts, the storage, the network, and the signature checks. For the accounts there is
[`clob-ledger-core`](https://github.com/DuanTranHuy/clob-core/tree/main/clob-ledger-core), which
is not released yet.

## [Change log](https://github.com/DuanTranHuy/clob-core/blob/main/clob-engine-core/CHANGELOG.md)

## Features

- **Orders:** limit, market, and stop orders. Good-till-cancelled, immediate-or-cancel,
  fill-or-kill, and post-only.
- **Cancel and amend:** cancel one order or all of them, or change the price or amount.
- **Money:** an order brings the money it needs. What it does not lock or spend goes back in the
  same record.
- **Markets:** as many as you like, each with its own fees, price limits, and order limits.
- **Safety:** no trading with yourself, no message applied twice, and an emergency freeze.
- **Recovery:** save a snapshot, or replay your records to get the same state back.
- **Settlement:** adds up many trades into small batches for a blockchain.
- **Speed:** about 1 million limit orders per second in the `matching` benchmark, on one core
  of an Apple M2 Pro. That is the matcher alone, without accounts.
- No `unsafe` code, no threads, and no async.

## Usage

Add both crates to your project:

```sh
cargo add clob-engine-core clob-primitives
```

Then send the matcher numbered records:

```rust
use clob_engine_core::{Matcher, MatcherError, MatcherInput, MatcherRecord, Output, Return};

fn send(
    matcher: &mut Matcher,
    input: MatcherInput,
    now_ms: u64,
) -> Result<Vec<Return>, MatcherError> {
    let record = MatcherRecord { seq: matcher.last_seq() + 1, timestamp: now_ms, input };
    let applied = matcher.apply(&record)?;

    for output in applied.outputs {
        match output {
            Output::Fill(fill) => println!("traded {} at {}", fill.qty_lots, fill.price_ticks),
            Output::OrderRejected { reason, .. } => println!("rejected: {reason:?}"),
            _ => {}
        }
    }
    // Money to give back to its accounts.
    Ok(applied.returns)
}
```

The [documentation](https://docs.rs/clob-engine-core) has an example that opens a market and makes
a trade. For a full program with accounts, see
[`first_trade.rs`](https://github.com/DuanTranHuy/clob-core/blob/main/clob-ledger-core/examples/first_trade.rs)
in the repository:

```sh
cargo run -p clob-ledger-core --example first_trade
```

## What you can send

| | Inputs |
| --- | --- |
| Messages from a ledger | `Place`, `PlaceStop`, `Amend`, `Cancel`, `CancelAll`, `ReleaseFor` |
| Running the exchange | `MarketCreated`, `MarketUpdated`, `ModeChanged`, `FeeAccountSet`, `Unfrozen` |
| Your own code | `RunTriggeredStop`, `Advance` |

Each one is explained in the documentation, under
[`Message`](https://docs.rs/clob-engine-core/latest/clob_engine_core/enum.Message.html) and
[`MatcherInput`](https://docs.rs/clob-engine-core/latest/clob_engine_core/enum.MatcherInput.html).

## Before you use it for real money

- **Check every order before you send it.** The matcher does not look at signatures, nonces, or
  expiry times.
- **Take the money off the account first.** The matcher believes that the money you attach is
  there. `lock::order_funds` and `lock::stop_lock` say how much an order needs.
- **Give every return back to its account,** also after a rejected order.
- **Save each record to disk before you apply it,** and wait for the disk to confirm (`fsync`).
  Otherwise a crash can lose trades.
- **Stop if `apply` returns an `Err`.** A rejected order is normal and is not an `Err`.

The [documentation](https://docs.rs/clob-engine-core) covers restarts and settlement.

## License

Licensed under the [Apache License, Version 2.0](https://github.com/DuanTranHuy/clob-core/blob/main/LICENSE).
