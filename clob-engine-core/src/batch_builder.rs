//! The pure half of the settler: nets fills and withdraw answers into `settle_batch`
//! batches that pass `clob_primitives::check_shape` and the pallet's size limits.

use crate::{
	hash::{leaf_hash, merkle_root, root_of},
	AccountId, Fill, Output, Record,
};
use clob_primitives::{AssetKind, Batch, BatchId, Delta, Epoch, Root, Seq, WithdrawAnswer};
use scale_codec::Encode;
use std::collections::BTreeMap;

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
	/// `observe` got a record out of order.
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
	/// Resumes after the chain's `LastBatchId` and `LastSeq`. `epoch` is the engine's current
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

	/// Takes in one applied record and what the core emitted for it. Records must arrive
	/// in `seq` order with no gaps. A batch must never cover a record the journal could still
	/// lose, so either observe a record only once the journal has made it durable,
	/// or call `build` only right after a commit. An `EpochReset` drops the
	/// fills and withdraw answers of every pending record (they can no longer settle) but
	/// keeps the records, because the next batch must still cover their `seq` range.
	pub fn observe(&mut self, record: &Record, outputs: &[Output]) -> Result<(), BatchError> {
		let expected = self.next_seq.saturating_add(self.pending.len() as u64);
		if record.seq != expected {
			return Err(BatchError::SeqGap {
				expected,
				got: record.seq,
			});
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
				_ => {}
			}
		}
		self.pending.push(Pending {
			leaf: leaf_hash(&record.encode()),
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

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{hash::EMPTY_ROOT, Input, Side};
	use clob_primitives::check_shape;
	use proptest::prelude::*;

	mod window;

	const BASE: AssetKind = AssetKind::Asset(1);
	const QUOTE: AssetKind = AssetKind::Native;
	const LIMITS: BatchLimits = BatchLimits {
		max_deltas: 10_000,
		max_withdrawals: 256,
	};

	fn acct(n: u8) -> AccountId {
		AccountId([n; 20])
	}

	/// `taker` buys `lots` lots from `maker` at 50 ticks (100 base units per lot, 500 quote
	/// units per lot), each paying a fee of 1.
	fn fill(maker: u8, taker: u8, lots: u64) -> Fill {
		Fill {
			market: 0,
			base: BASE,
			quote: QUOTE,
			maker_order: 1,
			taker_order: 2,
			maker: acct(maker),
			taker: acct(taker),
			taker_side: Side::Buy,
			price_ticks: 50,
			qty_lots: lots,
			base_amount: 100 * u128::from(lots),
			quote_amount: 500 * u128::from(lots),
			maker_fee: 1,
			taker_fee: 1,
			fee_account: acct(9),
		}
	}

	fn record(seq: Seq) -> Record {
		Record {
			seq,
			timestamp: seq,
			input: Input::TreasurySet { account: acct(1) },
		}
	}

	fn answered(id: u64, paid: u128) -> Output {
		Output::WithdrawAnswered {
			id,
			account: acct(1),
			asset: QUOTE,
			requested: 10,
			paid,
		}
	}

	fn delta(account: u8, asset: AssetKind, amount: i128) -> Delta<AccountId> {
		Delta {
			account: acct(account),
			asset,
			amount,
		}
	}

	#[test]
	fn builds_nothing_when_nothing_is_pending() {
		let builder = BatchBuilder::new(0, 0, 0);
		assert_eq!(builder.build(LIMITS), Ok(vec![]));
	}

	#[test]
	fn nets_fills_into_sorted_conserved_deltas() {
		let mut builder = BatchBuilder::new(0, 0, 0);
		builder
			.observe(&record(1), &[Output::Fill(fill(1, 2, 2))])
			.unwrap();
		builder
			.observe(&record(2), &[Output::Fill(fill(2, 1, 2))])
			.unwrap();
		let batches = builder.build(LIMITS).unwrap();
		assert_eq!(batches.len(), 1);
		let batch = &batches[0];
		assert_eq!(check_shape(batch), Ok(()));
		// The two trades cancel out except for fees: each account paid 1 base and 1 quote.
		assert_eq!(
			batch.deltas,
			vec![
				delta(1, QUOTE, -1),
				delta(1, BASE, -1),
				delta(2, QUOTE, -1),
				delta(2, BASE, -1),
				delta(9, QUOTE, 2),
				delta(9, BASE, 2),
			]
		);
		assert_eq!((batch.seq_start, batch.seq_end, batch.batch_id), (1, 2, 1));
	}

	#[test]
	fn drops_keys_that_net_to_zero() {
		// Fee-free trades back and forth: accounts 1 and 2 end where they started, and the
		// fee account receives nothing.
		let free = |maker, taker| Fill {
			maker_fee: 0,
			taker_fee: 0,
			..fill(maker, taker, 2)
		};
		let mut builder = BatchBuilder::new(0, 0, 0);
		builder
			.observe(&record(1), &[Output::Fill(free(1, 2))])
			.unwrap();
		builder
			.observe(&record(2), &[Output::Fill(free(2, 1))])
			.unwrap();
		builder
			.observe(&record(3), &[Output::Fill(fill(3, 4, 1))])
			.unwrap();
		let batch = builder.build(LIMITS).unwrap().remove(0);
		assert_eq!(check_shape(&batch), Ok(()));
		assert_eq!(
			batch.deltas,
			vec![
				delta(3, QUOTE, 499),
				delta(3, BASE, -100),
				delta(4, QUOTE, -500),
				delta(4, BASE, 99),
				delta(9, QUOTE, 1),
				delta(9, BASE, 1),
			]
		);
	}

	#[test]
	fn lists_withdraw_answers_in_order_and_commits_to_inputs_and_fills() {
		let mut builder = BatchBuilder::new(3, 4, 10);
		let fills = [fill(1, 2, 1), fill(3, 2, 1)];
		builder
			.observe(
				&record(11),
				&[answered(7, 5), Output::Fill(fills[0].clone())],
			)
			.unwrap();
		builder
			.observe(
				&record(12),
				&[answered(8, 0), Output::Fill(fills[1].clone())],
			)
			.unwrap();
		let batch = builder.build(LIMITS).unwrap().remove(0);
		assert_eq!(
			(batch.epoch, batch.batch_id, batch.seq_start, batch.seq_end),
			(3, 5, 11, 12)
		);
		assert_eq!(
			batch.withdrawals,
			vec![
				WithdrawAnswer { id: 7, paid: 5 },
				WithdrawAnswer { id: 8, paid: 0 }
			]
		);
		let leaves = [
			leaf_hash(&record(11).encode()),
			leaf_hash(&record(12).encode()),
		];
		assert_eq!(batch.inputs_root, merkle_root(&leaves));
		assert_eq!(batch.fills_root, root_of(&fills));
	}

	#[test]
	fn a_batch_without_fills_has_the_empty_fills_root() {
		let mut builder = BatchBuilder::new(0, 0, 0);
		builder.observe(&record(1), &[]).unwrap();
		let batch = builder.build(LIMITS).unwrap().remove(0);
		assert!(batch.deltas.is_empty());
		assert_eq!(batch.fills_root, EMPTY_ROOT);
		assert_eq!(batch.inputs_root, leaf_hash(&record(1).encode()));
	}

	#[test]
	fn keeps_records_until_the_chain_settles_them() {
		let mut builder = BatchBuilder::new(0, 0, 0);
		builder.observe(&record(1), &[]).unwrap();
		let first = builder.build(LIMITS).unwrap().remove(0);
		// Building again before the chain settles gives the same batch.
		assert_eq!(builder.build(LIMITS).unwrap(), vec![first.clone()]);
		assert_eq!(builder.pending(), 1);
		builder.settled(first.batch_id, first.seq_end).unwrap();
		assert_eq!(builder.pending(), 0);
		builder.observe(&record(2), &[]).unwrap();
		builder.observe(&record(3), &[]).unwrap();
		let second = builder.build(LIMITS).unwrap().remove(0);
		assert_eq!(second.batch_id, first.batch_id + 1);
		assert_eq!(second.seq_start, first.seq_end + 1);
		assert_eq!(second.seq_end, 3);
		// The chain can settle part of what was observed: a batch built earlier ended at 2.
		builder.settled(second.batch_id, 2).unwrap();
		assert_eq!(builder.pending(), 1);
		let third = builder.build(LIMITS).unwrap().remove(0);
		assert_eq!((third.batch_id, third.seq_start, third.seq_end), (3, 3, 3));
	}

	#[test]
	fn settled_rejects_a_seq_outside_the_observed_range() {
		let mut builder = BatchBuilder::new(0, 4, 10);
		builder.observe(&record(11), &[]).unwrap();
		builder.observe(&record(12), &[]).unwrap();
		for last_seq in [9, 13] {
			assert_eq!(
				builder.settled(5, last_seq),
				Err(BatchError::SettledOutOfRange {
					last_seq,
					base: 10,
					observed: 12
				})
			);
		}
		assert_eq!(builder.pending(), 2);
	}

	#[test]
	fn rejects_a_seq_gap() {
		let mut builder = BatchBuilder::new(0, 0, 5);
		assert_eq!(
			builder.observe(&record(7), &[]),
			Err(BatchError::SeqGap {
				expected: 6,
				got: 7
			})
		);
	}

	#[test]
	fn splits_on_max_deltas() {
		let mut builder = BatchBuilder::new(0, 0, 0);
		// Each fill touches 6 keys; the fee account's two keys are shared.
		for (seq, (maker, taker)) in (1u64..).zip([(1, 2), (3, 4), (5, 6)]) {
			builder
				.observe(&record(seq), &[Output::Fill(fill(maker, taker, 1))])
				.unwrap();
		}
		let limits = BatchLimits {
			max_deltas: 10,
			..LIMITS
		};
		let batches = builder.build(limits).unwrap();
		assert_eq!(batches.len(), 2);
		assert_eq!((batches[0].seq_start, batches[0].seq_end), (1, 2));
		assert_eq!((batches[1].seq_start, batches[1].seq_end), (3, 3));
		assert_eq!((batches[0].batch_id, batches[1].batch_id), (1, 2));
		for batch in &batches {
			assert_eq!(check_shape(batch), Ok(()));
			assert!(batch.deltas.len() <= limits.max_deltas);
		}
	}

	#[test]
	fn splits_on_max_withdrawals() {
		let mut builder = BatchBuilder::new(0, 0, 0);
		for seq in 1..=5 {
			builder.observe(&record(seq), &[answered(seq, 1)]).unwrap();
		}
		let limits = BatchLimits {
			max_withdrawals: 2,
			..LIMITS
		};
		let sizes: Vec<_> = builder
			.build(limits)
			.unwrap()
			.iter()
			.map(|b| b.withdrawals.len())
			.collect();
		assert_eq!(sizes, vec![2, 2, 1]);
	}

	#[test]
	fn fails_without_changes_when_one_record_is_too_large() {
		let mut builder = BatchBuilder::new(0, 0, 0);
		builder
			.observe(&record(1), &[Output::Fill(fill(1, 2, 1))])
			.unwrap();
		let tiny = BatchLimits {
			max_deltas: 5,
			..LIMITS
		};
		assert_eq!(builder.build(tiny), Err(BatchError::RecordTooLarge(1)));
		assert_eq!(builder.pending(), 1);
		assert_eq!(builder.build(LIMITS).unwrap().len(), 1);
	}

	#[test]
	fn epoch_reset_drops_unsettled_effects_but_keeps_the_range() {
		let mut builder = BatchBuilder::new(0, 0, 0);
		builder
			.observe(&record(1), &[Output::Fill(fill(1, 2, 1)), answered(1, 3)])
			.unwrap();
		builder
			.observe(&record(2), &[Output::EpochReset { epoch: 1 }])
			.unwrap();
		builder
			.observe(&record(3), &[Output::Fill(fill(3, 4, 1))])
			.unwrap();
		let batch = builder.build(LIMITS).unwrap().remove(0);
		assert_eq!((batch.epoch, batch.seq_start, batch.seq_end), (1, 1, 3));
		assert!(batch.withdrawals.is_empty());
		assert!(batch.deltas.iter().all(|d| d.account != acct(1)));
		assert_eq!(batch.fills_root, root_of(&[fill(3, 4, 1)]));
	}

	#[test]
	fn an_epoch_reset_rebuilds_an_unsettled_batch_in_the_new_epoch() {
		let mut builder = BatchBuilder::new(0, 0, 0);
		builder
			.observe(&record(1), &[Output::Fill(fill(1, 2, 1)), answered(1, 3)])
			.unwrap();
		// Built, then frozen before the chain settled it.
		let stale = builder.build(LIMITS).unwrap().remove(0);
		assert_eq!((stale.epoch, stale.seq_start, stale.seq_end), (0, 1, 1));
		builder
			.observe(&record(2), &[Output::EpochReset { epoch: 1 }])
			.unwrap();
		let batch = builder.build(LIMITS).unwrap().remove(0);
		assert_eq!(
			(batch.epoch, batch.batch_id, batch.seq_start, batch.seq_end),
			(1, 1, 1, 2)
		);
		assert!(batch.deltas.is_empty() && batch.withdrawals.is_empty());
		assert_eq!(batch.fills_root, EMPTY_ROOT);
		assert_eq!(check_shape(&batch), Ok(()));
	}

	/// What one record emitted: its fills as `(maker, taker, lots)`, its withdraw answer
	/// count, and whether it reset the epoch.
	#[derive(Clone, Debug)]
	struct Spec {
		fills: Vec<(u8, u8, u64)>,
		answers: usize,
		reset: bool,
	}

	/// A builder resumed after `(last_batch_id, last_seq)` that observed one record per spec.
	/// Withdraw ids are unique across the run, and each reset moves to the next epoch.
	fn builder_from(last_batch_id: BatchId, last_seq: Seq, specs: &[Spec]) -> BatchBuilder {
		let mut builder = BatchBuilder::new(0, last_batch_id, last_seq);
		let mut epoch = 0;
		for (seq, spec) in (last_seq + 1..).zip(specs) {
			let mut outputs: Vec<Output> = spec
				.fills
				.iter()
				.map(|&(maker, taker, lots)| Output::Fill(fill(maker, taker, lots)))
				.collect();
			outputs.extend((0..spec.answers).map(|j| answered(seq * 4 + j as u64, 1)));
			if spec.reset {
				epoch += 1;
				outputs.push(Output::EpochReset { epoch });
			}
			builder.observe(&record(seq), &outputs).unwrap();
		}
		builder
	}

	/// Six records with fills, withdraw answers, and enough keys to need several batches
	/// under `max_deltas: 10`.
	fn mixed_specs() -> Vec<Spec> {
		[(1, 2), (3, 4), (5, 6), (1, 3), (2, 4), (5, 1)]
			.into_iter()
			.enumerate()
			.map(|(i, (maker, taker))| Spec {
				fills: vec![(maker, taker, 1 + i as u64)],
				answers: i % 2,
				reset: false,
			})
			.collect()
	}

	const SPLIT: BatchLimits = BatchLimits {
		max_deltas: 10,
		max_withdrawals: 256,
	};

	#[test]
	fn build_from_base_equals_build() {
		let builder = builder_from(4, 10, &mixed_specs());
		assert_eq!(builder.next_seq(), 11);
		for limits in [LIMITS, SPLIT] {
			let built = builder.build(limits).unwrap();
			assert!(!built.is_empty());
			assert_eq!(builder.build_from(5, 11, limits), Ok(built));
		}
		let empty = BatchBuilder::new(0, 4, 10);
		assert_eq!(empty.build_from(5, 11, LIMITS), empty.build(LIMITS));
	}

	#[test]
	fn build_from_mid_range_equals_settled_builder() {
		let specs = mixed_specs();
		let a = builder_from(4, 10, &specs);
		for (k, s) in (4u64..).zip(10u64..=16) {
			let mut b = builder_from(4, 10, &specs);
			b.settled(k, s).unwrap();
			assert_eq!(b.next_seq(), s + 1);
			for limits in [LIMITS, SPLIT] {
				let expected = b.build(limits).unwrap();
				assert_eq!(a.build_from(k + 1, s + 1, limits), Ok(expected), "s = {s}");
			}
		}
		// Building from a later start changes nothing: the full range still builds.
		assert_eq!(a.pending(), specs.len());
		assert_eq!(a.build_from(5, 11, LIMITS), a.build(LIMITS));
	}

	#[test]
	fn build_from_at_end_is_empty() {
		let builder = builder_from(4, 10, &mixed_specs());
		assert_eq!(builder.build_from(11, 17, LIMITS), Ok(vec![]));
		let empty = BatchBuilder::new(0, 4, 10);
		assert_eq!(empty.build_from(5, 11, LIMITS), Ok(vec![]));
	}

	#[test]
	fn build_from_below_first_is_start_settled() {
		let mut builder = builder_from(4, 10, &mixed_specs());
		assert_eq!(
			builder.build_from(5, 10, LIMITS),
			Err(BatchError::StartSettled {
				seq_start: 10,
				first: 11
			})
		);
		// After the chain finalizes through 13, a best-block view still at 12 is stale.
		builder.settled(6, 13).unwrap();
		assert_eq!(
			builder.build_from(6, 13, LIMITS),
			Err(BatchError::StartSettled {
				seq_start: 13,
				first: 14
			})
		);
		assert!(builder.build_from(7, 14, LIMITS).is_ok());
	}

	#[test]
	fn build_from_beyond_observed_is_start_beyond_journal() {
		let builder = builder_from(4, 10, &mixed_specs());
		for seq_start in [18, 100] {
			assert_eq!(
				builder.build_from(12, seq_start, LIMITS),
				Err(BatchError::StartBeyondJournal {
					seq_start,
					next: 17
				})
			);
		}
		let empty = BatchBuilder::new(0, 4, 10);
		assert_eq!(
			empty.build_from(5, 12, LIMITS),
			Err(BatchError::StartBeyondJournal {
				seq_start: 12,
				next: 11
			})
		);
	}

	#[test]
	fn build_from_keeps_epoch_reset_rule() {
		let mut builder = BatchBuilder::new(0, 0, 0);
		builder
			.observe(&record(1), &[Output::Fill(fill(1, 2, 1)), answered(1, 3)])
			.unwrap();
		builder
			.observe(&record(2), &[Output::Fill(fill(3, 4, 1)), answered(2, 3)])
			.unwrap();
		builder
			.observe(&record(3), &[Output::EpochReset { epoch: 1 }])
			.unwrap();
		builder
			.observe(&record(4), &[Output::Fill(fill(5, 6, 1))])
			.unwrap();
		let batch = builder.build_from(1, 2, LIMITS).unwrap().remove(0);
		assert_eq!(
			(batch.epoch, batch.batch_id, batch.seq_start, batch.seq_end),
			(1, 1, 2, 4)
		);
		// Record 2 came before the reset, so only record 4's fill settles.
		assert!(batch.withdrawals.is_empty());
		assert_eq!(batch.fills_root, root_of(&[fill(5, 6, 1)]));
		assert!(batch
			.deltas
			.iter()
			.all(|d| [acct(5), acct(6), acct(9)].contains(&d.account)));
		assert_eq!(check_shape(&batch), Ok(()));
	}

	fn spec() -> impl Strategy<Value = Spec> {
		(
			prop::collection::vec((1u8..7, 1u8..7, 1u64..5), 0..=2),
			0usize..=2,
			prop::bool::weighted(0.1),
		)
			.prop_map(|(fills, answers, reset)| Spec {
				fills,
				answers,
				reset,
			})
	}

	proptest! {
		#[test]
		fn build_from_batches_pass_check_shape(
			specs in prop::collection::vec(spec(), 0..40),
			last_batch_id in 0u64..50,
			last_seq in 0u64..100,
			start in any::<prop::sample::Index>(),
			next_batch_id in 1u64..1_000,
			max_deltas in 12usize..=30,
			max_withdrawals in 2usize..=6,
		) {
			let limits = BatchLimits { max_deltas, max_withdrawals };
			let builder = builder_from(last_batch_id, last_seq, &specs);
			let first = builder.next_seq();
			let next = first + specs.len() as u64;
			let seq_start = first + start.index(specs.len() + 1) as u64;
			let batches = builder.build_from(next_batch_id, seq_start, limits).unwrap();
			prop_assert_eq!(batches.is_empty(), seq_start == next);
			let mut expected_start = seq_start;
			for (batch, batch_id) in batches.iter().zip(next_batch_id..) {
				prop_assert_eq!(check_shape(batch), Ok(()));
				prop_assert!(batch.deltas.len() <= limits.max_deltas);
				prop_assert!(batch.withdrawals.len() <= limits.max_withdrawals);
				prop_assert_eq!(batch.batch_id, batch_id);
				prop_assert_eq!(batch.seq_start, expected_start);
				expected_start = batch.seq_end + 1;
			}
			prop_assert_eq!(expected_start, next);
			// The same batches as a builder the chain settled up to `seq_start - 1`.
			let mut settled = builder_from(last_batch_id, last_seq, &specs);
			settled.settled(next_batch_id - 1, seq_start - 1).unwrap();
			prop_assert_eq!(settled.build(limits), Ok(batches));
		}
	}
}
