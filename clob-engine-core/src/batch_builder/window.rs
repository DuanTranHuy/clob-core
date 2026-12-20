//! `BatchBuilder::window`: the first batches from a start and how many the backlog needs,
//! without netting the whole backlog on every call.
//!
//! `build_from` cuts greedily, so where each batch from a given start ends never changes as
//! records arrive; only the last, unfilled one grows. `Cuts` keeps those ends for one start
//! (the anchor) and the netted keys of the unfilled chunk, and scans each record once. A
//! call from the anchor or from the start of a later chunk (the chain took the batches
//! before it) reuses them; any other start, other limits, and an `EpochReset` scan again
//! from the start, a bounded number of records per call. The batches are assembled from the
//! records exactly as `build_from` assembles them.

use super::{add, net_of, BatchBuilder, BatchError, BatchLimits, Chunk, Net};
use crate::AccountId;
use clob_primitives::{Batch, BatchId, Seq};
use std::collections::VecDeque;

/// The records a `window` call scans at most beyond the ones its batches need. A scan that
/// starts over (another start, an `EpochReset`) catches up this many records per call.
pub const CATCH_UP_RECORDS: usize = 4_096;

/// What `BatchBuilder::window` answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
	/// The first batches from the start, in order: `build_from`'s first `max_batches`.
	pub batches: Vec<Batch<AccountId>>,
	/// How many batches the records from the start need, `batches` included. With `exact`
	/// false it is a lower bound: the scan has not reached the last record yet.
	pub needed: usize,
	/// Whether `needed` is exact: the scan reached the last observed record.
	pub exact: bool,
}

/// A closed chunk: its last seq, and its distinct keys and withdraw answers, which bound
/// the batch's deltas from above and count its withdrawals.
#[derive(Clone, Copy)]
struct Cut {
	end: Seq,
	keys: usize,
	withdrawals: usize,
}

/// Where the batches from `anchor` end, as far as the scan has come.
pub(super) struct Cuts {
	/// The limits the cuts were made under; `None` until the first `window` call.
	limits: Option<BatchLimits>,
	/// The seq of the first chunk's first record.
	anchor: Seq,
	/// Every closed chunk, in order.
	ends: VecDeque<Cut>,
	/// The net of the open chunk: the scanned records after the last closed one.
	open: Net,
	open_withdrawals: usize,
	/// The next seq to scan.
	scanned: Seq,
	/// Why the scan stopped at `scanned`, until the cuts start over.
	failed: Option<BatchError>,
	/// Records scanned and records assembled into batches, for the tests.
	#[cfg(test)]
	pub(super) work: (u64, u64),
}

impl Cuts {
	pub(super) fn new(anchor: Seq) -> Cuts {
		Cuts {
			limits: None,
			anchor,
			ends: VecDeque::new(),
			open: Net::new(),
			open_withdrawals: 0,
			scanned: anchor,
			failed: None,
			#[cfg(test)]
			work: (0, 0),
		}
	}

	/// Forgets every cut: the scan starts over at `anchor`.
	fn reset(&mut self, anchor: Seq) {
		self.anchor = anchor;
		self.ends.clear();
		self.open.clear();
		self.open_withdrawals = 0;
		self.scanned = anchor;
		self.failed = None;
	}

	/// An `EpochReset` emptied every pending record, so every cut may move.
	pub(super) fn void(&mut self) {
		self.reset(self.anchor);
	}

	fn open_start(&self) -> Seq {
		self.ends
			.back()
			.map_or(self.anchor, |cut| cut.end.saturating_add(1))
	}

	/// The records before `first` are gone: an anchor among them moves up to `first`.
	pub(super) fn anchor_before(&mut self, first: Seq) {
		if self.anchor < first {
			self.anchor_at(first);
		}
	}

	/// Moves the anchor to `start`. The cuts after it stay when `start` begins a chunk;
	/// otherwise the scan starts over there.
	fn anchor_at(&mut self, start: Seq) {
		if start == self.anchor {
			return;
		}
		let before = start.saturating_sub(1);
		let index = self.ends.partition_point(|cut| cut.end < before);
		if start > self.anchor && self.ends.get(index).map(|cut| cut.end) == Some(before) {
			self.ends.drain(..=index);
			self.anchor = start;
		} else {
			self.reset(start);
		}
	}
}

impl BatchBuilder {
	/// The first `max_batches` batches `build_from(next_batch_id, seq_start, limits)` builds,
	/// byte for byte, and how many it builds in all. It fails as `build_from` does, except
	/// that `RecordTooLarge` and `Overflow` show only once the scan has reached the record.
	///
	/// The work is the records of the batches returned, plus each record scanned once per
	/// start (see the module docs), at most `CATCH_UP_RECORDS` of them beyond the batches per
	/// call. With `max_batches` 0 nothing is assembled. Like `build_from`, call it only when
	/// every observed record is committed.
	pub fn window(
		&mut self,
		next_batch_id: BatchId,
		seq_start: Seq,
		limits: BatchLimits,
		max_batches: usize,
	) -> Result<Window, BatchError> {
		self.window_while(next_batch_id, seq_start, limits, max_batches, |_, _| true)
	}

	/// `window`, stopping before the first batch that `fits` refuses; the first batch goes
	/// whatever `fits` says of it. `fits` is asked of every batch in order, before the batch
	/// is assembled, with an upper bound on its deltas (its distinct keys; those that net to
	/// zero make no delta) and its withdraw answers, so a caller with a budget pays for no
	/// batch it will not use.
	pub fn window_while(
		&mut self,
		next_batch_id: BatchId,
		seq_start: Seq,
		limits: BatchLimits,
		max_batches: usize,
		fits: impl FnMut(usize, usize) -> bool,
	) -> Result<Window, BatchError> {
		self.window_through(
			next_batch_id,
			seq_start,
			limits,
			max_batches,
			Seq::MAX,
			fits,
		)
	}

	/// `window_while`, with no batch past record `through`: the batches are those of a builder
	/// that observed the records only up to `through`, so the last one ends there once the
	/// scan has passed it. `needed` still counts the whole backlog. The off-host archive bounds
	/// settlement this way: the chain never settles a record that the archive lacks.
	pub fn window_through(
		&mut self,
		next_batch_id: BatchId,
		seq_start: Seq,
		limits: BatchLimits,
		max_batches: usize,
		through: Seq,
		mut fits: impl FnMut(usize, usize) -> bool,
	) -> Result<Window, BatchError> {
		let first = self.next_seq;
		let next = first.saturating_add(self.pending.len() as u64);
		if seq_start < first {
			return Err(BatchError::StartSettled { seq_start, first });
		}
		if seq_start > next {
			return Err(BatchError::StartBeyondJournal { seq_start, next });
		}
		if self.cuts.limits == Some(limits) {
			self.cuts.anchor_at(seq_start);
		} else {
			self.cuts.limits = Some(limits);
			self.cuts.reset(seq_start);
		}
		let mut spare = CATCH_UP_RECORDS;
		loop {
			if self.cuts.ends.len() >= max_batches {
				if spare == 0 {
					break;
				}
				spare -= 1;
			}
			if !self.scan_one(limits) {
				break;
			}
		}
		if let Some(error) = &self.cuts.failed {
			return Err(error.clone());
		}
		let exact = self.cuts.scanned == next;
		let open = self.cuts.scanned > self.cuts.open_start();
		// Records after the bound are scanned, so nothing at or below it can still join.
		let bounded = through < self.cuts.scanned.saturating_sub(1);
		// The open chunk is a batch only once nothing more can join it.
		let last = (open && (exact || bounded)).then(|| Cut {
			end: self.cuts.scanned.saturating_sub(1),
			keys: self.cuts.open.len(),
			withdrawals: self.cuts.open_withdrawals,
		});
		let cuts: Vec<Cut> = self
			.cuts
			.ends
			.iter()
			.copied()
			.chain(last)
			.take(max_batches)
			.collect();
		let mut batches = Vec::with_capacity(cuts.len());
		let mut start = self.cuts.anchor;
		for (cut, batch_id) in cuts.into_iter().zip(next_batch_id..) {
			if start > through || (!fits(cut.keys, cut.withdrawals) && !batches.is_empty()) {
				break;
			}
			// A chunk cut short is smaller than its bounds, so it fits where they do.
			let end = cut.end.min(through);
			batches.push(self.assemble_range(batch_id, start, end)?);
			start = end.saturating_add(1);
		}
		Ok(Window {
			batches,
			needed: self.cuts.ends.len() + usize::from(open || !exact),
			exact,
		})
	}

	/// After a record is observed: once `window` has run, scans it at once, and one more
	/// while the scan is behind, so the cuts catch up as records arrive.
	pub(super) fn cuts_follow(&mut self) {
		if let Some(limits) = self.cuts.limits {
			let _ = self.scan_one(limits) && self.scan_one(limits);
		}
	}

	/// Scans the record at `cuts.scanned` into the open chunk, closing the chunk first when
	/// the record does not fit: `build_from`'s loop body. False when every record is scanned
	/// or the scan has failed.
	fn scan_one(&mut self, limits: BatchLimits) -> bool {
		let cuts = &mut self.cuts;
		if cuts.failed.is_some() {
			return false;
		}
		let seq = cuts.scanned;
		let index = usize::try_from(seq.saturating_sub(self.next_seq)).unwrap_or(usize::MAX);
		let Some(pending) = self.pending.get(index) else {
			return false;
		};
		let own = match net_of(&pending.fills) {
			Ok(own) => own,
			Err(error) => {
				cuts.failed = Some(error);
				return false;
			}
		};
		if own.len() > limits.max_deltas || pending.withdrawals.len() > limits.max_withdrawals {
			cuts.failed = Some(BatchError::RecordTooLarge(seq));
			return false;
		}
		let new_keys = own
			.keys()
			.filter(|key| !cuts.open.contains_key(key))
			.count();
		let full = cuts.open.len() + new_keys > limits.max_deltas
			|| cuts.open_withdrawals + pending.withdrawals.len() > limits.max_withdrawals;
		if full && seq > cuts.open_start() {
			cuts.ends.push_back(Cut {
				end: seq.saturating_sub(1),
				keys: cuts.open.len(),
				withdrawals: cuts.open_withdrawals,
			});
			cuts.open.clear();
			cuts.open_withdrawals = 0;
		}
		for (key, amount) in own {
			if let Err(error) = add(&mut cuts.open, key, amount) {
				cuts.failed = Some(error);
				return false;
			}
		}
		cuts.open_withdrawals += pending.withdrawals.len();
		cuts.scanned = seq.saturating_add(1);
		#[cfg(test)]
		{
			cuts.work.0 += 1;
		}
		true
	}

	/// The batch over the pending records `start..=end`, netted as `build_from` nets a chunk.
	fn assemble_range(
		&mut self,
		batch_id: BatchId,
		start: Seq,
		end: Seq,
	) -> Result<Batch<AccountId>, BatchError> {
		let index = |seq: Seq| usize::try_from(seq.saturating_sub(self.next_seq)).unwrap_or(0);
		let chunk_start = index(start);
		let chunk_end = index(end).saturating_add(1).min(self.pending.len());
		let mut net = Net::new();
		for pending in &self.pending[chunk_start.min(chunk_end)..chunk_end] {
			for (key, amount) in net_of(&pending.fills)? {
				add(&mut net, key, amount)?;
			}
		}
		#[cfg(test)]
		{
			self.cuts.work.1 += (chunk_end - chunk_start.min(chunk_end)) as u64;
		}
		Ok(self.assemble(
			batch_id,
			Chunk {
				start: chunk_start.min(chunk_end),
				end: chunk_end,
				net,
			},
		))
	}
}
