//! The matcher of a spot exchange. It keeps the order books, the stop orders, and the money that
//! both lock, matches trades, and builds settlement batches.
//!
//! It knows no free balances, nonces, or signatures. Those belong to a ledger, which takes the
//! money for an order off the account's balance and sends it along in a [`Message`]. The
//! matcher holds what open orders need and sends everything else back as [`Return`]s.
//!
//! # Determinism
//!
//! [`Matcher::apply`] is the only way the state changes. Each [`MatcherRecord`] carries its `seq`
//! and `timestamp`, so the matcher reads no clock, does no I/O, and uses no randomness. State
//! lives in ordered maps, amounts are checked integers, and there are no floats. Applying the
//! same records to the same state gives the same results and the same [`Matcher::state_hash`],
//! on any machine, as long as the [`FillCap`] and the [`FeeInterval`] are the same too.
//!
//! # Running it in a service
//!
//! The matcher does the matching. Accounts, storage, the network, and signatures are the
//! caller's job:
//!
//! 1. Check every order before you send it: its signature, its nonce, its expiry, and that the
//!    account can pay. Debit what [`lock::order_funds`] or [`lock::stop_lock`] says, and attach
//!    it as [`Funds`]. For a market buy, attach what it may spend.
//! 2. Put all inputs in one order. `seq` goes up by one and `timestamp` never goes back. The
//!    [`Source`] of a message must be newer than the last one from the same group.
//! 3. Save the record and sync it to disk, then call [`Matcher::apply`], then answer the user.
//! 4. Give every [`Return::Credit`] back to its account. A rejected order gets its funds back
//!    this way too.
//! 5. While [`Matcher::has_triggered`] is true and [`Matcher::mode`] is `Active`, add
//!    [`MatcherInput::RunTriggeredStop`] records. Let other records in between.
//!
//! An [`Output::OrderRejected`] is a normal answer. An `Err` from `apply` is not: stop applying
//! records. Replay reproduces it.
//!
//! # Restarting
//!
//! Load a snapshot with [`decode_matcher_snapshot`], with the same [`FillCap`] and
//! [`FeeInterval`] as before, and apply every saved record after the snapshot's `seq`.
//!
//! A snapshot's checksum and hash find damage, not forgery. Take its bytes from a source you trust,
//! or compare the state hash with one you trust.
//!
//! Keep the records: a release that changes [`MATCHER_SNAPSHOT_VERSION`] refuses older
//! snapshots. The changelog says how to move over, and whether older records still give the
//! same state.
//!
//! # Settling on a chain
//!
//! Give every applied record and its outputs to [`BatchBuilder::observe_leaf`]. Call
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
//! its fee from the asset it receives, rounded up for every fill. Fees go to the fee account
//! once per [`FeeInterval`].
//!
//! Batches carry signed `i128` changes. If you settle in batches, list only assets whose whole
//! supply is at most `i128::MAX` (about 1.7e38) of their smallest units. Above that a trade can
//! apply here and then never settle.
//!
//! # Example
//!
//! ```
//! use clob_engine_core::{
//!     AccountId, Funds, Matcher, MatcherInput, MatcherRecord, Message, OrderKind, Output,
//!     PlaceOrder, Return, Side, Signer, Source, TimeInForce,
//! };
//! use clob_primitives::{AssetKind, MarketConfig};
//!
//! let (maker, taker) = (AccountId([1; 20]), AccountId([2; 20]));
//! let config = MarketConfig {
//!     base: AssetKind::Asset(1),
//!     quote: AssetKind::Native,
//!     tick_size: 10,
//!     lot_size: 100,
//!     maker_fee_bps: 0,
//!     taker_fee_bps: 0,
//!     enabled: true,
//!     band_up_bps: 0,
//!     band_down_bps: 0,
//!     max_open_orders: 100,
//! };
//! // Two lots at 50 ticks: 200 of the base asset, or 1,000 of the quote asset.
//! let place = |seq, account, side, asset, amount| MatcherInput::Message {
//!     source: Source { from: 0, seq },
//!     message: Message::Place {
//!         order: PlaceOrder {
//!             account,
//!             market: 0,
//!             side,
//!             kind: OrderKind::Limit,
//!             tif: TimeInForce::Gtc,
//!             price_ticks: 50,
//!             qty_lots: 2,
//!             nonce: 1,
//!             expiry: u64::MAX,
//!             signer: Signer::Account,
//!         },
//!         funds: Funds { asset, amount },
//!     },
//! };
//! let inputs = [
//!     MatcherInput::FeeAccountSet { account: AccountId([8; 20]) },
//!     MatcherInput::MarketCreated { id: 0, config, initial_price_ticks: 50 },
//!     place(3, maker, Side::Sell, config.base, 200),
//!     place(4, taker, Side::Buy, config.quote, 1_000),
//! ];
//!
//! let mut matcher = Matcher::default();
//! let mut applied = Default::default();
//! for (seq, input) in (1..).zip(inputs) {
//!     let record = MatcherRecord { seq, timestamp: 1_000 + seq, input };
//!     applied = matcher.apply(&record).expect("the records are valid");
//! }
//! // The buy crossed the resting sell: two lots traded at 50 ticks.
//! let fill = applied.outputs.iter().find_map(|output| match output {
//!     Output::Fill(fill) => Some(fill),
//!     _ => None,
//! });
//! assert_eq!(fill.map(|fill| (fill.price_ticks, fill.qty_lots)), Some((50, 2)));
//! // Each side gets what the other paid.
//! let paid = |account, asset, amount| Return::Credit { account, asset, amount };
//! assert!(applied.returns.contains(&paid(maker, config.quote, 1_000)));
//! assert!(applied.returns.contains(&paid(taker, config.base, 200)));
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod batch_builder;
mod book;
pub mod frame;
pub mod hash;
pub mod lock;
pub mod market;
mod matcher;
mod message;
mod output;
mod types;
mod units;

pub use batch_builder::{BatchBuilder, BatchError, BatchLimits, Window, CATCH_UP_RECORDS};
pub use book::{crosses, Book};
pub use matcher::{
	decode_matcher_snapshot, encode_matcher_snapshot, Amend, Applied, BalanceError, CancelAll,
	CancelOrder, CancelTarget, EngineMode, FeeInterval, FillCap, Market, Matcher, MatcherError,
	MatcherInput, MatcherRecord, Order, PlaceOrder, PlaceStop, Stop, MATCHER_SNAPSHOT_MAGIC,
	MATCHER_SNAPSHOT_VERSION, MAX_FILLS_PER_ORDER,
};
pub use message::{Funds, GroupId, Message, Return, Source};
pub use output::{CancelReason, Fill, Output, RejectReason};
pub use types::{
	AccountId, AgentId, AgentKey, OrderId, OrderKind, Side, Signer, StopKind, TimeInForce,
	Timestamp,
};
pub use units::{base_units, fee, quote_units};

/// Compiles and runs the examples in the README with `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
