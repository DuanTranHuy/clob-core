//! Stop orders: `Message::PlaceStop`, the stop indexes, and dropping stops. A stop waits off
//! the book, holding its lock, until the market trades through its trigger; `triggered` has
//! what happens then.

use super::{step::Step, Matcher, MatcherError};
use crate::{
	lock::{locked_asset, stop_is_well_formed, stop_lock},
	AccountId, CancelReason, OrderId, Output, PlaceStop, RejectReason, Side, StopKind,
};
use clob_primitives::{AssetKind, MarketId};
use scale_codec::{Decode, Encode};

/// A stop order that has not run yet: pending, or triggered and queued. `locked` never
/// changes while it waits, and is in the market's quote for a buy and its base for a sell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Stop {
	/// From the same sequence as order ids: the seq of the record that placed it.
	pub id: OrderId,
	/// The account that placed it.
	pub account: AccountId,
	/// The market it trades in.
	pub market: MarketId,
	/// The side of the order it becomes.
	pub side: Side,
	/// What it becomes when it triggers.
	pub kind: StopKind,
	/// The trade price, in ticks, that triggers it.
	pub trigger_ticks: u64,
	/// The limit price of a stop-limit; 0 for a stop-market.
	pub price_ticks: u64,
	/// Quantity in lots.
	pub qty_lots: u64,
	/// The signed nonce of the `PlaceStop`.
	pub nonce: u64,
	/// A sell locks `qty_lots` of base. A stop-limit buy locks quote for `qty_lots` at
	/// `price_ticks`, as a limit buy does. A stop-market buy locks quote for `qty_lots` at the
	/// highest buy price the band allows around `trigger_ticks`.
	pub locked: u128,
}

impl Step<'_> {
	/// Places `stop` as stop `id`, paid by the funds that came with it, which the pool already
	/// holds as available. What the stop does not lock stays available for the sweep. A refused
	/// stop is an `OrderRejected`, like a refused order.
	pub(super) fn place_stop(
		&mut self,
		id: OrderId,
		stop: &PlaceStop,
	) -> Result<Vec<Output>, MatcherError> {
		let lock = match self.check_stop(stop) {
			Ok((asset, locked)) if self.pool.available(&stop.account, asset)? < locked => {
				Err(RejectReason::InsufficientBalance)
			}
			checked => checked,
		};
		let (asset, locked) = match lock {
			Ok(lock) => lock,
			Err(reason) => {
				return Ok(vec![Output::OrderRejected {
					account: stop.account,
					nonce: stop.nonce,
					reason,
				}]);
			}
		};
		self.pool
			.lock(&mut self.held, &stop.account, asset, locked)?;
		let placed = Stop {
			id,
			account: stop.account,
			market: stop.market,
			side: stop.side,
			kind: stop.kind,
			trigger_ticks: stop.trigger_ticks,
			price_ticks: stop.price_ticks,
			qty_lots: stop.qty_lots,
			nonce: stop.nonce,
			locked,
		};
		self.stops.insert(id, placed);
		self.stops_by_market.insert((placed.market, id));
		self.stops_by_trigger
			.insert((placed.market, placed.side, placed.trigger_ticks, id), ());
		self.index_open(placed.account, placed.market, id, placed.nonce)?;
		Ok(vec![Output::StopPlaced { stop: placed }])
	}

	/// Every check but the last, whether the funds cover the lock, in the order the spec lists
	/// them: the shared ones, the shape, the trigger, the cap, and the lock. Returns what the
	/// stop locks.
	fn check_stop(&self, stop: &PlaceStop) -> Result<(AssetKind, u128), RejectReason> {
		let (market, _) = self.trading(stop.market)?;
		let config = market.config;
		if !stop_is_well_formed(&config, stop) {
			return Err(RejectReason::InvalidOrder);
		}
		let reference = market.reference_price_ticks;
		let satisfied = match stop.side {
			Side::Buy => stop.trigger_ticks <= reference,
			Side::Sell => stop.trigger_ticks >= reference,
		};
		if satisfied {
			return Err(RejectReason::StopWouldTrigger);
		}
		let open = self
			.held
			.read(&stop.account, |row| row.open_count(stop.market));
		if open >= config.max_open_orders {
			return Err(RejectReason::TooManyOpenOrders);
		}
		stop_lock(&config, stop).ok_or(RejectReason::Overflow)
	}

	/// Takes a pending or queued stop out of every index and the triggered queue. Unlocks
	/// nothing. The queue finds the stop by id, so this costs the same wherever the stop waits
	/// and however long the queue is.
	pub(super) fn take_stop(&mut self, id: OrderId) -> Result<Stop, MatcherError> {
		let stop = self
			.stops
			.remove(&id)
			.ok_or(MatcherError::BookCorrupt(id))?;
		*self.changed = true;
		if !self.stops_by_market.remove(&(stop.market, id)) {
			return Err(MatcherError::BookCorrupt(id));
		}
		// A stop is in the trigger index while pending and in the queue once triggered.
		let key = (stop.market, stop.side, stop.trigger_ticks, id);
		if self.stops_by_trigger.remove(&key).is_none() && !self.triggered.remove(id) {
			return Err(MatcherError::BookCorrupt(id));
		}
		self.unindex_open(stop.account, stop.market, id, stop.nonce)?;
		Ok(stop)
	}

	/// `take_stop`, and unlocks what the stop locked.
	pub(super) fn remove_stop(&mut self, id: OrderId) -> Result<Stop, MatcherError> {
		let stop = self.take_stop(id)?;
		let config = self
			.markets
			.get(&stop.market)
			.ok_or(MatcherError::UnknownMarket(stop.market))?
			.config;
		let asset = locked_asset(&config, stop.side);
		self.pool
			.unlock(&mut self.held, &stop.account, asset, stop.locked)?;
		Ok(stop)
	}

	/// Cancels a pending or queued stop and unlocks what it locked.
	pub(super) fn cancel_stop(
		&mut self,
		id: OrderId,
		reason: CancelReason,
	) -> Result<Output, MatcherError> {
		let stop = self.remove_stop(id)?;
		Ok(Output::StopCancelled {
			stop_id: id,
			account: stop.account,
			market: stop.market,
			reason,
		})
	}
}

impl Matcher {
	/// Drops every pending and queued stop of `market`, in id order, unlocking what each locked.
	/// A disabled market accepts no new order, so a stop there could only fail when it runs.
	pub(super) fn reject_stops_of(
		&mut self,
		market: MarketId,
		reason: RejectReason,
	) -> Result<Vec<Output>, MatcherError> {
		let ids: Vec<OrderId> = self
			.stops_by_market
			.range((market, OrderId::MIN)..=(market, OrderId::MAX))
			.map(|(_, id)| *id)
			.collect();
		let mut out = Vec::with_capacity(ids.len());
		for id in ids {
			let account = self
				.stops
				.get(&id)
				.ok_or(MatcherError::BookCorrupt(id))?
				.account;
			let stop = self.step(account).remove_stop(id)?;
			out.push(Output::StopRejected {
				stop_id: id,
				account: stop.account,
				market,
				reason,
			});
		}
		Ok(out)
	}

	/// Stop `id`, if it has not run yet.
	pub fn stop(&self, id: OrderId) -> Option<&Stop> {
		self.stops.get(&id)
	}

	/// Every stop that has not run yet, pending or queued, by id.
	pub fn open_stops(&self) -> impl Iterator<Item = &Stop> {
		self.stops.values()
	}

	/// Panics unless every stop index lists exactly the stops.
	#[cfg(test)]
	pub(super) fn assert_stop_indexes(&self) {
		use std::collections::BTreeSet;
		let by_market = self.stops.values().map(|stop| (stop.market, stop.id));
		assert_eq!(self.stops_by_market, by_market.collect(), "by market");
		let queued: BTreeSet<OrderId> = self.triggered.iter().copied().collect();
		assert!(queued.iter().all(|id| self.stops.contains_key(id)));
		// A stop is in the trigger index or in the queue, never in both.
		let by_trigger = self
			.stops
			.values()
			.filter(|stop| !queued.contains(&stop.id))
			.map(|stop| ((stop.market, stop.side, stop.trigger_ticks, stop.id), ()));
		assert_eq!(self.stops_by_trigger, by_trigger.collect(), "by trigger");
	}
}
