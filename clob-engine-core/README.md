# clob-engine-core

A deterministic matching engine for a central limit order book (CLOB), written in Rust.
You give it ordered records; it gives you fills, acknowledgements, and settlement batches.
It does no I/O, reads no clock, and uses no randomness, so the same records always give
the same state, byte for byte, on any machine.

```text
records in order  ->  Engine::apply  ->  outputs (fills, acks, cancels)
                                     ->  BatchBuilder  ->  net settlement batches
                                     ->  encode_snapshot  ->  bytes you store
```

- [What it is, and what it is not](#what-it-is-and-what-it-is-not)
- [Features](#features)
- [Quick start](#quick-start)
- [How it fits in a system](#how-it-fits-in-a-system)
- [Determinism](#determinism)
- [Inputs](#inputs)
- [Outputs](#outputs)
- [Units and fees](#units-and-fees)
- [Snapshots](#snapshots)
- [Settlement](#settlement)
- [Merkle roots](#merkle-roots)
- [Limits](#limits)
- [Performance](#performance)
- [Memory](#memory)
- [Develop](#develop)
- [Versions](#versions)

## What it is, and what it is not

| The core does | You bring |
| --- | --- |
| Price-time matching on any number of markets | Signature checks (the core sees only a `Signer`) |
| The balance ledger: available and locked funds per account and asset | Storage: a journal of records, and snapshot files |
| Order controls, agent grants, amends, and stop orders | Sequencing: the `seq` and `timestamp` of each record |
| Netting fills and withdraw answers into settlement batches | The network: an API in front, and a chain or other ledger behind |
| Snapshot bytes with a version, a checksum, and a state hash | Custody: the core tracks balances; it holds no funds |

The library has no `unsafe` code, no threads, and no async. One engine is one state machine:
run it on one thread and feed it one record at a time.

## Features

- **Orders:** limit and market orders; good-till-cancelled, immediate-or-cancel,
  post-only, and fill-or-kill.
- **Self-trade prevention:** always on. An incoming order cancels the account's own
  resting order instead of trading with it.
- **Price bands:** per-side limits around the market's reference price
  (`band_up_bps`, `band_down_bps`; 0 turns one off).
- **Open-order cap:** `max_open_orders` per account and market.
- **Amend:** change a resting order's price or quantity. It keeps its place in the queue
  only for the same price and a smaller quantity.
- **Stop orders:** stop-limit and stop-market. Funds lock at placement, only fills trigger
  a stop, and each triggered stop runs as its own record.
- **Agent keys:** an account approves up to 4 keys, each for at most 30 days. An agent
  signs orders, stops, cancels, and amends, never a withdrawal.
- **Replay protection:** a window of the last 256 nonces per account.
- **Exchange modes:** active, draining, and frozen, with emergency withdrawals and an
  unfreeze that restarts from the chain's ledger.
- **Settlement:** fills and withdraw answers net to one balance change per account and
  asset, cut into batches under the chain's size limits, with Merkle roots over the
  records and the fills.

## Quick start

Depend on a release tag:

```toml
[dependencies]
clob-engine-core = { git = "https://github.com/DuanTranHuy/clob-core", tag = "v0.1.1" }
clob-primitives = { git = "https://github.com/DuanTranHuy/clob-core", tag = "v0.1.1" }
```

List a market, fund two accounts, and cross two orders:

```rust
use clob_engine_core::{
    decode_snapshot, encode_snapshot, AccountId, BatchBuilder, BatchLimits, Engine, Input,
    OrderKind, Output, PlaceOrder, Record, Side, Signer, TimeInForce,
};
use clob_primitives::{AssetKind, MarketConfig};

let (maker, taker) = (AccountId([1; 20]), AccountId([2; 20]));
let config = MarketConfig {
    base: AssetKind::Asset(1),
    quote: AssetKind::Native,
    tick_size: 10,
    lot_size: 100,
    maker_fee_bps: 10,
    taker_fee_bps: 20,
    enabled: true,
    band_up_bps: 0,
    band_down_bps: 0,
    max_open_orders: 100,
};
let order = |account, side, nonce| PlaceOrder {
    account,
    market: 0,
    side,
    kind: OrderKind::Limit,
    tif: TimeInForce::Gtc,
    price_ticks: 50,
    qty_lots: 2,
    nonce,
    expiry: u64::MAX,
    signer: Signer::Account,
};
let inputs = [
    Input::TreasurySet { account: AccountId([9; 20]) },
    Input::FeeAccountSet { account: AccountId([8; 20]) },
    Input::MarketCreated {
        id: 0,
        config,
        initial_price_ticks: 50,
        base_amount: 1,
        quote_amount: 1,
        base_credited: 0,
        quote_credited: 0,
    },
    Input::Deposited { who: maker, asset: config.base, amount: 1_000 },
    Input::Deposited { who: taker, asset: config.quote, amount: 10_000 },
    Input::PlaceOrder(order(maker, Side::Sell, 1)),
    Input::PlaceOrder(order(taker, Side::Buy, 1)),
];

let mut engine = Engine::default();
let mut builder = BatchBuilder::new(engine.epoch(), 0, 0);
let mut fills = Vec::new();
for (seq, input) in (1..).zip(inputs) {
    let record = Record { seq, timestamp: 1_000 + seq, input };
    // An `Err` here is fatal: stop applying records and alert.
    let outputs = engine.apply(&record).expect("the records are valid");
    builder.observe(&record, &outputs).expect("the records are in order");
    fills.extend(outputs.into_iter().filter_map(|output| match output {
        Output::Fill(fill) => Some(fill),
        _ => None,
    }));
}

// The buy crossed the resting sell: two lots traded at 50 ticks.
assert_eq!(fills.len(), 1);
assert_eq!((fills[0].price_ticks, fills[0].qty_lots), (50, 2));

// A snapshot restores the same state, checked by its hash.
let bytes = encode_snapshot(&engine);
let restored = decode_snapshot(&bytes, engine.last_seq()).expect("the bytes are intact");
assert_eq!(restored.engine.state_hash(), engine.state_hash());

// One batch nets the seven records for the chain.
let limits = BatchLimits { max_deltas: 10_000, max_withdrawals: 100 };
let batches = builder.build(limits).expect("the records fit");
assert_eq!(batches.len(), 1);
assert_eq!((batches[0].seq_start, batches[0].seq_end), (1, 7));
```

This example is compiled and run by `cargo test --doc`.

## How it fits in a system

```mermaid
flowchart LR
    users[Users] -->|signed actions| gateway[Gateway: checks signatures]
    chain[Chain: finalised events] --> watcher[Chain watcher]
    gateway --> sequencer[Sequencer: sets seq and timestamp]
    watcher --> sequencer
    sequencer -->|Record| journal[(Journal)]
    journal -->|durable Record| engine[Engine::apply]
    engine -->|outputs| data[Acks and market data]
    engine -->|Record and outputs| builder[BatchBuilder]
    builder -->|Batch| settle[Settlement on the chain]
    engine -.->|encode_snapshot| snapshots[(Snapshots)]
```

Only `Engine::apply`, `BatchBuilder`, and `encode_snapshot` are in this crate. Every other
box is yours. Three rules keep the system safe:

1. **Store a record before you apply it.** After a crash, replay the stored records and
   you get the same state.
2. **Never skip or reorder.** `seq` rises by one and `timestamp` never goes back; the core
   refuses anything else.
3. **Treat an `Err` from `apply` as fatal.** It means the records do not fit the state.
   Stop and alert; a replay gives the same error at the same `seq`.

## Determinism

- `Engine::apply(&Record)` is the only way the state changes. A record carries its
  `seq` and `timestamp`; the core reads no clock, does no I/O, and uses no randomness.
- State lives in `BTreeMap` and `BTreeSet`, amounts are checked integers, and there are
  no floats. `Engine::state_hash()` is Keccak-256 of the SCALE-encoded state.
- The same records applied to the same state give the same outputs and the same state
  hash, on any machine. Two machines that compare hashes at the same `seq` know they
  agree.

## Inputs

| Source | Inputs |
| --- | --- |
| Users (signature checked by the caller) | `PlaceOrder`, `CancelOrder`, `CancelAll`, `Amend`, `PlaceStop`, `ApproveAgent`, `RevokeAgent` |
| The engine itself | `RunTriggeredStop`, one per triggered stop |
| Chain (finalized events) | `MarketCreated`, `MarketUpdated`, `Deposited`, `WithdrawRequested`, `Withdrawn`, `WithdrawFailed`, `ModeChanged`, `EmergencyWithdrawn`, `Unfrozen`, `TreasurySet`, `FeeAccountSet` |
| Chain (recorded, ignored by the core) | `WithdrawRejected` (a zero answer settled), `BatchSettled` |
| Chain (block marker) | `ChainBlock { number, hash, timestamp_ms, inputs }` |

- `PlaceOrder` carries the EIP-712 `Order` fields as signed. A market order has price 0
  and no price protection; it never rests, whatever its TIF, and a market buy spends at
  most its available quote. `expiry` is Unix milliseconds, like record timestamps, and
  bounds only when the order may be placed. `OrderAccepted` carries the nonce.
- `Unfrozen` carries the ledger as of the `Unfrozen` event: the parent block's ledger plus
  that block's ledger-changing events before `Unfrozen`, not the state at the end of the
  block. A deposit or market listing later in the same block follows as its own record and
  applies on top; an end-of-block ledger would count it twice.
- `Input::is_chain` tells the chain inputs apart. `WithdrawRejected` and `BatchSettled`
  change no state; they are recorded so that a replay reproduces them.
- `ChainBlock` marks finalized block `number`, and exactly `inputs` chain inputs of that
  block follow it (user records may interleave). The engine keeps the last marker as
  `ChainCursor { number, hash, timestamp_ms, expected, seen }`:
  - Before the first marker there is no cursor, and chain inputs apply uncounted.
  - A marker needs the previous cursor complete (`seen == expected`, else
    `ChainBlockIncomplete`) and a higher `number` (else `ChainBlockOutOfOrder`; gaps are
    fine). It starts a cursor with `seen = 0`.
  - Each chain input after a marker increments `seen`; one more than `expected` is
    `UnexpectedChainInput`.
  - Resume: no cursor resumes at block 1. An incomplete cursor resumes at its `number`,
    skipping its first `seen` inputs, with no new marker. A complete one resumes at
    `number + 1`.

## Outputs

`apply` returns the events of one record, in the order they happened.

| About | Outputs |
| --- | --- |
| Orders | `OrderAccepted`, `OrderRejected`, `Fill`, `OrderRested`, `OrderCancelled`, `CancelRejected`, `CancelledAll` |
| Amends | `Amended`, `AmendRejected` |
| Stops | `StopPlaced`, `StopCancelled`, `StopRejected`, `StopTriggered` |
| Agents | `AgentApproved`, `AgentRevoked`, `AgentRejected` |
| Withdrawals and the chain | `WithdrawAnswered`, `EpochReset` |

- A rejected order is an output, not an error: `OrderRejected { reason }` with a
  `RejectReason` such as `InsufficientBalance`, `WouldCross`, or `PriceOutOfBand`.
- `RejectReason` and `CancelReason` names are wire codes: renaming one is a wire change.
- A `Fill` trades at the maker's price and carries both fees and the account they go to.

## Units and fees

- Price: `u64` ticks of `tick_size` quote units per lot. Quantity: `u64` lots of
  `lot_size` base units. A trade of `q` lots at `p` ticks moves `q * lot_size` base and
  `p * q * tick_size` quote.
- Each side pays its fee in the asset it receives: `ceil(amount * bps / 10_000)`, so
  rounding favours the exchange and an order never locks more than its own cost.

## Snapshots

`encode_snapshot(&engine)` returns `b"CLOBSNAP" | SNAPSHOT_VERSION: u32 LE |
crc32(body): u32 LE | body`, where `body` is the SCALE encoding of `Snapshot { seq,
state_hash, engine }`. `decode_snapshot(&bytes, seq)` checks every part, the seq, and the
state hash. Bytes of another version are refused, because records before them no longer
decode either. The fill cap is configuration, not state: set it again with
`Engine::with_fill_cap` after decoding.

After a restart, decode the last snapshot and replay only the records above its `seq`.

## Settlement

`BatchBuilder::observe(&record, &outputs)` takes each applied record in order.
`BatchBuilder::build` does not consume records; `settled(LastBatchId, LastSeq)` drops
them once the chain has finalized them. Until then a batch can be rebuilt, in the new
epoch after an epoch reset. Call `build` only once every observed record is durable, so a
batch never covers a record a crash could lose. After a restart, feed the replayed
records above `LastSeq` to `BatchBuilder::new(engine.epoch(), LastBatchId, LastSeq)`.

To build from the best block rather than the finalized one, call
`build_from(LastBatchId + 1, LastSeq + 1, limits)` with the best block's values: it
covers the pending records from that seq on, numbered from that id, with the same
chunking as `build` (which is `build_from` at `next_seq()`). `settled` still moves only
with finality, so a reorg changes only where the next build starts and drops no record
early. A start below `next_seq()` is `BatchError::StartSettled` (the caller's view is
older than the builder's, a benign race). A start past the next unobserved record is
`BatchError::StartBeyondJournal`. A start equal to it builds nothing. `window`,
`window_while`, and `window_through` return the first batches of a long backlog with a
bounded amount of work per call.

## Merkle roots

Binary Keccak-256 tree. Leaf `keccak256(0x00 || SCALE(item))`, node
`keccak256(0x01 || left || right)`; an odd node moves up unchanged; an empty tree's root
is 32 zero bytes. `inputs_root` leaves are a batch's records; `fills_root` leaves are its
fills.

## Limits

| Limit | Value | Where |
| --- | --- | --- |
| Fills one incoming order may make | 1 to 1024, default 1024 | `FillCap`, `MAX_FILLS_PER_ORDER` |
| Nonces remembered per account | 256 | fixed |
| Agent keys per account | 4 | fixed |
| Longest agent grant | 30 days | fixed |
| Open orders per account and market | `max_open_orders` | `MarketConfig` |
| Records scanned past the returned batches per `window` call | 4096 | `CATCH_UP_RECORDS` |

The fill cap changes matching results, so keep it fixed for the life of a journal and
store it beside the records.

## Performance

Measured on one core of an Apple M2 Pro, release build, version 0.1.1. These are numbers
from one machine, not a promise; run the commands below on yours.

| Load | Records per second |
| --- | --- |
| `matching` bench: 10,000 limit orders, 100 accounts, about half crossing | 1,380,000 |
| 100 accounts, tight prices, 1M orders | 1,120,000 |
| 10,000 accounts, tight prices, 2M orders | 740,000 |
| 100,000 accounts, wide prices, 2M orders | 515,000 |
| 100,000 accounts, wide prices, 40% cancels, 2M actions | 850,000 |
| 1,000,000 accounts, wide prices, 40% cancels, 4M actions | 600,000 |

```bash
cargo bench -p clob-engine-core --bench matching
cargo run --release -p clob-engine-core --example scale_probe
```

`scale_probe` also prints allocations per record, live memory, snapshot size and time,
and the state hash, so you can compare two builds.

The core is rarely the slow part. A service around it spends most of its time on
signature checks, disk sync, and the network, so measure those first.

## Memory

The core does not leak: a zero balance leaves the map, and a removed order leaves every
index. Two things grow with use, by design:

- **Nonce windows stay.** Each account that ever sent a signed action keeps up to 256
  nonces, about 2 KiB. Refuse unfunded accounts before they reach the core.
- **Unsettled records stay.** `BatchBuilder` holds every record until `settled` drops it.
  If the chain stops settling, slow or stop intake; the builder has no cap of its own.

A snapshot or a clone of the engine costs time in proportion to the state. In the probe
above, a snapshot took 73 to 483 ms and a clone 13 to 120 ms. Do not do either on the
thread that matches if latency matters.

## Develop

```bash
cargo fmt --all -- --check
cargo clippy -p clob-engine-core --all-targets -- -D warnings
cargo test --release -p clob-engine-core
cargo doc -p clob-engine-core --no-deps --open
```

The tests include a property test of the matcher against a small reference model
(`tests/matcher_model.rs`), a conservation test (no record creates or destroys funds,
`tests/conservation.rs`), and a property test of stops interleaved with other actions
(`tests/stop_interleaving.rs`).

## Versions

- Releases follow semantic versioning; see [`CHANGELOG.md`](CHANGELOG.md).
- `SNAPSHOT_VERSION` is 7. A snapshot of another version is refused; there is no
  converter.
- `Input` variants are only ever appended, because a variant's index is the stored format
  of a record.
- Wire types (`MarketConfig`, `Batch`, `Delta`) come from
  [`clob-primitives`](../clob-primitives/README.md).

## License

Apache-2.0.
