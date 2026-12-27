//! What each account has open: its resting orders and stops by id and by nonce, and how many slots
//! of each market's open-order cap they hold.
//!
//! The counts are derived: they are the ids grouped by market. A record changes all three together:
//! [`Row::open`] adds an order or a stop, and [`Row::close`] and [`Row::pay_fill`] take one out.
//! Only [`Matcher::spoil`] breaks that, on purpose, after a record that failed halfway. The counts
//! are not part of the SCALE encoding, so reading a matcher from a snapshot counts again.

use super::{rows::Row, step::Step, Matcher, MatcherError};
use crate::{AccountId, Order, OrderId};
use clob_primitives::{AssetKind, MarketId};

impl Row {
	/// How many slots of the cap of `market` the account holds.
	pub(super) fn open_count(&self, market: MarketId) -> u32 {
		self.slots.get(market).copied().unwrap_or(0)
	}

	/// Takes one more slot of `market`. `None` if the count does not fit, and then nothing changes.
	pub(super) fn take_slot(&mut self, market: MarketId) -> Option<()> {
		let count = self.open_count(market).checked_add(1)?;
		self.slots.set(market, count);
		Some(())
	}

	/// Adds the resting order or stop `id`, which must not be here yet. On an error nothing changes.
	pub(super) fn open(
		&mut self,
		market: MarketId,
		id: OrderId,
		nonce: u64,
	) -> Result<(), MatcherError> {
		if self.ids.get(id).is_some() {
			return Err(MatcherError::BookCorrupt(id));
		}
		self.take_slot(market).ok_or(MatcherError::Overflow)?;
		self.ids.set(id, ());
		self.nonces.set(nonce, id);
		Ok(())
	}

	/// Takes the resting order or stop `id` out and gives its slot back. On an error nothing
	/// changes.
	pub(super) fn close(
		&mut self,
		market: MarketId,
		id: OrderId,
		nonce: u64,
	) -> Result<(), MatcherError> {
		if !self.lists(market, id, nonce) {
			return Err(MatcherError::BookCorrupt(id));
		}
		self.unlist(market, id, nonce);
		Ok(())
	}

	/// Takes out what [`Row::lists`] has found.
	fn unlist(&mut self, market: MarketId, id: OrderId, nonce: u64) {
		self.ids.remove(id);
		self.nonces.remove(nonce);
		match self.slots.get_mut(market) {
			Some(count) if *count > 1 => *count -= 1,
			_ => {
				self.slots.remove(market);
			}
		}
	}

	/// Whether the account has the resting order or stop `id` in both indexes and a slot for it.
	fn lists(&self, market: MarketId, id: OrderId, nonce: u64) -> bool {
		self.ids.get(id).is_some()
			&& self.nonces.get(nonce) == Some(id)
			&& self.slots.get(market).is_some()
	}

	/// Pays `amount` of `asset` for a fill of the resting `order`, out of what it locks, and closes
	/// the order if that was the `last` of it. On an error nothing changes.
	pub(super) fn pay_fill(
		&mut self,
		order: &Order,
		asset: AssetKind,
		amount: u128,
		last: bool,
	) -> Result<(), MatcherError> {
		let broken = last && !self.lists(order.market, order.id, order.nonce);
		// A lock that falls short is the first thing wrong, and `release` says so.
		if broken && self.locked(asset) >= amount {
			return Err(MatcherError::BookCorrupt(order.id));
		}
		self.release(asset, amount)?;
		if last {
			self.unlist(order.market, order.id, order.nonce);
		}
		Ok(())
	}
}

impl Matcher {
	/// How many slots of `market`'s open-order cap `account` holds: its resting orders and
	/// its stops. One map lookup, whatever the account has open.
	pub fn open_order_count(&self, account: &AccountId, market: MarketId) -> u32 {
		self.rows
			.get(account)
			.map_or(0, |row| row.open_count(market))
	}

	/// Panics unless the account indexes list exactly the resting orders and the stops, and
	/// the counts are those grouped by market, with no zero entry.
	#[cfg(test)]
	pub(super) fn assert_open_counts(&self) {
		use std::collections::{BTreeMap, BTreeSet};
		let orders = self.orders.values().map(|o| (o.account, o.market, o.id));
		let stops = self.stops.values().map(|s| (s.account, s.market, s.id));
		let mut by_account = BTreeSet::new();
		let mut counted = BTreeMap::new();
		for (account, market, id) in orders.chain(stops) {
			by_account.insert((account, id));
			*counted.entry((account, market)).or_insert(0) += 1;
		}
		assert!(self.rows.ids().eq(by_account), "orders and stops by id");
		let orders = self.orders.values().map(|o| ((o.account, o.nonce), o.id));
		let stops = self.stops.values().map(|s| ((s.account, s.nonce), s.id));
		let by_nonce: BTreeMap<_, _> = orders.chain(stops).collect();
		assert!(self.rows.nonces().eq(by_nonce), "orders and stops by nonce");
		assert_eq!(self.rows.open_counts(), counted, "counts differ");
	}
}

impl Step<'_> {
	/// Adds the resting order or stop `id` to the indexes of its account and takes its cap slot.
	/// It must not be in them yet.
	pub(super) fn index_open(
		&mut self,
		account: AccountId,
		market: MarketId,
		id: OrderId,
		nonce: u64,
	) -> Result<(), MatcherError> {
		self.held
			.change(&account, |row| row.open(market, id, nonce))?;
		self.legs.indexed(account, market)
	}

	/// Takes the resting order or stop `id` out of the indexes of its account and gives its cap
	/// slot back.
	pub(super) fn unindex_open(
		&mut self,
		account: AccountId,
		market: MarketId,
		id: OrderId,
		nonce: u64,
	) -> Result<(), MatcherError> {
		self.held
			.change(&account, |row| row.close(market, id, nonce))?;
		self.legs.unindexed(account, market)
	}
}
