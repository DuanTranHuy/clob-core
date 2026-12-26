//! Counts the legs that finish while one record applies.
//!
//! The sender opens a leg for every order and stop it sends and keeps it open until the order
//! can never rest again, or the stop is gone.

use super::MatcherError;
use crate::{AccountId, Return};
use clob_primitives::MarketId;

/// What one record did to the legs of one account in one market.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Moves {
	/// Orders and stops that arrived with the record.
	opened: u32,
	/// Orders and stops that entered the index of what is open.
	indexed: u32,
	/// Orders and stops that left it.
	unindexed: u32,
}

impl Moves {
	/// Every leg the record touched ends it either in the index or finished, so what arrived
	/// or left the index and did not go into it is finished.
	fn closed(self) -> Option<u32> {
		self.opened
			.checked_add(self.unindexed)?
			.checked_sub(self.indexed)
	}

	/// Both together. `None` on overflow.
	fn plus(self, other: Moves) -> Option<Moves> {
		Some(Moves {
			opened: self.opened.checked_add(other.opened)?,
			indexed: self.indexed.checked_add(other.indexed)?,
			unindexed: self.unindexed.checked_add(other.unindexed)?,
		})
	}
}

/// The leg moves of the record being applied. A buffer, not state: empty between records, and it
/// only keeps its capacity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct LegTally {
	/// In the order they happened, so a key may come more than once.
	moves: Vec<((AccountId, MarketId), Moves)>,
}

impl LegTally {
	/// An order or a stop arrived.
	pub(super) fn opened(
		&mut self,
		account: AccountId,
		market: MarketId,
	) -> Result<(), MatcherError> {
		self.add(account, market, |moves| &mut moves.opened)
	}

	/// An order or a stop entered the index of what is open.
	pub(super) fn indexed(
		&mut self,
		account: AccountId,
		market: MarketId,
	) -> Result<(), MatcherError> {
		self.add(account, market, |moves| &mut moves.indexed)
	}

	/// An order or a stop left the index of what is open.
	pub(super) fn unindexed(
		&mut self,
		account: AccountId,
		market: MarketId,
	) -> Result<(), MatcherError> {
		self.add(account, market, |moves| &mut moves.unindexed)
	}

	/// Counts one move, in the last entry if that is of the same key.
	fn add(
		&mut self,
		account: AccountId,
		market: MarketId,
		count: fn(&mut Moves) -> &mut u32,
	) -> Result<(), MatcherError> {
		let key = (account, market);
		if self.moves.last().map(|(last, _)| *last) != Some(key) {
			self.moves.push((key, Moves::default()));
		}
		if let Some((_, moves)) = self.moves.last_mut() {
			let count = count(moves);
			*count = count.checked_add(1).ok_or(MatcherError::Overflow)?;
		}
		Ok(())
	}

	/// Forgets the moves of a record that failed.
	pub(super) fn clear(&mut self) {
		self.moves.clear();
	}

	/// The most entries `take_closed` can add.
	pub(super) fn len(&self) -> usize {
		self.moves.len()
	}

	/// Empties the tally into one `Closed` per `(account, market)` with a finished leg, in
	/// that order, at the end of `returns`.
	pub(super) fn take_closed(&mut self, returns: &mut Vec<Return>) -> Result<(), MatcherError> {
		self.moves.sort_unstable_by_key(|(key, _)| *key);
		for entries in self.moves.chunk_by(|(a, _), (b, _)| a == b) {
			let [((account, market), _), ..] = *entries else {
				continue;
			};
			let legs = entries
				.iter()
				.try_fold(Moves::default(), |sum, (_, moves)| sum.plus(*moves))
				.and_then(Moves::closed)
				.ok_or(MatcherError::Overflow)?;
			if legs > 0 {
				returns.push(Return::Closed {
					account,
					market,
					legs,
				});
			}
		}
		self.moves.clear();
		Ok(())
	}
}
