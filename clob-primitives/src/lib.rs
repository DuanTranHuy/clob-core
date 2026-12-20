//! Wire types and pure validation shared by the on-chain CLOB pallet and the off-chain
//! matching engine: assets, market configs, settlement batches, and the batch shape checks.
//!
//! `no_std` without the default `std` feature, so a runtime can use it.

#![cfg_attr(not(feature = "std"), no_std)]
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
