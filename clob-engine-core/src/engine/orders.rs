//! The order index: the books plus lookups by id, by account, and by nonce.

use super::{CoreError, Engine, Order};
use crate::{base_units, quote_units, CancelReason, OrderId, Output, Side};
use clob_primitives::{AssetKind, MarketConfig, MarketId};

/// What an order on `side` at `price_ticks` locks for `lots` lots: quote for a buy, base for
/// a sell. `None` on overflow.
pub(super) fn lock_of(
	config: &MarketConfig,
	side: Side,
	price_ticks: u64,
	lots: u64,
) -> Option<(AssetKind, u128)> {
	match side {
		Side::Buy => Some((config.quote, quote_units(config, price_ticks, lots)?)),
		Side::Sell => Some((config.base, base_units(config, lots)?)),
	}
}

impl Engine {
	/// Puts an order on its book and in every index. Its funds must already be locked.
	pub(super) fn rest_order(&mut self, order: Order) -> Result<(), CoreError> {
		let market = self
			.markets
			.get_mut(&order.market)
			.ok_or(CoreError::UnknownMarket(order.market))?;
		market
			.book
			.insert(order.side, order.price_ticks, order.priority, order.id);
		self.index_open(order.account, order.market, order.id)?;
		self.by_nonce.insert((order.account, order.nonce), order.id);
		self.orders.insert(order.id, order);
		Ok(())
	}

	/// Takes an order off its book and out of every index. Unlocks nothing.
	pub(super) fn remove_order(&mut self, id: OrderId) -> Result<Order, CoreError> {
		let order = self.orders.remove(&id).ok_or(CoreError::BookCorrupt(id))?;
		let on_book = self.markets.get_mut(&order.market).is_some_and(|market| {
			market
				.book
				.remove(order.side, order.price_ticks, order.priority, id)
		});
		if !on_book {
			return Err(CoreError::BookCorrupt(id));
		}
		self.unindex_open(order.account, order.market, id)?;
		self.by_nonce.remove(&(order.account, order.nonce));
		Ok(order)
	}

	/// The market and side of the resting order or stop `id`. The account and nonce indexes
	/// hold both kinds, so every walk over them resolves ids here.
	pub(super) fn open_market_side(&self, id: OrderId) -> Result<(MarketId, Side), CoreError> {
		if let Some(order) = self.orders.get(&id) {
			return Ok((order.market, order.side));
		}
		self.stops
			.get(&id)
			.map(|stop| (stop.market, stop.side))
			.ok_or(CoreError::BookCorrupt(id))
	}

	/// Cancels the resting order or stop `id` and unlocks what it locked.
	pub(super) fn cancel_open(
		&mut self,
		id: OrderId,
		reason: CancelReason,
	) -> Result<Output, CoreError> {
		if self.orders.contains_key(&id) {
			self.cancel_order(id, reason)
		} else {
			self.cancel_stop(id, reason)
		}
	}
}
