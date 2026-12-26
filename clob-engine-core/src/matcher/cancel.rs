//! Cancelling resting orders.

use super::{Matcher, MatcherError};
use crate::{lock::lock_of, CancelReason, OrderId, Output};

impl Matcher {
	/// Cancels whatever is open under `id` and unlocks what it locked.
	pub(super) fn cancel_open(
		&mut self,
		id: OrderId,
		reason: CancelReason,
	) -> Result<Output, MatcherError> {
		self.cancel_order(id, reason)
	}

	/// Takes an open order off the book and unlocks what it still locked.
	fn cancel_order(&mut self, id: OrderId, reason: CancelReason) -> Result<Output, MatcherError> {
		let order = self.remove_order(id)?;
		let config = self
			.markets
			.get(&order.market)
			.ok_or(MatcherError::UnknownMarket(order.market))?
			.config;
		let (asset, amount) = lock_of(&config, order.side, order.price_ticks, order.remaining_lots)
			.ok_or(MatcherError::Overflow)?;
		self.pool.unlock(&order.account, asset, amount)?;
		Ok(Output::OrderCancelled {
			order_id: id,
			account: order.account,
			market: order.market,
			remaining_lots: order.remaining_lots,
			reason,
		})
	}
}
