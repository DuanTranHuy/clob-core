//! The single-threaded matching state machine. `Engine::apply` takes records in `seq`
//! order and returns what happened. It never does I/O and never reads a clock.

mod agents;
mod amend;
mod cancel;
mod chain;
mod frozen;
mod nonces;
mod open_counts;
mod orders;
mod place;
mod stops;
#[cfg(test)]
pub(crate) mod tests;
mod triggered;
mod withdraw;

pub use agents::AgentGrant;
pub use chain::ChainCursor;
pub(crate) use open_counts::OpenCounts;
pub(crate) use place::Taker;
pub use stops::Stop;
pub(crate) use triggered::TriggeredQueue;

use crate::{
	hash::keccak256, input::EngineMode, AccountId, AgentId, Balance, BalanceError, Balances, Book,
	Input, NonceWindow, OrderId, Output, Record, Side, TimeInForce, Timestamp,
};
use clob_primitives::{AssetKind, Epoch, MarketConfig, MarketId, Root, Seq, WithdrawId};
use scale_codec::{Decode, Encode};
use std::collections::{BTreeMap, BTreeSet};

/// The highest fill cap an engine may have, and the default. A trade's id is
/// `seq * MAX_FILLS_PER_ORDER + index`, so a higher cap would give two trades one id.
pub const MAX_FILLS_PER_ORDER: usize = 1024;

/// Most fills one incoming order may make; the unfilled rest is cancelled. It changes matching
/// results, so it is fixed for the life of a journal, and whoever stores the records must
/// store it beside them. A chain with small blocks needs a low one: see `max_deltas`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FillCap(u16);

impl FillCap {
	/// `None` unless `fills` is from 1 to `MAX_FILLS_PER_ORDER`.
	pub fn new(fills: usize) -> Option<FillCap> {
		let in_range = (1..=MAX_FILLS_PER_ORDER).contains(&fills);
		u16::try_from(fills).ok().filter(|_| in_range).map(FillCap)
	}

	/// The cap as a number of fills.
	pub fn get(self) -> usize {
		usize::from(self.0)
	}

	/// The most `(account, asset)` balances one record can change: two per fill for the maker,
	/// and two each for the taker and the fee account. With the default cap that is 2052, well
	/// under a chain limit of 10_000 deltas per batch.
	pub fn max_deltas(self) -> usize {
		2 * self.get() + 4
	}
}

impl Default for FillCap {
	fn default() -> FillCap {
		FillCap(MAX_FILLS_PER_ORDER as u16)
	}
}

/// A listed market as the engine sees it.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Market {
	/// The market's trading rules.
	pub config: MarketConfig,
	/// `initial_price_ticks` from `MarketCreated` until the first trade, then the price of
	/// the last trade.
	pub reference_price_ticks: u64,
	/// The resting orders.
	pub book: Book,
}

/// A resting order. Its locked funds are always `lock_of(config, side, price_ticks,
/// remaining_lots)`. An amend may change `price_ticks`, `remaining_lots`, and `priority`;
/// nothing else changes while it rests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Order {
	/// The seq of the record that placed it.
	pub id: OrderId,
	/// The account that owns it.
	pub account: AccountId,
	/// The market it rests in.
	pub market: MarketId,
	/// Its side.
	pub side: Side,
	/// Its limit price in ticks.
	pub price_ticks: u64,
	/// The unfilled quantity in lots.
	pub remaining_lots: u64,
	/// The signed nonce it was placed with.
	pub nonce: u64,
	/// Its place in the queue at its price: the seq of the record that placed it, or of the
	/// last amend that sent it to the back. Appended in snapshot version 6.
	pub priority: Seq,
	/// GTC or post-only, as placed; no other order rests. An amend checks it. Appended in
	/// snapshot version 6.
	pub tif: TimeInForce,
}

/// A withdraw request the engine answered with `amount > 0`, already debited, until the
/// chain reports the payout (`Withdrawn`) or its failure (`WithdrawFailed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Payout {
	/// The account paid.
	pub who: AccountId,
	/// The asset paid.
	pub asset: AssetKind,
	/// The amount paid, in the asset's smallest units.
	pub amount: u128,
}

/// A record the core cannot apply. Every variant means the journal disagrees with the
/// engine's state (or the engine has a bug), so an `Err` is fatal: the caller stops
/// applying records and alerts. Replaying the journal reproduces the same error at the same
/// `seq`, and the state after an `Err` is unspecified.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CoreError {
	/// The record's seq is not `last_seq + 1`.
	#[error("expected seq {expected}, got {got}")]
	SeqGap {
		/// `last_seq + 1`.
		expected: Seq,
		/// The record's seq.
		got: Seq,
	},
	/// The record's timestamp is before the last record's.
	#[error("timestamp {got} is earlier than {last}")]
	TimeWentBack {
		/// The last record's timestamp.
		last: Timestamp,
		/// The record's timestamp.
		got: Timestamp,
	},
	/// `MarketCreated` for an id already listed.
	#[error("market {0} already exists")]
	MarketExists(MarketId),
	/// An input or resting order names a market that is not listed.
	#[error("market {0} is unknown")]
	UnknownMarket(MarketId),
	/// `MarketCreated` or `MarketUpdated` with a config, price, or funding the chain would
	/// not accept.
	#[error("market {0} has an invalid config, price, or funding split")]
	InvalidMarket(MarketId),
	/// `MarketUpdated` changes a field that is fixed at listing.
	#[error("market {0} update changes its assets, tick size, or lot size")]
	MarketChanged(MarketId),
	/// `MarketCreated` before `TreasurySet`.
	#[error("a market was created before any treasury was set")]
	TreasuryUnset,
	/// The book and the order index disagree.
	#[error("order {0} is on a book but not in the order index")]
	BookCorrupt(OrderId),
	/// `Withdrawn` or `WithdrawFailed` for a request with no open payout.
	#[error("withdraw request {0} is unknown")]
	UnknownWithdrawal(WithdrawId),
	/// `WithdrawRequested` for an id whose payout is still open.
	#[error("withdraw request {0} was already answered")]
	DuplicateWithdrawal(WithdrawId),
	/// An input that only applies while the exchange is frozen.
	#[error("the input needs the exchange to be frozen")]
	NotFrozen,
	/// `Unfrozen` carries an epoch other than the engine's epoch plus one.
	#[error("expected epoch {expected}, got {got}")]
	WrongEpoch {
		/// The epoch the engine expects.
		expected: Epoch,
		/// The input's epoch.
		got: Epoch,
	},
	/// `Unfrozen` carries a ledger that is not strictly sorted by `(account, asset)`.
	#[error("the ledger snapshot is not strictly sorted by (account, asset)")]
	InvalidLedger,
	/// A balance change the state cannot take.
	#[error(transparent)]
	Balance(#[from] BalanceError),
	/// An amount does not fit its type.
	#[error("arithmetic overflow")]
	Overflow,
	/// A `ChainBlock` marker with a number not above the last marker's.
	#[error("chain block {got} does not follow block {last}")]
	ChainBlockOutOfOrder {
		/// The last marker's block number.
		last: u32,
		/// The new marker's block number.
		got: u32,
	},
	/// A `ChainBlock` marker before the last marker's chain inputs all arrived.
	#[error("chain block {number} expected {expected} inputs but only {seen} arrived")]
	ChainBlockIncomplete {
		/// The last marker's block number.
		number: u32,
		/// The chain inputs it announced.
		expected: u32,
		/// The chain inputs applied since.
		seen: u32,
	},
	/// A chain input after the last marker's announced inputs all arrived.
	#[error("chain block {number} already has all its inputs")]
	UnexpectedChainInput {
		/// The last marker's block number.
		number: u32,
	},
}

/// The whole core state. Every collection is ordered (`BTreeMap`/`BTreeSet`), so the SCALE
/// encoding, and therefore `state_hash`, depends only on the state, never on history or
/// hashing seeds. `Decode` is written by hand in `open_counts`, next to the one field the
/// encoding skips.
#[derive(Clone, Debug, Default, PartialEq, Eq, Encode)]
pub struct Engine {
	last_seq: Seq,
	last_timestamp: Timestamp,
	epoch: Epoch,
	mode: EngineMode,
	treasury: Option<AccountId>,
	fee_account: Option<AccountId>,
	markets: BTreeMap<MarketId, Market>,
	balances: Balances,
	orders: BTreeMap<OrderId, Order>,
	/// Resting orders and, since snapshot version 7, stops: the two share one id sequence.
	by_account: BTreeSet<(AccountId, OrderId)>,
	/// Resting orders and stops by the nonce they were placed with.
	by_nonce: BTreeMap<(AccountId, u64), OrderId>,
	nonces: BTreeMap<AccountId, NonceWindow>,
	payouts: BTreeMap<WithdrawId, Payout>,
	/// Appended so the SCALE layout of every older field is unchanged; adding it was still a
	/// new snapshot format (version 2).
	chain: Option<ChainCursor>,
	/// Agent grants by account. An account with no grant has no entry, so revoking the last
	/// grant leaves the state as if there had been none. Appended in snapshot version 4.
	agents: BTreeMap<AccountId, BTreeMap<AgentId, AgentGrant>>,
	/// Stop orders that have not run yet, pending or queued. Appended, with the two fields
	/// below, in snapshot version 7.
	stops: BTreeMap<OrderId, Stop>,
	/// The pending stops by `(market, side, trigger, id)`, for the trigger pass. A stop
	/// leaves it when it moves to `triggered`.
	stops_by_trigger: BTreeMap<(MarketId, Side, u64, OrderId), ()>,
	/// Triggered stops waiting to run, first in first out. Each is still in `stops` and
	/// still holds its lock. Encoded as the ids in queue order.
	triggered: TriggeredQueue,
	/// Every stop in `stops` by market, so disabling a market finds its stops, pending and
	/// queued, without walking the others. Derived like `open_counts`: left out of the
	/// encoding and built again on decode.
	#[codec(skip)]
	stops_by_market: BTreeSet<(MarketId, OrderId)>,
	/// The cap slots each account holds in each market: `by_account` grouped by market, with
	/// no entry for a pair that holds none. Derived, so it is left out of the encoding (and
	/// of `state_hash`) and counted again on decode; see `open_counts`.
	#[codec(skip)]
	open_counts: OpenCounts,
	/// Configuration of the journal, not state: left out of the encoding (and of
	/// `state_hash`). Whoever replays the records sets it with `with_fill_cap`.
	#[codec(skip)]
	fill_cap: FillCap,
}

impl Engine {
	/// The same state with another fill cap. Set it before the first record: an engine that
	/// replays a journal must match with the cap the journal was written with.
	pub fn with_fill_cap(self, fill_cap: FillCap) -> Engine {
		Engine { fill_cap, ..self }
	}

	/// The fill cap this engine matches with.
	pub fn fill_cap(&self) -> FillCap {
		self.fill_cap
	}

	/// Applies one record. `record.seq` must be `last_seq() + 1` (so the first record is 1)
	/// and timestamps must not go backwards.
	pub fn apply(&mut self, record: &Record) -> Result<Vec<Output>, CoreError> {
		let expected = self.last_seq.checked_add(1).ok_or(CoreError::Overflow)?;
		if record.seq != expected {
			return Err(CoreError::SeqGap {
				expected,
				got: record.seq,
			});
		}
		if record.timestamp < self.last_timestamp {
			return Err(CoreError::TimeWentBack {
				last: self.last_timestamp,
				got: record.timestamp,
			});
		}
		let outputs = self.dispatch(record)?;
		self.trigger_stops(&outputs);
		self.last_seq = record.seq;
		self.last_timestamp = record.timestamp;
		Ok(outputs)
	}

	fn dispatch(&mut self, record: &Record) -> Result<Vec<Output>, CoreError> {
		self.track_chain(&record.input)?;
		match &record.input {
			Input::MarketCreated {
				id,
				config,
				initial_price_ticks,
				base_amount,
				quote_amount,
				base_credited,
				quote_credited,
			} => quiet(self.market_created(
				*id,
				config,
				*initial_price_ticks,
				(*base_amount, *quote_amount),
				(*base_credited, *quote_credited),
			)),
			Input::MarketUpdated { id, config } => self.market_updated(*id, config),
			Input::Deposited { who, asset, amount } => quiet(self.deposited(who, *asset, *amount)),
			Input::ModeChanged { mode } => {
				self.mode_changed(*mode);
				Ok(Vec::new())
			}
			Input::TreasurySet { account } => {
				self.treasury = Some(*account);
				Ok(Vec::new())
			}
			Input::FeeAccountSet { account } => {
				self.fee_account = Some(*account);
				Ok(Vec::new())
			}
			Input::PlaceOrder(order) => self.place_order(record.seq, record.timestamp, order),
			Input::CancelOrder(cancel) => self.cancel(record.timestamp, cancel),
			Input::CancelAll(cancel) => self.cancel_all(record.timestamp, cancel),
			Input::ApproveAgent(approve) => self.approve_agent(record.timestamp, approve),
			Input::RevokeAgent(revoke) => self.revoke_agent(record.timestamp, revoke),
			Input::Amend(amend) => self.amend(record.seq, record.timestamp, amend),
			Input::PlaceStop(stop) => self.place_stop(record.seq, record.timestamp, stop),
			Input::RunTriggeredStop => self.run_triggered_stop(record.seq),
			Input::WithdrawRequested {
				id,
				who,
				asset,
				amount,
			} => self.withdraw_requested(*id, who, *asset, *amount),
			Input::Withdrawn { id } => quiet(self.withdrawn(*id)),
			Input::WithdrawFailed { id } => quiet(self.withdraw_failed(*id)),
			Input::EmergencyWithdrawn { who, asset, .. } => self.emergency_withdrawn(who, *asset),
			Input::Unfrozen { epoch, ledger } => self.unfrozen(*epoch, ledger),
			// `track_chain` already handled the marker; the other two are journalled for the
			// projection only.
			Input::ChainBlock { .. }
			| Input::WithdrawRejected { .. }
			| Input::BatchSettled { .. } => Ok(Vec::new()),
		}
	}

	/// Keccak-256 of the SCALE-encoded state. Equal states have equal hashes.
	pub fn state_hash(&self) -> Root {
		keccak256(&self.encode())
	}

	/// The seq of the last applied record; 0 before the first.
	pub fn last_seq(&self) -> Seq {
		self.last_seq
	}

	/// The timestamp of the last applied record; 0 before the first.
	pub fn last_timestamp(&self) -> Timestamp {
		self.last_timestamp
	}

	/// The cursor of the last `ChainBlock` marker; `None` before the first.
	pub fn chain_cursor(&self) -> Option<ChainCursor> {
		self.chain
	}

	/// The current settlement epoch.
	pub fn epoch(&self) -> Epoch {
		self.epoch
	}

	/// The exchange mode, as the chain last reported it.
	pub fn mode(&self) -> EngineMode {
		self.mode
	}

	/// The treasury account; `None` before `TreasurySet`.
	pub fn treasury(&self) -> Option<AccountId> {
		self.treasury
	}

	/// The account fees are paid to; `None` before `FeeAccountSet`.
	pub fn fee_account(&self) -> Option<AccountId> {
		self.fee_account
	}

	/// Market `id`, if listed.
	pub fn market(&self, id: MarketId) -> Option<&Market> {
		self.markets.get(&id)
	}

	/// Every listed market, by id.
	pub fn markets(&self) -> impl Iterator<Item = (MarketId, &Market)> {
		self.markets.iter().map(|(id, market)| (*id, market))
	}

	/// The balance of `account` in `asset`; zero if none.
	pub fn balance(&self, account: &AccountId, asset: AssetKind) -> Balance {
		self.balances.get(account, asset)
	}

	/// Whether the engine knows `account`: it holds a balance, or it has used a nonce before.
	///
	/// Refuse signed inputs from an account this is `false` for, and write no record of them.
	/// It has no money to trade with, yet its first nonce would start a window of up to 2 KiB
	/// that is kept for ever, and keys are free to make. This covers `ApproveAgent` too, so a
	/// user deposits first and approves a key after that. A refused input spends no nonce, so
	/// the same signature stays usable until it expires.
	pub fn has_account(&self, account: &AccountId) -> bool {
		self.nonces.contains_key(account) || self.balances.holds_any(account)
	}

	/// Every balance.
	pub fn balances(&self) -> &Balances {
		&self.balances
	}

	/// Resting order `id`, if it still rests.
	pub fn order(&self, id: OrderId) -> Option<&Order> {
		self.orders.get(&id)
	}

	/// Every resting order, by id.
	pub fn open_orders(&self) -> impl Iterator<Item = &Order> {
		self.orders.values()
	}

	/// The payout for withdraw request `id` while the chain has not reported it.
	pub fn payout(&self, id: WithdrawId) -> Option<&Payout> {
		self.payouts.get(&id)
	}
}

/// An input that changes state but emits nothing.
fn quiet(result: Result<(), CoreError>) -> Result<Vec<Output>, CoreError> {
	result.map(|()| Vec::new())
}
