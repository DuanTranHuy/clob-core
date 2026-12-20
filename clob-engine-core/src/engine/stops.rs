//! Stop orders: `PlaceStop`, the stop index, cancelling stops, the trigger pass, and
//! `RunTriggeredStop`. A stop waits off the book, holding its lock, until the market trades
//! through its trigger. Every record ends with the trigger pass, which queues the stops its
//! fills reached; each `Input::RunTriggeredStop` then runs one queued stop as an order.

use super::{
	orders::lock_of,
	place::{within_band, Accepted, Funding, Taker},
	CoreError, Engine,
};
use crate::{
	input::EngineMode, AccountId, CancelReason, OrderId, OrderKind, Output, PlaceStop,
	RejectReason, Side, StopKind, TimeInForce, Timestamp,
};
use clob_primitives::{AssetKind, MarketConfig, MarketId, Seq};
use scale_codec::{Decode, Encode};
use std::collections::{BTreeMap, BTreeSet};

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

/// The asset an order or stop on `side` locks: quote for a buy, base for a sell.
pub(super) fn locked_asset(config: &MarketConfig, side: Side) -> AssetKind {
	match side {
		Side::Buy => config.quote,
		Side::Sell => config.base,
	}
}

impl Engine {
	/// Places `stop` as stop `id`. The signer check runs first and spends nothing. After it,
	/// a fresh nonce is used up even if a later check rejects the stop. A refused stop is an
	/// `OrderRejected`, like a refused order.
	pub(super) fn place_stop(
		&mut self,
		id: OrderId,
		now: Timestamp,
		stop: &PlaceStop,
	) -> Result<Vec<Output>, CoreError> {
		let rejected = |reason| {
			Ok(vec![Output::OrderRejected {
				account: stop.account,
				nonce: stop.nonce,
				reason,
			}])
		};
		if let Err(reason) = self.check_signer(&stop.account, &stop.signer, now) {
			return rejected(reason);
		}
		let window = self.nonces.entry(stop.account).or_default();
		if !window.is_fresh(stop.nonce) {
			return rejected(RejectReason::NonceReused);
		}
		window.record(stop.nonce);
		let (asset, locked) = match self.check_stop(now, stop) {
			Ok(lock) => lock,
			Err(reason) => return rejected(reason),
		};
		self.balances.lock(&stop.account, asset, locked)?;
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
	fn check_stop(
		&self,
		now: Timestamp,
		stop: &PlaceStop,
	) -> Result<(AssetKind, u128), RejectReason> {
		let (market, _) = self.tradable(now, stop.expiry, stop.market)?;
		let config = market.config;
		let well_formed = stop.qty_lots > 0
			&& stop.trigger_ticks > 0
			&& match stop.kind {
				StopKind::Limit => stop.price_ticks > 0,
				StopKind::Market => stop.price_ticks == 0,
			};
		// A stop-market has no price of its own. The band on its side is all that bounds the
		// price it trades at when it runs, and a buy locks at the top of the band around its
		// trigger, so the market needs that band.
		let side_band_bps = match stop.side {
			Side::Buy => config.band_up_bps,
			Side::Sell => config.band_down_bps,
		};
		let unbounded = stop.kind == StopKind::Market && side_band_bps == 0;
		if !well_formed || unbounded {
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
		let lock_price = match (stop.side, stop.kind) {
			(Side::Buy, StopKind::Market) => config
				.band_bounds(stop.trigger_ticks)
				.0
				.ok_or(RejectReason::Overflow)?,
			_ => stop.price_ticks,
		};
		let (asset, locked) =
			lock_of(&config, stop.side, lock_price, stop.qty_lots).ok_or(RejectReason::Overflow)?;
		if self.balances.get(&stop.account, asset).available < locked {
			return Err(RejectReason::InsufficientBalance);
		}
		Ok((asset, locked))
	}

	/// Takes a pending or queued stop out of every index and the triggered queue, and
	/// releases its lock. The queue finds the stop by id, so this costs the same wherever
	/// the stop waits and however long the queue is.
	fn remove_stop(&mut self, id: OrderId) -> Result<Stop, CoreError> {
		let stop = self.stops.remove(&id).ok_or(CoreError::BookCorrupt(id))?;
		let key = (stop.market, stop.side, stop.trigger_ticks, id);
		self.stops_by_market.remove(&(stop.market, id));
		// A stop is in the trigger index while pending and in the queue once triggered.
		if self.stops_by_trigger.remove(&key).is_none() {
			self.triggered.remove(id);
		}
		self.unindex_open(stop.account, stop.market, id)?;
		self.by_nonce.remove(&(stop.account, stop.nonce));
		let config = self
			.markets
			.get(&stop.market)
			.ok_or(CoreError::UnknownMarket(stop.market))?
			.config;
		self.balances
			.unlock(&stop.account, locked_asset(&config, stop.side), stop.locked)?;
		Ok(stop)
	}

	/// Cancels a pending or queued stop and releases its lock.
	pub(super) fn cancel_stop(
		&mut self,
		id: OrderId,
		reason: CancelReason,
	) -> Result<Output, CoreError> {
		let stop = self.remove_stop(id)?;
		Ok(Output::StopCancelled {
			stop_id: id,
			account: stop.account,
			market: stop.market,
			reason,
		})
	}

	/// Drops every pending and queued stop of `market`, in id order, releasing each lock. A
	/// disabled market accepts no new order, so a stop there could only fail when it runs.
	pub(super) fn reject_stops_of(
		&mut self,
		market: MarketId,
		reason: RejectReason,
	) -> Result<Vec<Output>, CoreError> {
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

	/// The trigger pass, run after every record on what it emitted. Per market, it takes the
	/// lowest and highest price the record's fills traded at and moves every pending buy stop
	/// with `trigger <= highest` and every pending sell stop with `trigger >= lowest` to the
	/// back of the triggered queue, in stop id order. Looking at every fill, not at the price
	/// the record ends on, catches a stop that only an intermediate fill reached. The range is
	/// read from the outputs, so nothing about it is state.
	///
	/// The stop a `RunTriggeredStop` ran is no longer pending, so its own fills cannot queue
	/// it again; they can queue others, which is how stops cascade.
	pub(super) fn trigger_stops(&mut self, outputs: &[Output]) {
		let mut ranges: BTreeMap<MarketId, (u64, u64)> = BTreeMap::new();
		for output in outputs {
			if let Output::Fill(fill) = output {
				let price = fill.price_ticks;
				ranges
					.entry(fill.market)
					.and_modify(|(low, high)| {
						*low = (*low).min(price);
						*high = (*high).max(price);
					})
					.or_insert((price, price));
			}
		}
		let mut reached = Vec::new();
		for (market, (low, high)) in ranges {
			let buys = (market, Side::Buy, u64::MIN, OrderId::MIN)
				..=(market, Side::Buy, high, OrderId::MAX);
			let sells = (market, Side::Sell, low, OrderId::MIN)
				..=(market, Side::Sell, u64::MAX, OrderId::MAX);
			for range in [buys, sells] {
				reached.extend(self.stops_by_trigger.range(range).map(|(key, ())| *key));
			}
		}
		let mut ids = BTreeSet::new();
		for key in reached {
			self.stops_by_trigger.remove(&key);
			ids.insert(key.3);
		}
		self.triggered.extend(ids);
	}

	/// Whether a triggered stop waits to run. The sequencer appends `RunTriggeredStop`
	/// records, a bounded number between two other records, while this holds and the
	/// exchange is active.
	pub fn has_triggered(&self) -> bool {
		!self.triggered.is_empty()
	}

	/// How many triggered stops wait to run.
	pub fn triggered_len(&self) -> usize {
		self.triggered.len()
	}

	/// Whether stop `id` is triggered and waits to run.
	pub fn is_triggered(&self, id: OrderId) -> bool {
		self.triggered.contains(id)
	}

	/// Runs the stop at the head of the triggered queue as order `stop.id`, queued at `seq`:
	/// a GTC limit order for a stop-limit, an IOC market order for a stop-market. The order
	/// takes over the stop's nonce, its lock, and its cap slot, so there is no nonce, expiry,
	/// balance, or cap check; a market buy spends at most what the stop locked. A stop that
	/// fails another check is a `StopRejected` and gives its lock back.
	///
	/// While the exchange is not active the queue waits untouched; with an empty queue there
	/// is nothing to run. Both emit nothing.
	pub(super) fn run_triggered_stop(&mut self, seq: Seq) -> Result<Vec<Output>, CoreError> {
		if self.mode != EngineMode::Active {
			return Ok(Vec::new());
		}
		let Some(id) = self.triggered.pop_front() else {
			return Ok(Vec::new());
		};
		let stop = *self.stops.get(&id).ok_or(CoreError::BookCorrupt(id))?;
		let accepted = match self.check_triggered(&stop) {
			Ok(accepted) => accepted,
			Err(reason) => {
				self.remove_stop(id)?;
				return Ok(vec![Output::StopRejected {
					stop_id: id,
					account: stop.account,
					market: stop.market,
					reason,
				}]);
			}
		};
		// Out of the stop indexes with its lock still held: self-trade prevention cannot
		// meet it, and whatever rests goes back into the same indexes as an order, so the
		// account's slot is counted once.
		self.stops.remove(&id);
		self.stops_by_market.remove(&(stop.market, id));
		self.unindex_open(stop.account, stop.market, id)?;
		self.by_nonce.remove(&(stop.account, stop.nonce));
		let (kind, tif) = match stop.kind {
			StopKind::Limit => (OrderKind::Limit, TimeInForce::Gtc),
			StopKind::Market => (OrderKind::Market, TimeInForce::Ioc),
		};
		let taker = Taker {
			id,
			account: stop.account,
			market: stop.market,
			side: stop.side,
			kind,
			tif,
			price_ticks: stop.price_ticks,
			nonce: stop.nonce,
			priority: seq,
		};
		let mut out = vec![
			Output::StopTriggered { stop_id: id },
			Output::OrderAccepted {
				order_id: id,
				account: stop.account,
				market: stop.market,
				side: stop.side,
				price_ticks: stop.price_ticks,
				qty_lots: stop.qty_lots,
				nonce: stop.nonce,
			},
		];
		self.match_and_rest(&taker, stop.qty_lots, &accepted, &mut out)?;
		Ok(out)
	}

	/// What still has to hold when a stop runs: the market is listed and enabled, fees have
	/// somewhere to go, and a stop-limit's price is inside the band around the reference
	/// price of now. The stop's shape was checked when it was placed, and a triggered
	/// stop-limit is never post-only or fill-or-kill.
	fn check_triggered(&self, stop: &Stop) -> Result<Accepted, RejectReason> {
		let (market, fee_account) = self.trading(stop.market)?;
		let config = market.config;
		let band = config.band_bounds(market.reference_price_ticks);
		if stop.kind == StopKind::Limit && !within_band(stop.side, stop.price_ticks, band) {
			return Err(RejectReason::PriceOutOfBand);
		}
		let funding = match (stop.side, stop.kind) {
			(Side::Buy, StopKind::Market) => Funding::Budget {
				amount: stop.locked,
			},
			_ => Funding::Locked {
				asset: locked_asset(&config, stop.side),
				amount: stop.locked,
			},
		};
		Ok(Accepted {
			config,
			funding,
			fee_account,
			band,
		})
	}

	/// Stop `id`, if it has not run yet.
	pub fn stop(&self, id: OrderId) -> Option<&Stop> {
		self.stops.get(&id)
	}

	/// Every stop that has not run yet, pending or queued, by id.
	pub fn open_stops(&self) -> impl Iterator<Item = &Stop> {
		self.stops.values()
	}
}
