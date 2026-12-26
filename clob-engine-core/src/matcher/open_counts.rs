//! The open-order cap counter: how many cap slots each account holds in each market.
//!
//! It is derived state. `by_account` holds every resting order and stop, and the counter is
//! that index grouped by market, kept in step by `index_open` and `unindex_open`, the only
//! two places that add to or take from `by_account`. It is not part of the SCALE encoding, so
//! decoding a matcher, at the end of this file, counts again.

use super::{legs::LegTally, FeeInterval, Matcher, MatcherError};
use crate::{AccountId, FillCap, OrderId};
use clob_primitives::MarketId;
use scale_codec::{Decode, Error, Input};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type OpenCounts = BTreeMap<(AccountId, MarketId), u32>;

impl Matcher {
	/// How many slots of `market`'s open-order cap `account` holds: its resting orders and
	/// its stops. One map lookup, whatever the account has open.
	pub fn open_order_count(&self, account: &AccountId, market: MarketId) -> u32 {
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
	) -> Result<(), MatcherError> {
		if self.by_account.insert((account, id)) {
			let count = self.open_counts.entry((account, market)).or_insert(0);
			*count = count.checked_add(1).ok_or(MatcherError::Overflow)?;
			self.legs.indexed(account, market)?;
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
	) -> Result<(), MatcherError> {
		if !self.by_account.remove(&(account, id)) {
			return Ok(());
		}
		self.legs.unindexed(account, market)?;
		let key = (account, market);
		match self.open_counts.get_mut(&key) {
			Some(count) if *count > 1 => *count -= 1,
			Some(_) => {
				self.open_counts.remove(&key);
			}
			None => return Err(MatcherError::BookCorrupt(id)),
		}
		Ok(())
	}

	/// Panics unless the account index lists exactly the resting orders and the stops, and
	/// the counter is that index grouped by market, with no zero entry.
	#[cfg(test)]
	pub(super) fn assert_open_counts(&self) {
		let orders = self.orders.values().map(|o| (o.account, o.market, o.id));
		let stops = self.stops.values().map(|s| (s.account, s.market, s.id));
		let mut by_account = BTreeSet::new();
		let mut counted = OpenCounts::new();
		for (account, market, id) in orders.chain(stops) {
			by_account.insert((account, id));
			*counted.entry((account, market)).or_insert(0) += 1;
		}
		assert_eq!(self.by_account, by_account, "orders and stops by account");
		assert_eq!(self.open_counts, counted, "counter differs from the index");
	}
}

/// Decodes the fields in the order `Encode` writes them, then builds the ones the encoding
/// leaves out and refuses a state no record could have left. The fill cap and the fee interval
/// are the defaults; set them before the next record.
impl Decode for Matcher {
	fn decode<I: Input>(input: &mut I) -> Result<Self, Error> {
		let mut matcher = Matcher {
			last_seq: Decode::decode(input)?,
			last_timestamp: Decode::decode(input)?,
			mode: Decode::decode(input)?,
			fee_account: Decode::decode(input)?,
			markets: Decode::decode(input)?,
			pool: Decode::decode(input)?,
			orders: Decode::decode(input)?,
			by_account: Decode::decode(input)?,
			by_nonce: Decode::decode(input)?,
			applied: Decode::decode(input)?,
			stops: Decode::decode(input)?,
			stops_by_trigger: Decode::decode(input)?,
			triggered: Decode::decode(input)?,
			stops_by_market: BTreeSet::new(),
			open_counts: OpenCounts::new(),
			legs: LegTally::default(),
			fill_cap: FillCap::default(),
			fee_interval: FeeInterval::default(),
		};
		matcher.check_state()?;
		let orders = matcher.orders.values().map(|o| (o.account, o.market));
		let stops = matcher.stops.values().map(|s| (s.account, s.market));
		for key in orders.chain(stops) {
			let count = matcher.open_counts.entry(key).or_insert(0);
			*count = count.checked_add(1).ok_or("the open orders overflow")?;
		}
		let stops = matcher.stops.values().map(|stop| (stop.market, stop.id));
		matcher.stops_by_market = stops.collect();
		Ok(matcher)
	}
}
