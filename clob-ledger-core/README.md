# clob-ledger-core

The account ledger of a spot exchange. It keeps each account's free balances and follows the
events of the chain that holds the money. Matching is the job of
[`clob-engine-core`](../clob-engine-core).

**Not released yet.** The name and the API may still change. For now it applies agent approvals
and revocations, orders, stops, amends, cancels, what a matcher returns, and the chain inputs
except `EmergencyWithdrawn` and `Unfrozen`, which are errors.

A withdrawal that the free balance does not cover makes the ledger ask the matchers to cancel
orders, one matcher group at a time. It is answered with what is free once that is enough, once no
group is left to ask, or after `LedgerConfig::withdraw_blocks` chain blocks. In `Fused` the answer
is always in the record of the request.

`Ledger` alone matches nothing. `Fused` joins it with the matcher in one process, on one journal.
A trade that reaches the trigger of a waiting stop queues that stop. While `Fused::has_triggered`
is true and the exchange is active, add `Input::RunTriggeredStop` records; each runs one stop.

## Usage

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
