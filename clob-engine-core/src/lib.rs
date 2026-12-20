//! Deterministic core of a central limit order book (CLOB): fixed-point units, the matching
//! state machine, settlement batch building, and snapshot encoding.
//!
//! # Determinism
//!
//! [`Engine::apply`] is the only way the state changes. Each [`Record`] carries its `seq` and
//! `timestamp`, so the core reads no clock, does no I/O, and uses no randomness. State lives
//! in ordered maps, amounts are checked integers, and there are no floats. Applying the same
//! records to the same state gives the same outputs and the same [`Engine::state_hash`], on
//! any machine. An `Err` from `apply` is fatal: stop applying records. Replay reproduces it.
//!
//! Storing records is the caller's job: keep them in order, apply each once it is durable,
//! and snapshot with [`encode_snapshot`] to replay only the tail after a restart.
//!
//! # Example
//!
//! ```
//! use clob_engine_core::{
//!     AccountId, Engine, Input, OrderKind, Output, PlaceOrder, Record, Side, Signer, TimeInForce,
//! };
//! use clob_primitives::{AssetKind, MarketConfig};
//!
//! let (maker, taker) = (AccountId([1; 20]), AccountId([2; 20]));
//! let config = MarketConfig {
//!     base: AssetKind::Asset(1),
//!     quote: AssetKind::Native,
//!     tick_size: 10,
//!     lot_size: 100,
//!     maker_fee_bps: 10,
//!     taker_fee_bps: 20,
//!     enabled: true,
//!     band_up_bps: 0,
//!     band_down_bps: 0,
//!     max_open_orders: 100,
//! };
//! let order = |account, side, nonce| PlaceOrder {
//!     account,
//!     market: 0,
//!     side,
//!     kind: OrderKind::Limit,
//!     tif: TimeInForce::Gtc,
//!     price_ticks: 50,
//!     qty_lots: 2,
//!     nonce,
//!     expiry: u64::MAX,
//!     signer: Signer::Account,
//! };
//! let inputs = [
//!     Input::TreasurySet { account: AccountId([9; 20]) },
//!     Input::FeeAccountSet { account: AccountId([8; 20]) },
//!     Input::MarketCreated {
//!         id: 0,
//!         config,
//!         initial_price_ticks: 50,
//!         base_amount: 1,
//!         quote_amount: 1,
//!         base_credited: 0,
//!         quote_credited: 0,
//!     },
//!     Input::Deposited { who: maker, asset: config.base, amount: 1_000 },
//!     Input::Deposited { who: taker, asset: config.quote, amount: 10_000 },
//!     Input::PlaceOrder(order(maker, Side::Sell, 1)),
//!     Input::PlaceOrder(order(taker, Side::Buy, 1)),
//! ];
//!
//! let mut engine = Engine::default();
//! let mut outputs = Vec::new();
//! for (seq, input) in (1..).zip(inputs) {
//!     let record = Record { seq, timestamp: 1_000 + seq, input };
//!     outputs = engine.apply(&record).expect("the records are valid");
//! }
//! // The buy crossed the resting sell: two lots traded at 50 ticks.
//! let fill = outputs.iter().find_map(|output| match output {
//!     Output::Fill(fill) => Some(fill),
//!     _ => None,
//! });
//! assert_eq!(fill.map(|fill| (fill.price_ticks, fill.qty_lots)), Some((50, 2)));
//! assert_eq!(engine.last_seq(), 7);
//! ```

#![warn(missing_docs)]

mod balances;
mod batch_builder;
mod book;
mod engine;
pub mod hash;
mod input;
mod nonce;
mod output;
mod snapshot;
mod types;
mod units;

pub use balances::{Balance, BalanceError, Balances};
pub use batch_builder::{BatchBuilder, BatchError, BatchLimits, Window, CATCH_UP_RECORDS};
pub use book::{crosses, Book};
pub use engine::{
	AgentGrant, ChainCursor, CoreError, Engine, FillCap, Market, Order, Payout, Stop,
	MAX_FILLS_PER_ORDER,
};
pub use input::{
	Amend, ApproveAgent, CancelAll, CancelOrder, CancelTarget, EngineMode, Input, PlaceOrder,
	PlaceStop, Record, RevokeAgent,
};
pub(crate) use nonce::NonceWindow;
pub use output::{CancelReason, Fill, Output, RejectReason};
pub use snapshot::{
	decode_snapshot, encode_snapshot, snapshot_version, Snapshot, SNAPSHOT_MAGIC, SNAPSHOT_VERSION,
};
pub use types::{
	AccountId, AgentId, AgentKey, OrderId, OrderKind, Side, Signer, StopKind, TimeInForce,
	Timestamp,
};
pub use units::{base_units, fee, quote_units};

/// Compiles and runs the examples in the README with `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
