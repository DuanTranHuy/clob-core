//! The single-threaded account state machine. `Ledger::apply` takes records in `seq` order
//! and returns what happened. It never does I/O and never reads a clock.

mod agents;
mod chain;
mod decode;
mod frozen;
pub(crate) mod nonces;
mod orders;
mod returns;
#[cfg(test)]
mod tests;
mod withdraw;

pub use agents::AgentGrant;
pub use chain::ChainCursor;
pub use withdraw::{Payout, Waiting};

use crate::{rows::Rows, Available, Input, Record, Routes, MATCHER_GROUP};
use clob_engine_core::{
	hash::keccak256, market::MarketFault, AccountId, AgentId, BalanceError, EngineMode, GroupId,
	Message, Output, Timestamp,
};
use clob_primitives::{AssetKind, Epoch, MarketConfig, MarketId, Root, Seq, WithdrawId};
use scale_codec::{Encode, EncodeLike, Output as Sink};
use std::collections::BTreeMap;

/// How a ledger is set up. It is configuration of the journal, not state: it changes results,
/// so it is fixed for the life of a journal, and whoever stores the records must store it
/// beside them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerConfig {
	/// Which matcher group owns each market.
	pub routes: Routes,
	/// How many chain blocks a withdraw request waits for money that orders hold.
	pub withdraw_blocks: u32,
	/// The most requests that one `ChainBlock` record answers because they waited that long. The
	/// rest follow with later ones. A record cannot be split between settlement batches, so this
	/// must not be above the chain's limit of withdraw answers per batch; at 0, no wait would
	/// ever end.
	pub withdraw_answers: u32,
}

impl Default for LedgerConfig {
	fn default() -> LedgerConfig {
		LedgerConfig {
			routes: Routes::single(MATCHER_GROUP),
			withdraw_blocks: 20,
			withdraw_answers: 64,
		}
	}
}

/// A message for a matcher group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outbound {
	/// The group to send it to.
	pub to: GroupId,
	/// The message.
	pub message: Message,
}

/// What one record caused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Step {
	/// Events, in the order they happened.
	pub outputs: Vec<Output>,
	/// Messages for the matchers, in sending order.
	pub messages: Vec<Outbound>,
}

impl From<MarketFault> for LedgerError {
	fn from(fault: MarketFault) -> LedgerError {
		match fault {
			MarketFault::Invalid(id) => LedgerError::InvalidMarket(id),
			MarketFault::Changed(id) => LedgerError::MarketChanged(id),
		}
	}
}

/// A record the ledger cannot apply. Every variant means the journal disagrees with the
/// ledger's state (or the ledger has a bug), so an `Err` is fatal: the caller stops applying
/// records and alerts. An `Err` leaves the state as it was, `last_seq` included, and replaying
/// the journal reproduces the same error at the same `seq`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LedgerError {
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
	/// An input names a market that is not listed.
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
	/// `Withdrawn` or `WithdrawFailed` for a request with no open payout.
	#[error("withdraw request {0} is unknown")]
	UnknownWithdrawal(WithdrawId),
	/// `WithdrawRequested` for an id that still waits for its answer or whose payout is open.
	#[error("withdraw request {0} already exists")]
	DuplicateWithdrawal(WithdrawId),
	/// `WithdrawRejected` for a request that still waits for its answer or whose payout is open.
	/// The chain rejects only a request that was answered with zero.
	#[error("withdraw request {0} was rejected, but it is not answered with zero")]
	WrongRejection(WithdrawId),
	/// An input that only applies while the exchange is frozen.
	#[error("the input needs the exchange to be frozen")]
	NotFrozen,
	/// `Unfrozen` carries an epoch other than the ledger's epoch plus one.
	#[error("expected epoch {expected}, got {got}")]
	WrongEpoch {
		/// The epoch the ledger expects.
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
	/// `Returns` whose run starts at or below the last matcher record already applied.
	#[error("returns of group {from} start at {first}, but {applied} is already applied")]
	StaleReturns {
		/// The matcher group.
		from: GroupId,
		/// The last seq of that group already applied.
		applied: Seq,
		/// The first seq of the refused run.
		first: Seq,
	},
	/// `Returns` whose run ends before it starts.
	#[error("returns run from {first} to {last}")]
	InvalidRun {
		/// The run's first seq.
		first: Seq,
		/// The run's last seq.
		last: Seq,
	},
	/// `Returns` closes more legs than the account has open in the market.
	#[error("{closed} legs of {account:?} in market {market} closed, but {open} are open")]
	TooManyClosed {
		/// The account.
		account: AccountId,
		/// The market.
		market: MarketId,
		/// The legs open before this entry.
		open: u32,
		/// The legs the entry closes.
		closed: u32,
	},
	/// `Returns` with more than one released withdraw request. Each may make the ledger ask the
	/// next group, and a record sends a group at most one message.
	#[error("returns of group {from} release {released} requests, but a run ends at the first")]
	TooManyReleased {
		/// The matcher group.
		from: GroupId,
		/// How many requests the run releases.
		released: usize,
	},
}

/// The whole ledger state. Every collection is ordered, so the SCALE encoding, and therefore
/// `state_hash`, depends only on the state, never on history or hashing seeds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ledger {
	last_seq: Seq,
	last_timestamp: Timestamp,
	epoch: Epoch,
	mode: EngineMode,
	treasury: Option<AccountId>,
	fee_account: Option<AccountId>,
	markets: BTreeMap<MarketId, MarketConfig>,
	/// The free balances, the open legs, and the used nonces of every account.
	rows: Rows,
	agents: BTreeMap<AccountId, BTreeMap<AgentId, AgentGrant>>,
	/// The last matcher record whose returns are applied, per group.
	applied: BTreeMap<GroupId, Seq>,
	chain: Option<ChainCursor>,
	/// Requests answered with money, by id, until the chain reports what became of them.
	payouts: BTreeMap<WithdrawId, Payout>,
	/// Requests not answered yet, by id. An id is never in both maps.
	waiting: BTreeMap<WithdrawId, Waiting>,
	/// Configuration, not state: left out of the encoding (and of `state_hash`). Whoever
	/// replays the records sets it with `with_config`.
	config: LedgerConfig,
}

/// The rows are written as three maps: the free balances by `(account, asset)`, the nonce windows
/// by account, and, after the agent grants, the open legs by `(account, market)`.
impl Encode for Ledger {
	fn size_hint(&self) -> usize {
		[
			self.last_seq.size_hint(),
			self.last_timestamp.size_hint(),
			self.epoch.size_hint(),
			self.mode.size_hint(),
			self.treasury.size_hint(),
			self.fee_account.size_hint(),
			self.markets.size_hint(),
			self.rows.size_hint(),
			self.agents.size_hint(),
			self.applied.size_hint(),
			self.chain.size_hint(),
			self.payouts.size_hint(),
			self.waiting.size_hint(),
		]
		.into_iter()
		.fold(0, usize::saturating_add)
	}

	fn encode_to<O: Sink + ?Sized>(&self, dest: &mut O) {
		// Names every field, so that a new one cannot be forgotten here.
		let Ledger {
			last_seq,
			last_timestamp,
			epoch,
			mode,
			treasury,
			fee_account,
			markets,
			rows,
			agents,
			applied,
			chain,
			payouts,
			waiting,
			config: _,
		} = self;
		(last_seq, last_timestamp, epoch, mode).encode_to(dest);
		(treasury, fee_account, markets).encode_to(dest);
		rows.encode_balances(dest);
		rows.encode_windows(dest);
		agents.encode_to(dest);
		rows.encode_legs(dest);
		(applied, chain, payouts, waiting).encode_to(dest);
	}
}

impl EncodeLike for Ledger {}

impl Ledger {
	/// The same state with another configuration. Set it before the first record: a ledger
	/// that replays a journal needs the configuration the journal was written with.
	pub fn with_config(self, config: LedgerConfig) -> Ledger {
		Ledger { config, ..self }
	}

	/// How it is set up.
	pub fn config(&self) -> &LedgerConfig {
		&self.config
	}

	/// Applies one record. `record.seq` must be `last_seq() + 1` (so the first record is 1)
	/// and timestamps must not go backwards. An error leaves the ledger as it was.
	pub fn apply(&mut self, record: &Record) -> Result<Step, LedgerError> {
		self.apply_with(record, Vec::new())
	}

	/// `apply` with an empty buffer for the messages. A caller that hands the one of the last
	/// step back spares an allocation per record.
	pub(crate) fn apply_with(
		&mut self,
		record: &Record,
		messages: Vec<Outbound>,
	) -> Result<Step, LedgerError> {
		let expected = self.last_seq.checked_add(1).ok_or(LedgerError::Overflow)?;
		if record.seq != expected {
			return Err(LedgerError::SeqGap {
				expected,
				got: record.seq,
			});
		}
		if record.timestamp < self.last_timestamp {
			return Err(LedgerError::TimeWentBack {
				last: self.last_timestamp,
				got: record.timestamp,
			});
		}
		let chain = self.next_cursor(&record.input)?;
		let step = self.dispatch(record, messages)?;
		self.chain = chain;
		self.last_seq = record.seq;
		self.last_timestamp = record.timestamp;
		Ok(step)
	}

	/// Runs the input's handler. A handler that fails must not have changed anything.
	fn dispatch(&mut self, record: &Record, messages: Vec<Outbound>) -> Result<Step, LedgerError> {
		let mut step = Step {
			outputs: Vec::new(),
			messages,
		};
		match &record.input {
			Input::MarketCreated {
				id,
				config,
				initial_price_ticks,
				base_amount,
				quote_amount,
				base_credited,
				quote_credited,
			} => self.market_created(
				*id,
				config,
				*initial_price_ticks,
				(*base_amount, *quote_amount),
				(*base_credited, *quote_credited),
			)?,
			Input::MarketUpdated { id, config } => self.market_updated(*id, config)?,
			Input::Deposited { who, asset, amount } => self.deposited(who, *asset, *amount)?,
			Input::ModeChanged { mode } => self.mode_changed(*mode),
			Input::TreasurySet { account } => self.treasury = Some(*account),
			Input::FeeAccountSet { account } => self.fee_account = Some(*account),
			Input::ApproveAgent(approve) => {
				step.outputs = self.approve_agent(record.timestamp, approve);
			}
			Input::RevokeAgent(revoke) => {
				step.outputs = self.revoke_agent(record.timestamp, revoke);
			}
			Input::PlaceOrder(order) => self.place_order(record.timestamp, order, &mut step)?,
			Input::PlaceStop(stop) => self.place_stop(record.timestamp, stop, &mut step)?,
			Input::Amend(amend) => self.amend(record.timestamp, amend, &mut step)?,
			Input::CancelOrder(cancel) => self.cancel_order(record.timestamp, cancel, &mut step),
			Input::CancelAll(cancel) => self.cancel_all(record.timestamp, cancel, &mut step),
			Input::WithdrawRequested {
				id,
				who,
				asset,
				amount,
			} => step = self.withdraw_requested(*id, who, *asset, *amount)?,
			Input::Withdrawn { id } => self.withdrawn(*id)?,
			Input::WithdrawFailed { id } => self.withdraw_failed(*id)?,
			Input::WithdrawRejected { id } => self.withdraw_rejected(*id)?,
			Input::ChainBlock { number, .. } => step = self.end_waits(*number),
			Input::Returns(returns) => step = self.receive(returns)?,
			Input::EmergencyWithdrawn { who, asset, .. } => {
				self.emergency_withdrawn(who, *asset)?;
			}
			Input::Unfrozen { epoch, ledger } => {
				step.outputs.push(self.unfrozen(*epoch, ledger)?);
			}
			// Only a matcher knows which stops triggered. A settled batch only moves the cursor; it
			// is journalled for the projection.
			Input::RunTriggeredStop | Input::BatchSettled { .. } => {}
		}
		Ok(step)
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

	/// The account that fees go to; `None` before `FeeAccountSet`.
	pub fn fee_account(&self) -> Option<AccountId> {
		self.fee_account
	}

	/// The free balance of `account` in `asset`; zero if none.
	pub fn available(&self, account: &AccountId, asset: AssetKind) -> u128 {
		self.balances().get(account, asset)
	}

	/// Every free balance.
	pub fn balances(&self) -> Available<'_> {
		Available::new(&self.rows)
	}

	/// The rules of market `id`, if listed.
	pub fn market(&self, id: MarketId) -> Option<&MarketConfig> {
		self.markets.get(&id)
	}

	/// The rules of every listed market, by id.
	pub fn markets(&self) -> impl Iterator<Item = (MarketId, &MarketConfig)> {
		self.markets.iter().map(|(id, config)| (*id, config))
	}

	/// The cursor of the last `ChainBlock` marker; `None` before the first.
	pub fn chain_cursor(&self) -> Option<ChainCursor> {
		self.chain
	}
}
