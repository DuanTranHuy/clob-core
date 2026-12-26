//! The order index: the books plus lookups by id, by account, and by nonce.

use super::{Matcher, MatcherError};
use crate::{AccountId, OrderId, Side, TimeInForce};
use clob_primitives::{MarketId, Seq};
use scale_codec::{Decode, Encode};

/// A resting order. Its locked funds are always `lock_of(config, side, price_ticks,
/// remaining_lots)`. An amend may change `price_ticks`, `remaining_lots`, and `priority`;
/// nothing else changes while it rests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Order {
	/// The seq of the record that placed it.
	pub id: OrderId,
	/// The account that owns it.
	pub account: AccountId,
	/// The market it rests in.
	pub market: MarketId,
	/// Its side.
	pub side: Side,
	/// Its limit price in ticks.
	pub price_ticks: u64,
	/// The unfilled quantity in lots.
	pub remaining_lots: u64,
	/// The signed nonce it was placed with.
	pub nonce: u64,
	/// Its place in the queue at its price: the seq of the record that placed it, or of the
	/// last amend that sent it to the back.
	pub priority: Seq,
	/// GTC or post-only, as placed; no other order rests. An amend checks it.
	pub tif: TimeInForce,
}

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
		self.unindex_nonce(order.account, order.nonce, id)?;
		Ok(order)
	}

	/// Takes the order or stop `id` out of the nonce index.
	pub(super) fn unindex_nonce(
		&mut self,
		account: AccountId,
		nonce: u64,
		id: OrderId,
	) -> Result<(), MatcherError> {
		if self.by_nonce.remove(&(account, nonce)) != Some(id) {
			return Err(MatcherError::BookCorrupt(id));
		}
		Ok(())
	}
}
