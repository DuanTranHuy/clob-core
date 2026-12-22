# Changelog

All notable changes to `clob-primitives` are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.4] - 2026-12-22

### Changed

- Use `cargo add` in the usage steps.

## [0.1.3] - 2026-12-22

No change to what the code does.

### Added

- `rust-version` 1.88.
- `#![forbid(unsafe_code)]`: the crate never had any, and now the compiler checks it.

### Changed

- The README has the same layout as the one of `clob-engine-core`, with an example that settles a
  batch.

## [0.1.2] - 2026-12-22

### Changed

- The description and README now say the types are not only for blockchains. No change to the
  code.

## [0.1.1] - 2026-12-22

### Changed

- A shorter README. No change to the code.

## [0.1.0] - 2026-12-18

### Added

- First release: `AssetKind`, `MarketConfig`, `Batch`, `Delta`, `WithdrawAnswer`, and the
  id and root aliases; `check_shape` and `apply_delta`; `no_std` support.
- Doc comments on every public item.
