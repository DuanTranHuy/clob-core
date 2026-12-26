//! The order index: the books plus lookups by id, by account, and by nonce.

use super::{Matcher, MatcherError};
use crate::{Order, OrderId};

impl Matcher {
	/// Puts an order on its book and in every index. Its funds must already be locked.
	pub(super) fn rest_order(&mut self, order: Order) -> Result<(), MatcherError> {
		let market = self
			.markets
			.get_mut(&order.market)
			.ok_or(MatcherError::UnknownMarket(order.market))?;
		market
			.book
			.insert(order.side, order.price_ticks, order.priority, order.id);
		self.index_open(order.account, order.market, order.id)?;
		self.by_nonce.insert((order.account, order.nonce), order.id);
		self.orders.insert(order.id, order);
		Ok(())
	}

	/// Takes an order off its book and out of every index. Unlocks nothing.
	pub(super) fn remove_order(&mut self, id: OrderId) -> Result<Order, MatcherError> {
		let order = self
			.orders
			.remove(&id)
			.ok_or(MatcherError::BookCorrupt(id))?;
		let on_book = self.markets.get_mut(&order.market).is_some_and(|market| {
			market
				.book
				.remove(order.side, order.price_ticks, order.priority, id)
		});
		if !on_book {
			return Err(MatcherError::BookCorrupt(id));
		}
		self.unindex_open(order.account, order.market, id)?;
		self.by_nonce.remove(&(order.account, order.nonce));
		Ok(order)
	}
}
