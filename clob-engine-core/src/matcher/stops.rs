//! Stop orders: `Message::PlaceStop`, the stop indexes, and dropping stops. A stop waits off
//! the book, holding its lock, until the market trades through its trigger.

use super::{Matcher, MatcherError};
use crate::{
	lock::{locked_asset, stop_is_well_formed, stop_lock},
	CancelReason, OrderId, Output, PlaceStop, RejectReason, Side, Stop,
};
use clob_primitives::{AssetKind, MarketId};
use std::collections::BTreeMap;

impl Matcher {
	/// Places `stop` as stop `id`, paid by the funds that came with it, which the pool already
	/// holds as available. What the stop does not lock stays available for the sweep. A refused
	/// stop is an `OrderRejected`, like a refused order.
	pub(super) fn place_stop(
		&mut self,
		id: OrderId,
		stop: &PlaceStop,
	) -> Result<Vec<Output>, MatcherError> {
		let (asset, locked) = match self.check_stop(stop) {
			Ok(lock) => lock,
			Err(reason) => {
				return Ok(vec![Output::OrderRejected {
					account: stop.account,
					nonce: stop.nonce,
					reason,
				}]);
			}
		};
		self.pool.lock(&stop.account, asset, locked)?;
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
		self.index_open(placed.account, placed.market, id)?;
		self.by_nonce.insert((placed.account, placed.nonce), id);
		Ok(vec![Output::StopPlaced { stop: placed }])
	}

	/// The checks, in the order the spec lists them: the shared ones, the shape, the trigger,
	/// the cap, and the lock. Returns what the stop locks.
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
		if self.open_order_count(&stop.account, stop.market) >= config.max_open_orders {
			return Err(RejectReason::TooManyOpenOrders);
		}
		let (asset, locked) = stop_lock(&config, stop).ok_or(RejectReason::Overflow)?;
		if self.pool.available(&stop.account, asset) < locked {
			return Err(RejectReason::InsufficientBalance);
		}
		Ok((asset, locked))
	}

	/// Takes a stop out of every index and unlocks what it locked.
	fn remove_stop(&mut self, id: OrderId) -> Result<Stop, MatcherError> {
		let stop = self
			.stops
			.remove(&id)
			.ok_or(MatcherError::BookCorrupt(id))?;
		self.stops_by_market.remove(&(stop.market, id));
		self.stops_by_trigger
			.remove(&(stop.market, stop.side, stop.trigger_ticks, id))
			.ok_or(MatcherError::BookCorrupt(id))?;
		self.unindex_open(stop.account, stop.market, id)?;
		self.by_nonce.remove(&(stop.account, stop.nonce));
		let config = self
			.markets
			.get(&stop.market)
			.ok_or(MatcherError::UnknownMarket(stop.market))?
			.config;
		self.pool
			.unlock(&stop.account, locked_asset(&config, stop.side), stop.locked)?;
		Ok(stop)
	}

	/// Cancels a stop and unlocks what it locked.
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

	/// Drops every stop of `market`, in id order, unlocking what each locked. A disabled market
	/// accepts no new order, so a stop there could only fail when it runs.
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
			let stop = self.remove_stop(id)?;
			out.push(Output::StopRejected {
				stop_id: id,
				account: stop.account,
				market,
				reason,
			});
		}
		Ok(out)
	}

	/// Whether the fills in `outputs` reached the trigger of a pending stop: per market, a buy
	/// stop with `trigger <= highest` or a sell stop with `trigger >= lowest`. Looking at every
	/// fill, not at the price the record ends on, catches a stop that only an intermediate fill
	/// reached.
	pub(super) fn reaches_a_stop(&self, outputs: &[Output]) -> bool {
		let mut ranges: BTreeMap<MarketId, (u64, u64)> = BTreeMap::new();
		for output in outputs {
			if let Output::Fill(fill) = output {
				let price = fill.price_ticks;
				let (low, high) = ranges.entry(fill.market).or_insert((price, price));
				*low = (*low).min(price);
				*high = (*high).max(price);
			}
		}
		ranges.into_iter().any(|(market, (low, high))| {
			let buys = (market, Side::Buy, u64::MIN, OrderId::MIN)
				..=(market, Side::Buy, high, OrderId::MAX);
			let sells = (market, Side::Sell, low, OrderId::MIN)
				..=(market, Side::Sell, u64::MAX, OrderId::MAX);
			[buys, sells]
				.into_iter()
				.any(|range| self.stops_by_trigger.range(range).next().is_some())
		})
	}

	/// Stop `id`, if it is still pending.
	pub fn stop(&self, id: OrderId) -> Option<&Stop> {
		self.stops.get(&id)
	}

	/// Every pending stop, by id.
	pub fn open_stops(&self) -> impl Iterator<Item = &Stop> {
		self.stops.values()
	}

	/// Panics unless every stop index lists exactly the stops.
	#[cfg(test)]
	pub(super) fn assert_stop_indexes(&self) {
		let by_market = self.stops.values().map(|stop| (stop.market, stop.id));
		assert_eq!(self.stops_by_market, by_market.collect(), "by market");
		let by_trigger = self
			.stops
			.values()
			.map(|stop| ((stop.market, stop.side, stop.trigger_ticks, stop.id), ()));
		assert_eq!(self.stops_by_trigger, by_trigger.collect(), "by trigger");
		for stop in self.stops.values() {
			let named = self.by_nonce.get(&(stop.account, stop.nonce));
			assert_eq!(named, Some(&stop.id), "by nonce");
		}
	}
}
