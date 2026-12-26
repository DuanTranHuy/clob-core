//! The ledger and the matcher in one process, on one journal. A record goes through the
//! ledger, the matcher, and the ledger again in one step, so nothing is ever in transit
//! between records.

mod batches;
#[cfg(test)]
mod tests;

pub use batches::observe;

use crate::{Input, Ledger, LedgerConfig, LedgerError, Outbound, Record, Routes, Step};
use clob_engine_core::{
	hash::keccak256, AccountId, CancelAll, CancelOrder, FeeInterval, FillCap, GroupId, Matcher,
	MatcherError, MatcherInput, MatcherRecord, Message, OrderId, Output, Source, Stop, Timestamp,
};
use clob_primitives::{AssetKind, Root, Seq};
use std::collections::BTreeMap;

/// The group of the ledger in a [`Fused`].
pub const LEDGER_GROUP: GroupId = 0;
/// The group of the only matcher in a [`Fused`].
pub const MATCHER_GROUP: GroupId = 1;

/// A record [`Fused::apply`] cannot apply. Every variant is fatal: the caller stops applying
/// records and alerts, and replaying the journal reproduces the same error at the same `seq`.
///
/// `Ledger` and `ReturnsInJournal` refuse the record itself and leave the state as it was.
/// `Matcher`, `Returns`, and `Routing` come after the ledger applied the record. They mean a
/// corrupt journal, a bug, or an asset whose supply does not fit `u128` (see [`Matcher`]). The two
/// halves then disagree, so from there on the value answers every record with `Poisoned` and
/// cannot be stored as a snapshot. Go back to the last good snapshot.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FusedError {
	/// The ledger refused the record.
	#[error(transparent)]
	Ledger(#[from] LedgerError),
	/// The matcher refused what the ledger sent.
	#[error(transparent)]
	Matcher(#[from] MatcherError),
	/// The ledger refused what the matcher returned for the record.
	#[error("the ledger refused what the matcher returned: {0}")]
	Returns(#[source] LedgerError),
	/// The ledger sent more than one message for the record at this seq, or one to a group
	/// that does not exist here.
	#[error("record {0} does not send at most one message to the only matcher")]
	Routing(Seq),
	/// The record at this seq is an [`Input::Returns`]. Here returns apply with the record that
	/// caused them and are never journalled.
	#[error("record {0} holds returns, which a fused journal never does")]
	ReturnsInJournal(Seq),
	/// The record at this seq failed after the ledger applied it, so the two halves disagree.
	#[error("record {0} failed halfway, and nothing can be applied or stored after it")]
	Poisoned(Seq),
}

/// One [`Ledger`] and one [`Matcher`] that apply every record together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fused {
	ledger: Ledger,
	matcher: Matcher,
	/// The record that left the halves apart, if one did. Never stored: such a value has no
	/// snapshot.
	poisoned: Option<Seq>,
	/// Where the ledger puts its message. A buffer, not state: empty between records, and it only
	/// keeps its capacity.
	messages: Vec<Outbound>,
}

impl Fused {
	/// An empty exchange. The arguments are configuration of the journal, not state: they
	/// change results, so replay a journal with the values it was written with.
	pub fn new(fill_cap: FillCap, fee_interval: FeeInterval, withdraw_blocks: u32) -> Fused {
		Fused {
			ledger: Ledger::default().with_config(Fused::ledger_config(withdraw_blocks)),
			matcher: Matcher::default()
				.with_fill_cap(fill_cap)
				.with_fee_interval(fee_interval),
			poisoned: None,
			messages: Vec::new(),
		}
	}

	/// How the ledger of a fused exchange is set up.
	pub(crate) fn ledger_config(withdraw_blocks: u32) -> LedgerConfig {
		LedgerConfig {
			routes: Routes::single(MATCHER_GROUP),
			withdraw_blocks,
			// Nothing waits between the records of a fused exchange.
			..LedgerConfig::default()
		}
	}

	/// Joins two halves read from a snapshot, already configured, if they belong together.
	pub(crate) fn join(ledger: Ledger, matcher: Matcher) -> Result<Fused, &'static str> {
		ledger.check_joined(LEDGER_GROUP, &matcher, MATCHER_GROUP)?;
		Ok(Fused {
			ledger,
			matcher,
			poisoned: None,
			messages: Vec::new(),
		})
	}

	/// Applies one record: the ledger, then the matcher, then the matcher's returns. The
	/// outputs come in that order too. `record.seq` must be one more than the last one (so the
	/// first record is 1) and timestamps must not go backwards.
	///
	/// A record the ledger refuses changes nothing. After an error that comes later every record
	/// is refused; see [`FusedError`].
	pub fn apply(&mut self, record: &Record) -> Result<Vec<Output>, FusedError> {
		self.check_whole()?;
		if matches!(record.input, Input::Returns(_)) {
			return Err(FusedError::ReturnsInJournal(record.seq));
		}
		// After an error the buffer is simply gone.
		let messages = std::mem::take(&mut self.messages);
		let step = self.ledger.apply_with(record, messages)?;
		// The ledger is one record ahead now, until the matcher and its returns catch up.
		self.finish(record, step)
			.inspect_err(|_| self.poisoned = Some(record.seq))
	}

	/// The rest of `apply`, after the ledger took `record` and answered with `step`.
	fn finish(&mut self, record: &Record, step: Step) -> Result<Vec<Output>, FusedError> {
		let seq = record.seq;
		let Step {
			mut outputs,
			mut messages,
		} = step;
		let applied = self.matcher.apply(&MatcherRecord {
			seq,
			timestamp: record.timestamp,
			input: match only_message(seq, &messages)? {
				Some(message) => MatcherInput::Message {
					source: Source {
						from: LEDGER_GROUP,
						seq,
					},
					message,
				},
				None => forwarded(&record.input),
			},
		})?;
		messages.clear();
		self.messages = messages;
		append(&mut outputs, applied.outputs);
		let step = self
			.ledger
			.receive_record(MATCHER_GROUP, seq, &applied.returns)
			.map_err(FusedError::Returns)?;
		// A withdrawal asks one group at a time, and here there is no second one.
		if !step.messages.is_empty() {
			return Err(FusedError::Routing(seq));
		}
		append(&mut outputs, step.outputs);
		Ok(outputs)
	}

	/// The error of every later use, if an earlier record left the halves apart.
	pub(crate) fn check_whole(&self) -> Result<(), FusedError> {
		self.poisoned
			.map_or(Ok(()), |seq| Err(FusedError::Poisoned(seq)))
	}

	/// The ledger.
	pub fn ledger(&self) -> &Ledger {
		&self.ledger
	}

	/// The matcher.
	pub fn matcher(&self) -> &Matcher {
		&self.matcher
	}

	/// The cap on the fills of one order, as given to [`Fused::new`] or to the decoder.
	pub fn fill_cap(&self) -> FillCap {
		self.matcher.fill_cap()
	}

	/// How often fees are paid out, as given to [`Fused::new`] or to the decoder.
	pub fn fee_interval(&self) -> FeeInterval {
		self.matcher.fee_interval()
	}

	/// The `withdraw_blocks` given to [`Fused::new`] or to the decoder.
	pub fn withdraw_blocks(&self) -> u32 {
		self.ledger.config().withdraw_blocks
	}

	/// Everything `account` owns of `asset`: free, held by open orders and stops, and, for a fee
	/// account, the fees not paid out yet. `None` on overflow.
	pub fn total(&self, account: &AccountId, asset: AssetKind) -> Option<u128> {
		self.ledger
			.available(account, asset)
			.checked_add(self.matcher.held(account, asset))?
			.checked_add(self.matcher.accrued(account, asset))
	}

	/// Every `(account, asset)` with a non-zero amount, in key order:
	/// `(account, asset, available, held)`. Unpaid fee accruals count as `held` of their fee
	/// account.
	pub fn balances(&self) -> impl Iterator<Item = (AccountId, AssetKind, u128, u128)> + '_ {
		let mut merged: BTreeMap<_, (u128, u128)> = BTreeMap::new();
		for (account, asset, amount) in self.ledger.balances().iter() {
			merged.entry((account, asset)).or_default().0 = amount;
		}
		for (account, asset, amount) in self.matcher.locks().chain(self.matcher.accruals()) {
			let held = &mut merged.entry((account, asset)).or_default().1;
			// Never saturates: the matcher keeps all it holds of an asset within `u128`.
			*held = held.saturating_add(amount);
		}
		merged
			.into_iter()
			.map(|((account, asset), (available, held))| (account, asset, available, held))
	}

	/// Keccak-256 of the ledger's state hash followed by the matcher's.
	pub fn state_hash(&self) -> Root {
		keccak256(&[self.ledger.state_hash(), self.matcher.state_hash()].concat())
	}

	/// Whether a triggered stop waits to run. The sequencer appends
	/// [`Input::RunTriggeredStop`] records, a bounded number between two other records, while
	/// this holds and the exchange is active.
	pub fn has_triggered(&self) -> bool {
		self.matcher.has_triggered()
	}

	/// How many triggered stops wait to run.
	pub fn triggered_len(&self) -> usize {
		self.matcher.triggered_len()
	}

	/// Whether stop `id` is triggered and waits to run.
	pub fn is_triggered(&self, id: OrderId) -> bool {
		self.matcher.is_triggered(id)
	}

	/// Stop `id`, if it has not run yet.
	pub fn stop(&self, id: OrderId) -> Option<&Stop> {
		self.matcher.stop(id)
	}

	/// Every stop that has not run yet, pending or queued, by id.
	pub fn open_stops(&self) -> impl Iterator<Item = &Stop> {
		self.matcher.open_stops()
	}

	/// The `CancelRejected` a `CancelOrder` record stamped `now` would answer, or `None` when it
	/// would cancel. A rejected cancel changes no balance, order, or nonce, so a sequencer may
	/// answer it from here and write no record: a signed cancel has no nonce or expiry of its
	/// own, and a copy sent again for ever must not grow the journal.
	pub fn cancel_rejection(&self, now: Timestamp, cancel: &CancelOrder) -> Option<Output> {
		let reason = self
			.ledger
			.signer_rejection(&cancel.account, &cancel.signer, now);
		let refused = reason.is_some()
			|| self.ledger.open_legs(&cancel.account, cancel.market) == 0
			|| self.matcher.cancel_target(cancel).is_none();
		refused.then_some(Output::CancelRejected {
			account: cancel.account,
			target: cancel.target,
			reason,
		})
	}

	/// The `CancelRejected` a `CancelAll` record stamped `now` would answer, or `None` when it
	/// would spend its nonce and cancel. Like [`Fused::cancel_rejection`], it needs no record.
	pub fn cancel_all_rejection(&self, now: Timestamp, cancel: &CancelAll) -> Option<Output> {
		self.ledger.cancel_all_rejection(now, cancel)
	}
}

/// Adds `more` at the end of `outputs`, and takes it over as it is if there is nothing yet.
fn append(outputs: &mut Vec<Output>, more: Vec<Output>) {
	if outputs.is_empty() {
		*outputs = more;
	} else {
		outputs.extend(more);
	}
}

/// The one message a record may send, if it sent any.
fn only_message(seq: Seq, messages: &[Outbound]) -> Result<Option<Message>, FusedError> {
	match messages {
		[] => Ok(None),
		[Outbound {
			to: MATCHER_GROUP,
			message,
		}] => Ok(Some(*message)),
		_ => Err(FusedError::Routing(seq)),
	}
}

/// What the matcher sees of a record that sends it no message: the chain inputs it needs too,
/// the turn of a triggered stop, or just that time moved on.
fn forwarded(input: &Input) -> MatcherInput {
	match *input {
		Input::MarketCreated {
			id,
			config,
			initial_price_ticks,
			..
		} => MatcherInput::MarketCreated {
			id,
			config,
			initial_price_ticks,
		},
		Input::MarketUpdated { id, config } => MatcherInput::MarketUpdated { id, config },
		Input::ModeChanged { mode } => MatcherInput::ModeChanged { mode },
		Input::FeeAccountSet { account } => MatcherInput::FeeAccountSet { account },
		Input::RunTriggeredStop => MatcherInput::RunTriggeredStop,
		Input::Unfrozen { epoch, .. } => MatcherInput::Unfrozen { epoch },
		// Only the ledger needs these. A user input gets here when the ledger answered it
		// alone. Listed one by one, so that a new variant does not compile until it is placed.
		Input::Deposited { .. }
		| Input::TreasurySet { .. }
		| Input::PlaceOrder(_)
		| Input::CancelOrder(_)
		| Input::WithdrawRequested { .. }
		| Input::Withdrawn { .. }
		| Input::WithdrawFailed { .. }
		| Input::EmergencyWithdrawn { .. }
		| Input::ChainBlock { .. }
		| Input::WithdrawRejected { .. }
		| Input::BatchSettled { .. }
		| Input::CancelAll(_)
		| Input::ApproveAgent(_)
		| Input::RevokeAgent(_)
		| Input::Amend(_)
		| Input::PlaceStop(_)
		| Input::Returns(_) => MatcherInput::Advance,
	}
}
