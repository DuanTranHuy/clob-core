//! The single-threaded matching state machine: the books, the stops, and the funds of both, with
//! no accounts, nonces, or signers. `Matcher::apply` takes records in `seq` order and returns
//! what happened. It never does I/O and never reads a clock.

mod actions;
mod amend;
mod balances;
mod cancel;
mod fees;
mod few;
mod fill_cap;
mod frozen;
mod index;
mod legs;
mod markets;
mod open_counts;
mod orders;
mod place;
mod pool;
mod queue;
mod release;
mod rows;
mod snapshot;
mod step;
mod stops;
#[cfg(test)]
mod tests;
mod triggered;

pub use actions::{Amend, CancelAll, CancelOrder, CancelTarget, PlaceOrder, PlaceStop};
pub use balances::BalanceError;
pub use fees::FeeInterval;
pub use fill_cap::{FillCap, MAX_FILLS_PER_ORDER};
pub use markets::{EngineMode, Market};
pub use orders::Order;
pub use snapshot::{
	decode_matcher_snapshot, encode_matcher_snapshot, MATCHER_SNAPSHOT_MAGIC,
	MATCHER_SNAPSHOT_VERSION,
};
pub use stops::Stop;

use crate::{
	hash::keccak256, market::MarketFault, AccountId, GroupId, Message, OrderId, Output, Return,
	Side, Source, Timestamp,
};
use clob_primitives::{AssetKind, Epoch, MarketConfig, MarketId, Root, Seq};
use legs::LegTally;
use pool::Pool;
use queue::TriggeredQueue;
use rows::Rows;
use scale_codec::{Decode, Encode, EncodeLike};
use std::collections::{BTreeMap, BTreeSet};

/// One record of a matcher's journal.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct MatcherRecord {
	/// Journal sequence number, strictly increasing by one per record.
	pub seq: Seq,
	/// Unix milliseconds assigned when the record was sequenced.
	pub timestamp: Timestamp,
	/// What happened.
	pub input: MatcherInput,
}

/// What a matcher reacts to.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub enum MatcherInput {
	/// A message from a ledger, which already checked the signer, the nonce, and the expiry.
	Message {
		/// The ledger record that sent it.
		source: Source,
		/// The message.
		message: Message,
	},
	/// The chain listed a market.
	MarketCreated {
		/// The new market.
		id: MarketId,
		/// Its trading rules.
		config: MarketConfig,
		/// The reference price until the first trade, in ticks.
		initial_price_ticks: u64,
	},
	/// The chain changed a market's rules. Its assets, tick size, and lot size are fixed.
	MarketUpdated {
		/// The market.
		id: MarketId,
		/// Its new trading rules.
		config: MarketConfig,
	},
	/// The chain changed the exchange mode. Ignored while frozen: only `Unfrozen` ends that.
	ModeChanged {
		/// The new mode.
		mode: EngineMode,
	},
	/// Fees of later fills go to this account.
	FeeAccountSet {
		/// The new fee account.
		account: AccountId,
	},
	/// Runs the stop at the head of the triggered queue as an order. Append these while
	/// [`Matcher::has_triggered`] holds and the exchange is active; other records may come in
	/// between. With an empty queue, or while the exchange is not active, it does nothing.
	RunTriggeredStop,
	/// The chain left frozen mode and started this epoch. Every order, stop, and fee of the old
	/// one is gone, with its money: the ledger takes the balances of the new one from the chain.
	/// Send it only after the ledger accepted the epoch, since the matcher checks only that the
	/// exchange is frozen.
	Unfrozen {
		/// The new epoch.
		epoch: Epoch,
	},
	/// Nothing but the seq and the time.
	Advance,
}

/// What one record caused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
	/// Events, in the order they happened.
	pub outputs: Vec<Output>,
	/// What goes back to the ledgers: one credit per `(account, asset)`, in that order, then
	/// the closed legs by `(account, market)`, then `Released` if the record was a
	/// `ReleaseFor`. A credit to a fee account holds the fees paid out with this record.
	pub returns: Vec<Return>,
}

/// A record the matcher cannot apply. It means the journal disagrees with the matcher's state,
/// or the matcher has a bug, with one exception: `Balance` with [`BalanceError::Overflow`] for
/// funds that would bring what the matcher holds of an asset above `u128::MAX` (see
/// [`Matcher`]). Every `Err` is fatal: the caller stops applying records and alerts. Replaying
/// the journal reproduces the same error at the same `seq`.
///
/// A record that is refused leaves the state as it was, `last_seq` included. Only an error
/// that shows a bug (`BookCorrupt`, or a balance that does not add up) can come after the
/// state changed, and then no snapshot of that state is read back.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MatcherError {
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
	/// `MarketCreated` or `MarketUpdated` with a config or price the chain would not accept.
	#[error("market {0} has an invalid config or price")]
	InvalidMarket(MarketId),
	/// `MarketUpdated` changes a field that is fixed at listing.
	#[error("market {0} update changes its assets, tick size, or lot size")]
	MarketChanged(MarketId),
	/// The book and the indexes of orders and stops disagree about this order or stop.
	#[error("the book and the indexes disagree about order or stop {0}")]
	BookCorrupt(OrderId),
	/// A balance change the state cannot take, such as funds that would bring what the
	/// matcher holds of an asset above `u128::MAX`.
	#[error(transparent)]
	Balance(#[from] BalanceError),
	/// An amount does not fit its type.
	#[error("arithmetic overflow")]
	Overflow,
	/// A message at or below the last one applied from its group.
	#[error("message {got} of group {from} is not after {applied}, the last one applied")]
	StaleMessage {
		/// The sending group.
		from: GroupId,
		/// The sender's seq of the last message applied.
		applied: Seq,
		/// The sender's seq of the refused message.
		got: Seq,
	},
	/// `Place` or `PlaceStop` with the nonce of an order or a stop of the account that is still
	/// open. A ledger lets each nonce through once.
	#[error("{account:?} already has an order or a stop open with nonce {nonce}")]
	NonceInUse {
		/// The account.
		account: AccountId,
		/// The nonce.
		nonce: u64,
	},
	/// `Unfrozen` while the exchange is not frozen.
	#[error("a new epoch needs the exchange to be frozen")]
	NotFrozen,
}

impl From<MarketFault> for MatcherError {
	fn from(fault: MarketFault) -> MatcherError {
		match fault {
			MarketFault::Invalid(id) => MatcherError::InvalidMarket(id),
			MarketFault::Changed(id) => MatcherError::MarketChanged(id),
		}
	}
}

/// The books, the stops, and the funds of both. Every collection is ordered, so the SCALE encoding,
/// and therefore `state_hash`, depends only on the state, never on history or hashing seeds.
///
/// Funds come in with a [`Message`] and leave as [`Return::Credit`]. After every record the
/// matcher holds only what open orders and stops lock and the fees not yet paid out, which leave
/// once per [`FeeInterval`].
///
/// List only assets whose whole supply fits `u128` in their smallest units. The matcher adds
/// up all it holds of an asset and refuses funds that would overflow that sum, so nothing
/// overflows in the middle of a match. The sum leaves out the free balances, which only the
/// ledger knows: with a larger supply, what the matcher returns may not fit the balance it goes
/// to, and that shows only when the ledger takes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Matcher {
	last_seq: Seq,
	last_timestamp: Timestamp,
	mode: EngineMode,
	fee_account: Option<AccountId>,
	markets: BTreeMap<MarketId, Market>,
	/// What each account has: its balances and the indexes of its resting orders and stops. The
	/// encoding has them apart, each in one collection for all accounts.
	rows: Rows,
	pool: Pool,
	orders: BTreeMap<OrderId, Order>,
	/// The seq of the last message applied from each group.
	applied: BTreeMap<GroupId, Seq>,
	/// Stop orders that have not run yet, pending or queued.
	stops: BTreeMap<OrderId, Stop>,
	/// The pending stops by `(market, side, trigger, id)`, for the trigger pass. A stop leaves
	/// it when it moves to `triggered`.
	stops_by_trigger: BTreeMap<(MarketId, Side, u64, OrderId), ()>,
	/// Triggered stops waiting to run, first in first out. Each is still in `stops` and still
	/// holds its lock and its leg.
	triggered: TriggeredQueue,
	/// Every stop in `stops` by market, so disabling a market finds its stops, pending and
	/// queued, without walking the others. Derived, so it is left out of the encoding.
	stops_by_market: BTreeSet<(MarketId, OrderId)>,
	/// Empty between records, also after one that failed.
	legs: LegTally,
	/// Whether the record being applied has changed anything yet, for an error after that. Not
	/// state: false between records, also after one that failed.
	changed: bool,
	/// Configuration of the journal, not state: left out of the encoding (and of
	/// `state_hash`). Whoever replays the records sets it with `with_fill_cap`.
	fill_cap: FillCap,
	/// Configuration like `fill_cap`. Whoever replays the records sets it with
	/// `with_fee_interval`.
	fee_interval: FeeInterval,
}

/// The state, field by field, with what the rows hold in the places it has in the format. `Stored`
/// in `snapshot` reads it.
impl Encode for Matcher {
	fn size_hint(&self) -> usize {
		[
			self.last_seq.size_hint(),
			self.last_timestamp.size_hint(),
			self.mode.size_hint(),
			self.fee_account.size_hint(),
			self.markets.size_hint(),
			self.rows.size_hint(),
			self.pool.accruals().size_hint(),
			self.orders.size_hint(),
			self.applied.size_hint(),
			self.stops.size_hint(),
			self.stops_by_trigger.size_hint(),
			self.triggered.size_hint(),
		]
		.into_iter()
		.fold(0, usize::saturating_add)
	}

	fn encode_to<O: scale_codec::Output + ?Sized>(&self, dest: &mut O) {
		// Names every field, so that a new one cannot be forgotten here.
		let Matcher {
			last_seq,
			last_timestamp,
			mode,
			fee_account,
			markets,
			rows,
			pool,
			orders,
			applied,
			stops,
			stops_by_trigger,
			triggered,
			stops_by_market: _,
			legs: _,
			changed: _,
			fill_cap: _,
			fee_interval: _,
		} = self;
		(last_seq, last_timestamp, mode, fee_account, markets).encode_to(dest);
		rows.encode_balances(dest);
		(pool.accruals(), orders).encode_to(dest);
		rows.encode_ids(dest);
		rows.encode_nonces(dest);
		(applied, stops, stops_by_trigger, triggered).encode_to(dest);
	}
}

impl EncodeLike for Matcher {}

impl Matcher {
	/// The same state with another fill cap. Set it before the first record: a matcher that
	/// replays a journal must match with the cap the journal was written with.
	pub fn with_fill_cap(self, fill_cap: FillCap) -> Matcher {
		Matcher { fill_cap, ..self }
	}

	/// The cap on the fills of one order.
	pub fn fill_cap(&self) -> FillCap {
		self.fill_cap
	}

	/// How often accrued fees are paid out.
	pub fn fee_interval(&self) -> FeeInterval {
		self.fee_interval
	}

	/// Applies one record. `record.seq` must be `last_seq() + 1` (so the first record is 1)
	/// and timestamps must not go backwards.
	pub fn apply(&mut self, record: &MatcherRecord) -> Result<Applied, MatcherError> {
		let expected = self.last_seq.checked_add(1).ok_or(MatcherError::Overflow)?;
		if record.seq != expected {
			return Err(MatcherError::SeqGap {
				expected,
				got: record.seq,
			});
		}
		if record.timestamp < self.last_timestamp {
			return Err(MatcherError::TimeWentBack {
				last: self.last_timestamp,
				got: record.timestamp,
			});
		}
		self.run(record).or_else(|error| {
			self.legs.clear();
			if std::mem::take(&mut self.changed) {
				self.spoil(record.seq);
			}
			self.pool.keep_free(&mut self.rows)?;
			Err(error)
		})
	}

	/// The rest of `apply`, for a record that comes next.
	fn run(&mut self, record: &MatcherRecord) -> Result<Applied, MatcherError> {
		let outputs = self.dispatch(record)?;
		self.trigger_stops(&outputs);
		self.release_due_fees(record.timestamp)?;
		let mut returns = Vec::new();
		// Room for the closed legs and a `Released` after the credits.
		let later = self.legs.len().saturating_add(1);
		self.pool.sweep(&mut returns, later)?;
		self.legs.take_closed(&mut returns)?;
		if let MatcherInput::Message {
			message: Message::ReleaseFor { withdraw_id, .. },
			..
		} = record.input
		{
			returns.push(Return::Released { withdraw_id });
		}
		self.last_seq = record.seq;
		self.last_timestamp = record.timestamp;
		self.changed = false;
		Ok(Applied { outputs, returns })
	}

	fn dispatch(&mut self, record: &MatcherRecord) -> Result<Vec<Output>, MatcherError> {
		match &record.input {
			MatcherInput::Message { source, message } => {
				return self.message(record.seq, *source, message);
			}
			MatcherInput::MarketCreated {
				id,
				config,
				initial_price_ticks,
			} => self.market_created(*id, config, *initial_price_ticks)?,
			MatcherInput::MarketUpdated { id, config } => return self.market_updated(*id, config),
			MatcherInput::ModeChanged { mode } => self.mode_changed(*mode),
			MatcherInput::FeeAccountSet { account } => self.fee_account = Some(*account),
			MatcherInput::RunTriggeredStop => return self.run_triggered_stop(record.seq),
			MatcherInput::Unfrozen { .. } => self.unfrozen()?,
			MatcherInput::Advance => {}
		}
		Ok(Vec::new())
	}

	/// Applies a message, which must be newer than the last one from its group.
	fn message(
		&mut self,
		seq: Seq,
		source: Source,
		message: &Message,
	) -> Result<Vec<Output>, MatcherError> {
		let applied = self.applied(source.from);
		if source.seq <= applied {
			return Err(MatcherError::StaleMessage {
				from: source.from,
				applied,
				got: source.seq,
			});
		}
		let outputs = self.step(step::acting(message)).message(seq, message)?;
		self.applied.insert(source.from, source.seq);
		Ok(outputs)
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

	/// The exchange mode, as the chain last reported it.
	pub fn mode(&self) -> EngineMode {
		self.mode
	}

	/// The account that fees of later fills go to; `None` before `FeeAccountSet`.
	pub fn fee_account(&self) -> Option<AccountId> {
		self.fee_account
	}

	/// The sender's seq of the last message applied from group `from`; 0 before the first.
	pub fn applied(&self, from: GroupId) -> Seq {
		self.applied.get(&from).copied().unwrap_or(0)
	}

	/// What the open orders and stops of `account` lock in `asset`.
	pub fn held(&self, account: &AccountId, asset: AssetKind) -> u128 {
		self.rows.get(account).map_or(0, |row| row.locked(asset))
	}

	/// The fees in `asset` that wait for `fee_account`.
	pub fn accrued(&self, fee_account: &AccountId, asset: AssetKind) -> u128 {
		self.pool.accrued(fee_account, asset)
	}

	/// What open orders and stops lock: every non-zero `(account, asset, amount)`, sorted by
	/// `(account, asset)`.
	pub fn locks(&self) -> impl Iterator<Item = (AccountId, AssetKind, u128)> + '_ {
		self.rows.locks()
	}

	/// The fees that wait: every non-zero `(fee account, asset, amount)`, sorted by
	/// `(fee account, asset)`.
	pub fn accruals(&self) -> impl Iterator<Item = (AccountId, AssetKind, u128)> + '_ {
		self.pool
			.accruals()
			.iter()
			.map(|((account, asset), amount)| (*account, *asset, *amount))
	}

	/// Market `id`, if listed.
	pub fn market(&self, id: MarketId) -> Option<&Market> {
		self.markets.get(&id)
	}

	/// Every listed market, by id.
	pub fn markets(&self) -> impl Iterator<Item = (MarketId, &Market)> {
		self.markets.iter().map(|(id, market)| (*id, market))
	}

	/// Resting order `id`, if it still rests.
	pub fn order(&self, id: OrderId) -> Option<&Order> {
		self.orders.get(&id)
	}

	/// Every resting order, by id.
	pub fn open_orders(&self) -> impl Iterator<Item = &Order> {
		self.orders.values()
	}
}
