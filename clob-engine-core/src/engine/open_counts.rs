//! The open-order cap counter: how many cap slots each account holds in each market.
//!
//! It is derived state. `by_account` holds every resting order and stop, and the counter is
//! that index grouped by market, kept in step by `index_open` and `unindex_open`, the only
//! two places that add to or take from `by_account`. It is not part of the SCALE encoding,
//! so the snapshot layout and `state_hash` do not know it exists; decoding an engine counts
//! the index again.

use super::{CoreError, Engine, FillCap};
use crate::{AccountId, OrderId};
use clob_primitives::MarketId;
use scale_codec::{Decode, Error, Input};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type OpenCounts = BTreeMap<(AccountId, MarketId), u32>;

impl Engine {
	/// How many slots of `market`'s open-order cap `account` holds: its resting orders plus
	/// its stops, pending or queued. One map lookup, whatever the account has open.
	///
	/// Named apart from `open_orders`, which iterates every resting order.
	pub(crate) fn open_order_count(&self, account: &AccountId, market: MarketId) -> u32 {
		self.open_counts
			.get(&(*account, market))
			.copied()
			.unwrap_or(0)
	}

	/// Adds the resting order or stop `id` to the account index and takes its cap slot.
	pub(super) fn index_open(
		&mut self,
		account: AccountId,
		market: MarketId,
		id: OrderId,
	) -> Result<(), CoreError> {
		if self.by_account.insert((account, id)) {
			let count = self.open_counts.entry((account, market)).or_insert(0);
			*count = count.checked_add(1).ok_or(CoreError::Overflow)?;
		}
		Ok(())
	}

	/// Takes the resting order or stop `id` out of the account index and gives its cap slot
	/// back. A pair that holds no slot any more has no entry.
	pub(super) fn unindex_open(
		&mut self,
		account: AccountId,
		market: MarketId,
		id: OrderId,
	) -> Result<(), CoreError> {
		if !self.by_account.remove(&(account, id)) {
			return Ok(());
		}
		let key = (account, market);
		match self.open_counts.get_mut(&key) {
			Some(count) if *count > 1 => *count -= 1,
			Some(_) => {
				self.open_counts.remove(&key);
			}
			None => return Err(CoreError::BookCorrupt(id)),
		}
		Ok(())
	}

	/// Empties the account index and every cap slot with it.
	pub(super) fn clear_open_index(&mut self) {
		self.by_account.clear();
		self.open_counts.clear();
	}

	/// The counter as the account index implies it: every indexed id that is a resting order
	/// or a stop, grouped by account and market.
	fn counted_open(&self) -> OpenCounts {
		let mut counts = OpenCounts::new();
		for (account, id) in &self.by_account {
			if let Ok((market, _)) = self.open_market_side(*id) {
				let count = counts.entry((*account, market)).or_insert(0);
				*count = count.saturating_add(1);
			}
		}
		counts
	}

	/// The count as it was read before the counter existed: a walk over all of the account's
	/// open orders and stops in every market.
	#[cfg(test)]
	pub(super) fn scanned_open_order_count(&self, account: &AccountId, market: MarketId) -> u32 {
		let count = self
			.by_account
			.range((*account, OrderId::MIN)..=(*account, OrderId::MAX))
			.filter(|(_, id)| {
				self.open_market_side(*id)
					.is_ok_and(|(in_market, _)| in_market == market)
			})
			.count();
		u32::try_from(count).unwrap_or(u32::MAX)
	}

	/// Panics unless the counter is exactly what the scan returns, for every pair either of
	/// them knows, and holds no zero entry.
	#[cfg(test)]
	pub(super) fn assert_open_counts(&self) {
		let counted = self.counted_open();
		assert_eq!(self.open_counts, counted, "counter differs from the index");
		for (account, market) in counted.keys() {
			assert_eq!(
				self.open_order_count(account, *market),
				self.scanned_open_order_count(account, *market),
				"{account:?} in market {market}"
			);
		}
		assert!(self.open_counts.values().all(|count| *count > 0));
		// The other derived index, checked on the same occasions: every stop by its market.
		let by_market: BTreeSet<_> = self
			.stops
			.values()
			.map(|stop| (stop.market, stop.id))
			.collect();
		assert_eq!(self.stops_by_market, by_market, "stops by market");
		// A stop is pending or queued, never both and never neither.
		for stop in self.stops.values() {
			let key = (stop.market, stop.side, stop.trigger_ticks, stop.id);
			assert_ne!(
				self.stops_by_trigger.contains_key(&key),
				self.triggered.contains(stop.id),
				"stop {} is pending or queued",
				stop.id
			);
		}
		assert_eq!(
			self.stops.len(),
			self.stops_by_trigger.len() + self.triggered.len()
		);
	}
}

/// Decodes the fields in the order `Encode` writes them, then builds the two the encoding
/// leaves out: the stops by market and the cap slots. Written by hand only for that last
/// step.
impl Decode for Engine {
	fn decode<I: Input>(input: &mut I) -> Result<Self, Error> {
		let mut engine = Engine {
			last_seq: Decode::decode(input)?,
			last_timestamp: Decode::decode(input)?,
			epoch: Decode::decode(input)?,
			mode: Decode::decode(input)?,
			treasury: Decode::decode(input)?,
			fee_account: Decode::decode(input)?,
			markets: Decode::decode(input)?,
			balances: Decode::decode(input)?,
			orders: Decode::decode(input)?,
			by_account: Decode::decode(input)?,
			by_nonce: Decode::decode(input)?,
			nonces: Decode::decode(input)?,
			payouts: Decode::decode(input)?,
			chain: Decode::decode(input)?,
			agents: Decode::decode(input)?,
			stops: Decode::decode(input)?,
			stops_by_trigger: Decode::decode(input)?,
			triggered: Decode::decode(input)?,
			stops_by_market: BTreeSet::new(),
			open_counts: OpenCounts::new(),
			fill_cap: FillCap::default(),
		};
		engine.stops_by_market = engine
			.stops
			.values()
			.map(|stop| (stop.market, stop.id))
			.collect();
		engine.open_counts = engine.counted_open();
		Ok(engine)
	}
}
