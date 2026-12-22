//! Shared types for `clob-engine-core`: assets, market configs, and settlement batches, plus the
//! batch shape check and an overflow-safe balance update.
//!
//! Any code that reads the engine's batches can use them, on a blockchain or not. Works in
//! `no_std` without the default `std` feature.

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

mod asset;
mod batch;
mod market;
mod validate;

pub use asset::AssetKind;
pub use batch::{Batch, BatchId, Delta, Epoch, Root, Seq, WithdrawAnswer, WithdrawId};
pub use market::{MarketConfig, MarketId};
pub use validate::{apply_delta, check_shape, BatchShapeError};
