//! The end of a stop's life: the trigger pass, which queues the stops a record's fills reached,
//! and `MatcherInput::RunTriggeredStop`, which runs one queued stop as an order.

use super::{
	place::{within_band, Accepted, Funding, Taker},
	step::Step,
	Matcher, MatcherError,
};
use crate::{
	lock::locked_asset, EngineMode, OrderId, OrderKind, Output, RejectReason, Side, Stop, StopKind,
	TimeInForce,
};
use clob_primitives::{MarketId, Seq};
use std::collections::{BTreeMap, BTreeSet};

impl Matcher {
	/// The trigger pass, run after every record on what it emitted. Per market, it takes the
	/// lowest and highest price the record's fills traded at and moves every pending buy stop
	/// with `trigger <= highest` and every pending sell stop with `trigger >= lowest` to the
	/// back of the triggered queue, in stop id order. Looking at every fill, not at the price
	/// the record ends on, catches a stop that only an intermediate fill reached. The range is
	/// read from the outputs, so nothing about it is state.
	///
	/// The stop a `RunTriggeredStop` ran is no longer pending, so its own fills cannot queue it
	/// again; they can queue others, which is how stops cascade. It moves no money: a queued
	/// stop keeps its lock and its leg.
	pub(super) fn trigger_stops(&mut self, outputs: &[Output]) {
		// Most records find no stop waiting, and then the prices do not matter.
		if self.stops_by_trigger.is_empty() {
			return;
		}
		let mut ranges: BTreeMap<MarketId, (u64, u64)> = BTreeMap::new();
		for output in outputs {
			if let Output::Fill(fill) = output {
				let price = fill.price_ticks;
				let (low, high) = ranges.entry(fill.market).or_insert((price, price));
				*low = (*low).min(price);
				*high = (*high).max(price);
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

	/// Runs the stop at the head of the triggered queue as order `stop.id`, queued at `seq`: a
	/// GTC limit order for a stop-limit, an IOC market order for a stop-market. The order takes
	/// over the stop's nonce, its lock, its cap slot, and its leg, so there is no balance or cap
	/// check; a market buy spends at most what the stop locked. A stop that fails another check
	/// is a `StopRejected` and gives its lock back.
	///
	/// While the exchange is not active the queue waits untouched; with an empty queue there is
	/// nothing to run. Both emit nothing.
	pub(super) fn run_triggered_stop(&mut self, seq: Seq) -> Result<Vec<Output>, MatcherError> {
		if self.mode != EngineMode::Active {
			return Ok(Vec::new());
		}
		let Some(id) = self.triggered.iter().next().copied() else {
			return Ok(Vec::new());
		};
		let stop = *self.stops.get(&id).ok_or(MatcherError::BookCorrupt(id))?;
		self.step(stop.account).run_stop(seq, &stop)
	}

	/// Whether a triggered stop waits to run. The sequencer appends
	/// [`RunTriggeredStop`](super::MatcherInput::RunTriggeredStop) records, a bounded number
	/// between two other records, while this holds and the exchange is active.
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
}

impl Step<'_> {
	/// Runs the queued `stop` as an order, or drops it if it fails a check.
	fn run_stop(&mut self, seq: Seq, stop: &Stop) -> Result<Vec<Output>, MatcherError> {
		let id = stop.id;
		let accepted = match self.check_triggered(stop) {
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
		// Out of every index with its lock still held: self-trade prevention cannot meet it,
		// and whatever rests goes back into the same indexes as an order, so the account's slot
		// and its leg are counted once.
		self.take_stop(id)?;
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
	/// somewhere to go, and a stop-limit's price is inside the band around the reference price
	/// of now. The stop's shape was checked when it was placed, and a triggered stop-limit is
	/// never post-only or fill-or-kill.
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
}
