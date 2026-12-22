# clob-engine-core

[![Build Status](https://github.com/DuanTranHuy/clob-core/actions/workflows/ci.yml/badge.svg)](https://github.com/DuanTranHuy/clob-core/actions)
[![crates.io](https://img.shields.io/crates/v/clob-engine-core.svg)](https://crates.io/crates/clob-engine-core)
[![Documentation](https://docs.rs/clob-engine-core/badge.svg)](https://docs.rs/clob-engine-core)

This crate is the matching engine of a spot exchange. It keeps the order book and the
balances: you send it orders, deposits, and cancels, and it tells you what traded.

It does no I/O and reads no clock, so replaying the same records gives the same result. You bring
the storage, the network, and the signature checks.

## [Change log](https://github.com/DuanTranHuy/clob-core/blob/main/clob-engine-core/CHANGELOG.md)

## Features

- **Orders:** limit, market, and stop orders. Good-till-cancelled, immediate-or-cancel,
  fill-or-kill, and post-only.
- **Cancel and amend:** cancel one order or all of them, or change the price or amount.
- **Balances:** deposits, withdrawals, and fees. An order locks the money it needs.
- **Markets:** as many as you like, each with its own fees, price limits, and order limits.
- **Safety:** no trading with yourself, no replayed orders, and an emergency freeze.
- **Trading keys:** a user can let a second key trade for them, so the wallet does not have to sign
  every order. It can never withdraw.
- **Recovery:** save a snapshot, or replay your records to get the same state back.
- **Settlement:** adds up many trades into small batches for a blockchain.
- **Speed:** about 1.38 million limit orders per second in the `matching` benchmark, on one core
  of an Apple M2 Pro.
- No `unsafe` code, no threads, and no async.

## Usage

Add this to your `Cargo.toml`:

```toml
[dependencies]
clob-engine-core = "0.2"
clob-primitives = "0.1"
```

Then send the engine numbered records:

```rust
use clob_engine_core::{CoreError, Engine, Input, Output, Record};

fn send(engine: &mut Engine, input: Input, now_ms: u64) -> Result<(), CoreError> {
    let record = Record { seq: engine.last_seq() + 1, timestamp: now_ms, input };

    for output in engine.apply(&record)? {
        match output {
            Output::Fill(fill) => println!("traded {} at {}", fill.qty_lots, fill.price_ticks),
            Output::OrderRejected { reason, .. } => println!("rejected: {reason:?}"),
            _ => {}
        }
    }
    Ok(())
}
```

For a full program that opens a market and makes a trade, see
[`examples/first_trade.rs`](https://github.com/DuanTranHuy/clob-core/blob/main/clob-engine-core/examples/first_trade.rs):

```sh
cargo run -p clob-engine-core --example first_trade
```

## What you can send

| | Inputs |
| --- | --- |
| Trading | `PlaceOrder`, `PlaceStop`, `Amend`, `CancelOrder`, `CancelAll` |
| Trading keys | `ApproveAgent`, `RevokeAgent` |
| Money | `Deposited`, `WithdrawRequested`, `Withdrawn`, `WithdrawFailed` |
| Running the exchange | `MarketCreated`, `MarketUpdated`, `TreasurySet`, `FeeAccountSet`, `ModeChanged`, `EmergencyWithdrawn`, `Unfrozen` |
| Your own code | `RunTriggeredStop`, `ChainBlock`, `BatchSettled`, `WithdrawRejected` |

Each one is explained in the [documentation](https://docs.rs/clob-engine-core/latest/clob_engine_core/enum.Input.html).

## Before you use it for real money

- **Check every input yourself.** The engine trusts what you give it. Verify each user's
  signature, and only send a deposit once the money has really arrived.
- **Turn away accounts that never deposited.** Ask `Engine::has_account` before you save a signed
  request. Every new signer takes up to 2 KiB that is never freed.
- **Use the time in milliseconds as the nonce,** the number that stops a request from being sent
  twice. Random numbers do not work: a nonce can be at most a day ahead, or an hour for a trading
  key.
- **Save each record to disk before you apply it,** and wait for the disk to confirm (`fsync`).
  Otherwise a crash can lose trades.
- **Stop if `apply` returns an `Err`.** A rejected order is normal and is not an `Err`.

The [documentation](https://docs.rs/clob-engine-core) covers restarts and settlement.

## License

Licensed under the [Apache License, Version 2.0](https://github.com/DuanTranHuy/clob-core/blob/main/LICENSE).
