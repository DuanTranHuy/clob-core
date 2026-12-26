//! Counts the legs that finish while one record applies.
//!
//! The sender opens a leg for every order and stop it sends and keeps it open until the order
//! can never rest again, or the stop is gone.

use super::MatcherError;
use crate::{AccountId, Return};
use clob_primitives::MarketId;
use std::collections::BTreeMap;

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
}

/// The leg moves of the record being applied. Empty between records.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct LegTally {
	moves: BTreeMap<(AccountId, MarketId), Moves>,
}

impl LegTally {
	/// An order or a stop arrived.
	pub(super) fn opened(
		&mut self,
		account: AccountId,
		market: MarketId,
	) -> Result<(), MatcherError> {
		increment(&mut self.entry(account, market).opened)
	}

	/// An order or a stop entered the index of what is open.
	pub(super) fn indexed(
		&mut self,
		account: AccountId,
		market: MarketId,
	) -> Result<(), MatcherError> {
		increment(&mut self.entry(account, market).indexed)
	}

	/// An order or a stop left the index of what is open.
	pub(super) fn unindexed(
		&mut self,
		account: AccountId,
		market: MarketId,
	) -> Result<(), MatcherError> {
		increment(&mut self.entry(account, market).unindexed)
	}

	fn entry(&mut self, account: AccountId, market: MarketId) -> &mut Moves {
		self.moves.entry((account, market)).or_default()
	}

	/// Empties the tally into one `Closed` per `(account, market)` with a finished leg, in
	/// that order.
	pub(super) fn take_closed(&mut self) -> Result<Vec<Return>, MatcherError> {
		let mut closed = Vec::new();
		for ((account, market), moves) in std::mem::take(&mut self.moves) {
			let legs = moves.closed().ok_or(MatcherError::Overflow)?;
			if legs > 0 {
				closed.push(Return::Closed {
					account,
					market,
					legs,
				});
			}
		}
		Ok(closed)
	}
}

fn increment(count: &mut u32) -> Result<(), MatcherError> {
	*count = count.checked_add(1).ok_or(MatcherError::Overflow)?;
	Ok(())
}
