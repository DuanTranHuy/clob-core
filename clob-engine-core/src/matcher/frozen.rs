//! The epoch that ends frozen mode.

use super::{pool::Pool, Matcher, MatcherError};
use crate::EngineMode;

impl Matcher {
	/// Starts a new epoch: drops every order, stop, and book, all money held for them, the fees
	/// that wait, and the watermarks of the senders, whose streams start again. Nothing goes
	/// back, since the ledger takes its balances from the chain. Markets, reference prices, and
	/// the fee account stay. The ledger checked the epoch. Unless frozen it is refused, since it
	/// would wipe books that still trade.
	pub(super) fn unfrozen(&mut self) -> Result<(), MatcherError> {
		if self.mode != EngineMode::Frozen {
			return Err(MatcherError::NotFrozen);
		}
		self.orders.clear();
		self.by_account.clear();
		self.open_counts.clear();
		self.by_nonce.clear();
		self.stops.clear();
		self.stops_by_trigger.clear();
		self.stops_by_market.clear();
		self.triggered.clear();
		for market in self.markets.values_mut() {
			market.book.clear();
		}
		self.pool = Pool::default();
		self.applied.clear();
		self.mode = EngineMode::Active;
		Ok(())
	}
}
