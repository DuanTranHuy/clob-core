# clob-primitives

Wire types and pure validation shared by an on-chain CLOB pallet and its off-chain
matching engine:

- `AssetKind`, `MarketConfig`, and `MarketId`: what a market trades and its rules
  (tick and lot sizes, fees, price bands, open-order cap). `MarketConfig::is_valid` and
  `MarketConfig::band_bounds` are the checks both sides apply.
- `Batch`, `Delta`, and `WithdrawAnswer`: one settlement batch, the net balance changes
  and withdraw answers the engine sends to the chain for a range of records.
- `check_shape` and `apply_delta`: the pure batch checks. A batch's seq range is ordered,
  its deltas are strictly sorted and non-zero and net to zero per asset, and its withdraw
  ids are unique; a delta never takes a balance below zero or past `u128`.

Every type is SCALE-encoded (`parity-scale-codec`) with `scale-info` metadata.

## `no_std`

The crate is `no_std` without its default `std` feature, so a Substrate runtime can use
it:

```toml
clob-primitives = { git = "...", tag = "v0.1.0", default-features = false }
```

## Test vectors

`tests/vectors/batches.jsonl` (written by hand) and `tests/vectors/random.jsonl`
(generated) are batch cases with the expected result. After a change to the rules,
regenerate the random ones with
`UPDATE_VECTORS=1 cargo test --release -p clob-primitives --test batch_vectors`.

## License

Apache-2.0.
