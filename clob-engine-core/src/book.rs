//! One market's order book. Each side is a sorted set of keys whose ascending order is
//! price-time priority, so the best order is always the first key.

use crate::{OrderId, Side};
use clob_primitives::Seq;
use scale_codec::{Decode, Encode};
use std::collections::BTreeSet;

/// Priority key of a resting order. Asks rank by price ascending; bids by price
/// descending, stored as `!price` so both sides sort ascending. Ties go to the lower
/// `priority`: the seq of the record that put the order at the back of its level, which is
/// the record that placed it or the last amend that moved it. An order's id is the seq that
/// placed it, so an order nobody amended ranks by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Encode, Decode)]
pub(crate) struct BookKey {
	rank: u64,
	priority: Seq,
	id: OrderId,
}

impl BookKey {
	pub(crate) fn new(side: Side, price_ticks: u64, priority: Seq, id: OrderId) -> Self {
		let rank = match side {
			Side::Buy => !price_ticks,
			Side::Sell => price_ticks,
		};
		Self { rank, priority, id }
	}

	pub(crate) fn price(&self, side: Side) -> u64 {
		match side {
			Side::Buy => !self.rank,
			Side::Sell => self.rank,
		}
	}

	pub(crate) fn id(&self) -> OrderId {
		self.id
	}
}

/// One market's resting orders, bids and asks, each side in price-time priority.
#[derive(Clone, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub struct Book {
	bids: BTreeSet<BookKey>,
	asks: BTreeSet<BookKey>,
}

impl Book {
	fn side(&self, side: Side) -> &BTreeSet<BookKey> {
		match side {
			Side::Buy => &self.bids,
			Side::Sell => &self.asks,
		}
	}

	fn side_mut(&mut self, side: Side) -> &mut BTreeSet<BookKey> {
		match side {
			Side::Buy => &mut self.bids,
			Side::Sell => &mut self.asks,
		}
	}

	pub(crate) fn insert(&mut self, side: Side, price_ticks: u64, priority: Seq, id: OrderId) {
		self.side_mut(side)
			.insert(BookKey::new(side, price_ticks, priority, id));
	}

	/// Removes an order. Returns `false` if it was not on the book.
	pub(crate) fn remove(
		&mut self,
		side: Side,
		price_ticks: u64,
		priority: Seq,
		id: OrderId,
	) -> bool {
		self.side_mut(side)
			.remove(&BookKey::new(side, price_ticks, priority, id))
	}

	/// Best order on `side` as `(price_ticks, id)`.
	pub(crate) fn best(&self, side: Side) -> Option<(u64, OrderId)> {
		self.side(side)
			.first()
			.map(|key| (key.price(side), key.id()))
	}

	/// Orders on `side` in priority order, as `(price_ticks, id)`.
	pub fn iter(&self, side: Side) -> impl Iterator<Item = (u64, OrderId)> + '_ {
		self.side(side)
			.iter()
			.map(move |key| (key.price(side), key.id()))
	}

	/// Resting orders on both sides.
	pub fn len(&self) -> usize {
		self.bids.len() + self.asks.len()
	}

	/// Whether no order rests on either side.
	pub fn is_empty(&self) -> bool {
		self.bids.is_empty() && self.asks.is_empty()
	}

	pub(crate) fn clear(&mut self) {
		self.bids.clear();
		self.asks.clear();
	}
}

/// Whether an order on `side` at `limit` trades with a resting order at `resting`.
pub fn crosses(side: Side, limit: u64, resting: u64) -> bool {
	match side {
		Side::Buy => limit >= resting,
		Side::Sell => limit <= resting,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn asks_rank_low_price_then_early_id() {
		let mut book = Book::default();
		book.insert(Side::Sell, 11, 1, 1);
		book.insert(Side::Sell, 10, 3, 3);
		book.insert(Side::Sell, 10, 2, 2);
		assert_eq!(book.best(Side::Sell), Some((10, 2)));
		let order: Vec<_> = book.iter(Side::Sell).collect();
		assert_eq!(order, vec![(10, 2), (10, 3), (11, 1)]);
	}

	#[test]
	fn bids_rank_high_price_then_early_id() {
		let mut book = Book::default();
		book.insert(Side::Buy, 9, 1, 1);
		book.insert(Side::Buy, 10, 3, 3);
		book.insert(Side::Buy, 10, 2, 2);
		book.insert(Side::Buy, u64::MAX, 4, 4);
		let order: Vec<_> = book.iter(Side::Buy).collect();
		assert_eq!(order, vec![(u64::MAX, 4), (10, 2), (10, 3), (9, 1)]);
	}

	#[test]
	fn a_later_priority_ranks_behind_at_the_same_price() {
		let mut book = Book::default();
		// Order 1 was moved to the back of its level by record 5.
		book.insert(Side::Sell, 10, 5, 1);
		book.insert(Side::Sell, 10, 2, 2);
		book.insert(Side::Buy, 9, 5, 3);
		book.insert(Side::Buy, 9, 4, 4);
		let asks: Vec<_> = book.iter(Side::Sell).collect();
		assert_eq!(asks, vec![(10, 2), (10, 1)]);
		let bids: Vec<_> = book.iter(Side::Buy).collect();
		assert_eq!(bids, vec![(9, 4), (9, 3)]);
	}

	#[test]
	fn remove_and_clear() {
		let mut book = Book::default();
		book.insert(Side::Buy, 10, 1, 1);
		book.insert(Side::Sell, 12, 2, 2);
		assert_eq!(book.len(), 2);
		assert!(!book.remove(Side::Buy, 11, 1, 1));
		assert!(!book.remove(Side::Buy, 10, 2, 1));
		assert!(book.remove(Side::Buy, 10, 1, 1));
		assert_eq!(book.best(Side::Buy), None);
		book.clear();
		assert!(book.is_empty());
	}

	#[test]
	fn crossing_rules() {
		assert!(crosses(Side::Buy, 10, 10));
		assert!(crosses(Side::Buy, 11, 10));
		assert!(!crosses(Side::Buy, 9, 10));
		assert!(crosses(Side::Sell, 10, 10));
		assert!(crosses(Side::Sell, 9, 10));
		assert!(!crosses(Side::Sell, 11, 10));
	}
}
