//! The pure half of the settler: nets fills and withdraw answers into `settle_batch`
//! batches that pass `clob_primitives::check_shape` and the pallet's size limits.

use crate::{
	hash::{merkle_root, root_of},
	AccountId, Fill, Output,
};
use clob_primitives::{AssetKind, Batch, BatchId, Delta, Epoch, Root, Seq, WithdrawAnswer};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;
mod window;

use window::Cuts;
pub use window::{Window, CATCH_UP_RECORDS};

/// Per-batch caps, the chain's limits on one settlement batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchLimits {
	/// Most deltas one batch may carry.
	pub max_deltas: usize,
	/// Most withdraw answers one batch may carry.
	pub max_withdrawals: usize,
}

/// Why the builder refused a record, a settlement, or a build.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BatchError {
	/// A record was observed out of order.
	#[error("expected record {expected}, got {got}")]
	SeqGap {
		/// The seq the builder expected next.
		expected: Seq,
		/// The seq it got.
		got: Seq,
	},
	/// One record needs more deltas or withdraw answers than a whole batch may carry.
	#[error("record {0} alone exceeds the batch limits")]
	RecordTooLarge(Seq),
	/// A netted delta does not fit `i128`.
	#[error("a delta does not fit in i128")]
	Overflow,
	/// `settled` named a seq before the settled base or after the last observed record.
	#[error("settled seq {last_seq} is outside the observed records {base}..={observed}")]
	SettledOutOfRange {
		/// The seq given to `settled`.
		last_seq: Seq,
		/// The last seq already settled.
		base: Seq,
		/// The last seq observed.
		observed: Seq,
	},
	/// The records before `first` were already settled and dropped: the caller's chain view
	/// is older than the builder's (a benign race).
	#[error("batch start {seq_start} is before the first unsettled record {first}")]
	StartSettled {
		/// The requested start.
		seq_start: Seq,
		/// The first unsettled record.
		first: Seq,
	},
	/// The chain settled records up to `seq_start - 1`, but this journal observed only up to
	/// `next - 1`.
	#[error("batch start {seq_start} is beyond the next unobserved record {next}")]
	StartBeyondJournal {
		/// The requested start.
		seq_start: Seq,
		/// The next record the builder has not observed.
		next: Seq,
	},
}

type Net = BTreeMap<(AccountId, AssetKind), i128>;

/// What one journal record contributes to a batch.
struct Pending {
	leaf: Root,
	fills: Vec<Fill>,
	withdrawals: Vec<WithdrawAnswer>,
}

/// Records `start..end` of `pending` and their netted deltas.
struct Chunk {
	start: usize,
	end: usize,
	net: Net,
}

/// Collects every applied record the chain has not settled yet.
pub struct BatchBuilder {
	epoch: Epoch,
	/// The chain's `LastBatchId + 1`.
	next_batch_id: BatchId,
	/// The chain's `LastSeq + 1`, the seq of `pending[0]`.
	next_seq: Seq,
	pending: Vec<Pending>,
	/// What `window` remembers between calls.
	cuts: Cuts,
}

/// Adds `amount` to `net[key]`. Zero amounts add no key.
fn add(net: &mut Net, key: (AccountId, AssetKind), amount: i128) -> Result<(), BatchError> {
	if amount == 0 {
		return Ok(());
	}
	let entry = net.entry(key).or_default();
	*entry = entry.checked_add(amount).ok_or(BatchError::Overflow)?;
	Ok(())
}

fn net_of(fills: &[Fill]) -> Result<Net, BatchError> {
	let mut net = Net::new();
	for fill in fills {
		for (account, asset, amount) in fill.deltas().ok_or(BatchError::Overflow)? {
			add(&mut net, (account, asset), amount)?;
		}
	}
	Ok(net)
}

impl BatchBuilder {
	/// Resumes after the chain's `LastBatchId` and `LastSeq`. `epoch` is the exchange's current
	/// epoch: an `EpochReset` among the records observed next overrides it, and otherwise the
	/// epoch has not changed since `last_seq`.
	pub fn new(epoch: Epoch, last_batch_id: BatchId, last_seq: Seq) -> Self {
		Self {
			epoch,
			next_batch_id: last_batch_id.saturating_add(1),
			next_seq: last_seq.saturating_add(1),
			pending: Vec::new(),
			cuts: Cuts::new(last_seq.saturating_add(1)),
		}
	}

	/// Number of records observed and not yet settled.
	pub fn pending(&self) -> usize {
		self.pending.len()
	}

	/// The seq of the first unsettled record: the `LastSeq + 1` that `new` or `settled` was
	/// given.
	pub fn next_seq(&self) -> Seq {
		self.next_seq
	}

	/// The chain's finalized `LastBatchId` and `LastSeq` (or the values re-read after an
	/// ordering rejection). Drops the records up to `last_seq`; the next batch is
	/// `last_batch_id + 1` from `last_seq + 1`. Never moves backwards: records already dropped
	/// can only be rebuilt by replaying the journal.
	pub fn settled(&mut self, last_batch_id: BatchId, last_seq: Seq) -> Result<(), BatchError> {
		let base = self.next_seq.saturating_sub(1);
		let observed = base.saturating_add(self.pending.len() as u64);
		if last_seq < base || last_seq > observed {
			return Err(BatchError::SettledOutOfRange {
				last_seq,
				base,
				observed,
			});
		}
		let covered = (last_seq - base) as usize;
		self.pending = self.pending.split_off(covered);
		self.next_seq = last_seq.saturating_add(1);
		self.next_batch_id = last_batch_id.saturating_add(1);
		self.cuts.anchor_before(self.next_seq);
		Ok(())
	}

	/// Takes in one applied record: its `seq`, its `inputs_root` leaf (the
	/// [`leaf_hash`](crate::hash::leaf_hash) of its SCALE encoding), and what the core emitted
	/// for it. Records must arrive in `seq` order with no gaps; one that does not is refused and
	/// changes nothing. A batch must never cover a record the journal could still lose, so
	/// either observe a record only once the journal has made it durable, or call `build` only
	/// right after a commit. An `EpochReset` drops the fills and withdraw answers of every
	/// pending record (they can no longer settle) but keeps the records, because the next batch
	/// must still cover their `seq` range.
	pub fn observe_leaf(
		&mut self,
		seq: Seq,
		leaf: Root,
		outputs: &[Output],
	) -> Result<(), BatchError> {
		let expected = self.next_seq.saturating_add(self.pending.len() as u64);
		if seq != expected {
			return Err(BatchError::SeqGap { expected, got: seq });
		}
		let mut fills = Vec::new();
		let mut withdrawals = Vec::new();
		for output in outputs {
			match output {
				Output::Fill(fill) => fills.push(fill.clone()),
				Output::WithdrawAnswered { id, paid, .. } => {
					withdrawals.push(WithdrawAnswer {
						id: *id,
						paid: *paid,
					});
				}
				Output::EpochReset { epoch } => {
					self.epoch = *epoch;
					for pending in &mut self.pending {
						pending.fills.clear();
						pending.withdrawals.clear();
					}
					self.cuts.void();
				}
				// No money moves on the chain for these. Listed one by one, so that a new variant
				// does not compile until it is placed.
				Output::OrderAccepted { .. }
				| Output::OrderRejected { .. }
				| Output::OrderRested { .. }
				| Output::OrderCancelled { .. }
				| Output::CancelRejected { .. }
				| Output::CancelledAll { .. }
				| Output::AgentApproved { .. }
				| Output::AgentRevoked { .. }
				| Output::AgentRejected { .. }
				| Output::Amended { .. }
				| Output::AmendRejected { .. }
				| Output::StopPlaced { .. }
				| Output::StopCancelled { .. }
				| Output::StopRejected { .. }
				| Output::StopTriggered { .. } => {}
			}
		}
		self.pending.push(Pending {
			leaf,
			fills,
			withdrawals,
		});
		self.cuts_follow();
		Ok(())
	}

	/// Builds batches covering every pending record from the finalized `LastSeq + 1`:
	/// `build_from(next_batch_id, next_seq(), limits)`.
	pub fn build(&self, limits: BatchLimits) -> Result<Vec<Batch<AccountId>>, BatchError> {
		self.build_from(self.next_batch_id, self.next_seq, limits)
	}

	/// Builds batches covering the pending records from `seq_start` on, in order, with
	/// consecutive ids from `next_batch_id`. The settler passes the best block's
	/// `LastBatchId + 1` and `LastSeq + 1`, while `settled` moves only with finalized state,
	/// so a reorg never drops a record early. A batch is cut before the record that would
	/// push it past a limit; the delta count is bounded by distinct `(account, asset)` keys,
	/// an upper bound on the non-zero deltas. Changes nothing: until `settled` drops records,
	/// calling it again rebuilds the same batches (in the new epoch after an `EpochReset`).
	///
	/// Fails with `StartSettled` when `seq_start` is below `next_seq()`, with
	/// `StartBeyondJournal` when it is past the next unobserved record, and with
	/// `RecordTooLarge` if one record alone exceeds a limit. A `seq_start` equal to the next
	/// unobserved record builds nothing.
	///
	/// Call it only when every observed record is committed. If the chain
	/// settled a batch over records a crash then lost, the journal would end before
	/// `LastSeq` and only a freeze and unfreeze would recover.
	pub fn build_from(
		&self,
		next_batch_id: BatchId,
		seq_start: Seq,
		limits: BatchLimits,
	) -> Result<Vec<Batch<AccountId>>, BatchError> {
		let first = self.next_seq;
		let next = first.saturating_add(self.pending.len() as u64);
		if seq_start < first {
			return Err(BatchError::StartSettled { seq_start, first });
		}
		if seq_start > next {
			return Err(BatchError::StartBeyondJournal { seq_start, next });
		}
		// At most `pending.len()`, which is a `usize`.
		let skip = (seq_start - first) as usize;
		let mut chunks = Vec::new();
		let mut current = Chunk {
			start: skip,
			end: skip,
			net: Net::new(),
		};
		let mut withdrawals = 0;
		for (i, pending) in self.pending.iter().enumerate().skip(skip) {
			let seq = self.next_seq.saturating_add(i as u64);
			let own = net_of(&pending.fills)?;
			if own.len() > limits.max_deltas || pending.withdrawals.len() > limits.max_withdrawals {
				return Err(BatchError::RecordTooLarge(seq));
			}
			let new_keys = own
				.keys()
				.filter(|key| !current.net.contains_key(key))
				.count();
			let full = current.net.len() + new_keys > limits.max_deltas
				|| withdrawals + pending.withdrawals.len() > limits.max_withdrawals;
			if full && current.end > current.start {
				let next = Chunk {
					start: i,
					end: i,
					net: Net::new(),
				};
				chunks.push(std::mem::replace(&mut current, next));
				withdrawals = 0;
			}
			for (key, amount) in own {
				add(&mut current.net, key, amount)?;
			}
			withdrawals += pending.withdrawals.len();
			current.end = i + 1;
		}
		if current.end > current.start {
			chunks.push(current);
		}

		Ok(chunks
			.into_iter()
			.zip(next_batch_id..)
			.map(|(chunk, batch_id)| self.assemble(batch_id, chunk))
			.collect())
	}

	fn assemble(&self, batch_id: BatchId, chunk: Chunk) -> Batch<AccountId> {
		let records = &self.pending[chunk.start..chunk.end];
		let leaves: Vec<Root> = records.iter().map(|r| r.leaf).collect();
		let fills: Vec<&Fill> = records.iter().flat_map(|r| &r.fills).collect();
		Batch {
			epoch: self.epoch,
			batch_id,
			seq_start: self.next_seq.saturating_add(chunk.start as u64),
			seq_end: self.next_seq.saturating_add(chunk.end as u64 - 1),
			deltas: chunk
				.net
				.into_iter()
				.filter(|(_, amount)| *amount != 0)
				.map(|((account, asset), amount)| Delta {
					account,
					asset,
					amount,
				})
				.collect(),
			withdrawals: records
				.iter()
				.flat_map(|r| r.withdrawals.iter().copied())
				.collect(),
			inputs_root: merkle_root(&leaves),
			fills_root: root_of(&fills),
		}
	}
}
