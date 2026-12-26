//! The matching engine of a spot exchange. It keeps the order book and the balances, matches
//! trades, builds settlement batches, and saves and restores its state.
//!
//! # Determinism
//!
//! [`Engine::apply`] is the only way the state changes. Each [`Record`] carries its `seq` and
//! `timestamp`, so the core reads no clock, does no I/O, and uses no randomness. State lives
//! in ordered maps, amounts are checked integers, and there are no floats. Applying the same
//! records to the same state gives the same outputs and the same [`Engine::state_hash`], on
//! any machine, as long as the [`FillCap`] is the same too. An `Err` from `apply` is fatal: stop
//! applying records. Replay reproduces it.
//!
//! # Running it in a service
//!
//! The engine does the matching. Storage, the network, and signatures are the caller's job:
//!
//! 1. Check every input; the engine trusts what it is given. Verify users' signatures, and send
//!    a deposit only once the money has really arrived. Refuse signed inputs from accounts that
//!    [`Engine::has_account`] does not know.
//! 2. Put all inputs in one order. `seq` goes up by one and `timestamp` never goes back.
//! 3. Save the record and sync it to disk, then call [`Engine::apply`], then answer the user.
//! 4. While [`Engine::has_triggered`] is true and [`Engine::mode`] is `Active`, add
//!    [`Input::RunTriggeredStop`] records. Let other records in between.
//!
//! An [`Output::OrderRejected`] is a normal answer. An `Err` from `apply` is not: the engine's
//! state is then unspecified, so stop using it.
//!
//! # Nonces
//!
//! Every signed input but [`Input::CancelOrder`] carries a nonce: a number that works once per
//! account, so nobody can send the same request again. The simplest choice is the time in
//! milliseconds, or one more than the last nonce if that is higher.
//!
//! - The engine remembers an account's 256 highest nonces and refuses anything below them.
//!   Random numbers do not work.
//! - A nonce may be up to a day ahead of the record's `timestamp`, or an hour if a trading key
//!   signed it.
//! - A trading key ([`Input::ApproveAgent`]) shares its owner's nonces. If it is stolen and uses
//!   up the next hour, the owner signs the [`Input::RevokeAgent`] with a nonce two hours ahead,
//!   where no trading key can reach.
//!
//! # Restarting
//!
//! Load a snapshot with [`decode_snapshot`], set the same [`FillCap`] again with
//! [`Engine::with_fill_cap`], and apply every saved record after the snapshot's `seq`.
//!
//! Every release so far reads the snapshots of the ones before it. Keep the records anyway: a
//! release that changes [`SNAPSHOT_VERSION`] refuses older snapshots. The changelog says how to
//! move over, and whether older records still give the same state.
//!
//! To read a chain again from the right place, use [`Engine::chain_cursor`]. With no cursor,
//! start at block 1. If it [is complete](ChainCursor::is_complete), go on with the next block.
//! Otherwise go back to its block and skip the first `seen` inputs, with no new
//! [`Input::ChainBlock`].
//!
//! # Settling on a chain
//!
//! Give every applied record and its outputs to [`BatchBuilder::observe`]. Call
//! [`BatchBuilder::build`] to get batches, and [`BatchBuilder::settled`] once the chain has
//! finalized one.
//!
//! - Build only from records that are safe on disk.
//! - Read only finalized blocks.
//! - After a restart, the builder needs every record after the last settled one, so start from
//!   a snapshot no newer than that.
//! - The builder keeps records until they settle. If the chain stops, watch
//!   [`BatchBuilder::pending`] and slow down intake.
//!
//! # Prices, amounts, and fees
//!
//! Prices are whole ticks and quantities are whole lots. `q` lots at `p` ticks move
//! `q * lot_size` of the base asset and `p * q * tick_size` of the quote asset. Each side pays
//! its fee from the asset it receives, rounded up for every fill.
//!
//! Batches carry signed `i128` changes. If you settle in batches, list only assets whose whole
//! supply is at most `i128::MAX` (about 1.7e38) of their smallest units. Above that a trade can
//! apply here and then never settle.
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

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod balances;
mod batch_builder;
mod book;
mod engine;
pub mod frame;
pub mod hash;
mod input;
pub mod lock;
mod matcher;
mod message;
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
pub use matcher::{
	decode_matcher_snapshot, encode_matcher_snapshot, Applied, FeeInterval, Matcher, MatcherError,
	MatcherInput, MatcherRecord, MATCHER_SNAPSHOT_VERSION,
};
pub use message::{Funds, GroupId, Message, Return, Source};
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
