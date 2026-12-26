# clob-ledger-core

The account ledger of a spot exchange. It keeps each account's free balances and follows the
events of the chain that holds the money. Matching is the job of
[`clob-engine-core`](../clob-engine-core).

**Not released yet.** The name and the API may still change. For now it applies agent approvals
and revocations, orders, stops, amends, cancels, what a matcher returns, and every chain input.

A withdrawal that the free balance does not cover makes the ledger ask the matchers to cancel
orders, one matcher group at a time. The ledger looks at the request again only when the group it
asked answers, and pays it if there is enough or no group is left to ask. After
`LedgerConfig::withdraw_blocks` chain blocks it pays what is free, at most
`LedgerConfig::withdraw_answers` requests per `ChainBlock` record. A deposit or a failed payout does
not answer a waiting request early. In `Fused` the answer is always in the record of the request.

While the exchange is frozen nothing trades. `EmergencyWithdrawn` zeroes a free balance.
`Unfrozen` starts a new epoch: every order, stop, and open withdrawal is dropped, and the balances
come from the chain. Markets, last prices, nonces, and agent grants stay.

`Ledger` alone matches nothing. `Fused` joins it with the matcher in one process, on one journal.
A trade that reaches the trigger of a waiting stop queues that stop. While `Fused::has_triggered`
is true and the exchange is active, add `Input::RunTriggeredStop` records; each runs one stop.

To settle on the chain, give every applied record and its outputs to `observe`, which feeds the
`BatchBuilder` of `clob-engine-core`.

## Usage

`examples/first_trade.rs` opens a market and makes a trade with both halves:

```sh
cargo run -p clob-ledger-core --example first_trade
```

The ledger alone:

```rust
use clob_engine_core::AccountId;
use clob_ledger_core::{Input, Ledger, LedgerError, Record};
use clob_primitives::AssetKind;

fn main() -> Result<(), LedgerError> {
    let who = AccountId([1; 20]);
    let mut ledger = Ledger::default();
    ledger.apply(&Record {
        seq: 1,
        timestamp: 1_000,
        input: Input::Deposited { who, asset: AssetKind::Native, amount: 70 },
    })?;
    assert_eq!(ledger.available(&who, AssetKind::Native), 70);
    Ok(())
}
```

## License

Licensed under the [Apache License, Version 2.0](../LICENSE).
