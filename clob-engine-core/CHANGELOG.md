# Changelog

All notable changes to `clob-engine-core` are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.3.0] - 2026-12-27

### Added

- **Breaking:** Drop accounts from the matcher.
- Snapshot ledger, matcher, and join.
- Build batches from fused records.
- Reset both machines on unfreeze.
- Release held funds for withdrawals.
- Run triggered stops in the matcher.
- Fund stops through the matcher.
- Fund amends through the matcher.
- Add fused join and oracle test.
- Cancel and accrue fees in matcher.
- Add matcher with funded placement.
- Add nonce windows and agent grants.
- Add crate with chain inputs.
- Add lock and message vocabulary.

### Changed

- Free and encode account rows at today's cost.
- Look a closing maker up once.
- Walk an account once per record.
- Walk each pool entry once per record.
- Take a record's returns without maps.
- Reuse the matcher's scratch buffers.

### Fixed

- Restore the codec marker and exact arithmetic.
- Refuse a snapshot after a failed fill.
- Keep unswept funds after a fatal error.
- Refuse records that break an index.
- Name the check a snapshot failed.
- Stay frozen until the epoch reset.
- Stop the join after a late error.
- Refuse a snapshot with a shared id.

## [0.2.1] - 2026-12-22

### Changed

- Use `cargo add` in the usage steps.

## [0.2.0] - 2026-12-22

Breaking: `RejectReason` has a new variant, and nonces have an upper limit. The snapshot format is
unchanged. 0.1.x records replay to the same state unless they hold a nonce above the new limit, so
take a snapshot with the old version and start the new one from it.

### Security

- A stolen trading key (`ApproveAgent`) could lock its owner out for good. It shares the owner's
  nonces, and once it had used the 256 highest a `u64` holds, the owner could not place an order
  again, or revoke the key. Cancelling single orders and withdrawing still worked. A nonce may now
  be at most a day ahead of the record's `timestamp`, or an hour if a trading key signed it.
  Anything above is refused as `RejectReason::NonceTooFar` and is not used up. An account that was
  locked before the upgrade stays locked.

### Fixed

- A market buy no longer stops the engine with `CoreError::Overflow` when the best ask is so high
  that one lot costs more than `u128` holds, which needs a `tick_size` above 2^64. The rest of the
  order is now cancelled as `Unfilled`.

### Added

- `Engine::has_account`: lets a caller refuse signed inputs from accounts that never deposited,
  which would otherwise each take up to 2 KiB for ever.
- `rust-version` 1.88.
- `#![forbid(unsafe_code)]`: the crate never had any, and now the compiler checks it.
- Docs: the largest supply an asset may have if its trades settle in batches.

## [0.1.2] - 2026-12-22

No change to the engine's behaviour, `state_hash`, or snapshot bytes.

### Added

- `examples/first_trade.rs`: opens a market and makes one trade.
- Crate docs on running the engine in a service, restarting, and settling.

### Changed

- A shorter README.
- `sha3` and `crc32fast` accept compatible versions instead of one exact version.

## [0.1.1] - 2026-12-19

Faster and smaller, with the same results: `state_hash` and snapshot bytes are unchanged,
and a 0.1.0 snapshot decodes. The `matching` bench went from 1.04 to 1.38 million orders
per second on one core of an Apple M2 Pro.

### Changed

- A balance update walks the map once instead of twice, and a zero amount walks nothing.
- An account's nonce window is one sorted `Vec` instead of a `BTreeSet`: one allocation of
  at most 2 KiB per account. It encodes as before.
- `encode_snapshot` encodes the state once and hashes it in place; it used to encode it a
  second time for the state hash.
- An accepted order allocates its output list once.
- `decode_snapshot` refuses a nonce window that is not strictly ascending. `encode_snapshot`
  never wrote one.

### Added

- `examples/scale_probe.rs`: throughput, allocations, live memory, snapshot time, and the
  state hash on books of up to a million accounts.

## [0.1.0] - 2026-12-18

### Added

- First release: `Engine` (matching, order controls, agent keys, amend, stop orders, chain
  inputs), `BatchBuilder`, and snapshot encoding (`encode_snapshot`, `decode_snapshot`,
  `SNAPSHOT_VERSION` 7).
- Doc comments on every public item, and a crate-level `Engine::apply` example.

### Changed

- The core does no I/O. The write-ahead journal moved out of the crate and is not part of
  this release.
- Items no other crate uses are crate-private now: `Book::insert`, `remove`, `best`, and
  `clear`; `BookKey`; the `Balances` mutators; `NonceWindow` and `NONCE_WINDOW`;
  `MAX_AGENTS` and `MAX_AGENT_TTL_MS`; `BPS_DENOMINATOR`; `Fill::buyer_fee`,
  `seller_fee`, and `deltas`; `Engine::open_order_count`; and in `hash`, `keccak256`,
  `leaf_hash`, `merkle_root`, `root_of`, `LEAF_TAG`, and `NODE_TAG`.
