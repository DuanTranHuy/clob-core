//! What orders and stops lock, and the shape rules that need no state.

use crate::{
	base_units, quote_units, OrderKind, PlaceOrder, PlaceStop, Side, StopKind, TimeInForce,
};
use clob_primitives::{AssetKind, MarketConfig};

/// What an order on `side` at `price_ticks` locks for `lots` lots: quote for a buy, base for
/// a sell. `None` on overflow.
pub fn lock_of(
	config: &MarketConfig,
	side: Side,
	price_ticks: u64,
	lots: u64,
) -> Option<(AssetKind, u128)> {
	let amount = match side {
		Side::Buy => quote_units(config, price_ticks, lots)?,
		Side::Sell => base_units(config, lots)?,
	};
	Some((locked_asset(config, side), amount))
}

/// The asset an order or stop on `side` locks: quote for a buy, base for a sell.
pub fn locked_asset(config: &MarketConfig, side: Side) -> AssetKind {
	match side {
		Side::Buy => config.quote,
		Side::Sell => config.base,
	}
}

/// What a new order needs set aside before it can match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderFunds {
	/// Limit orders and market sells lock `amount` of `asset`: quote at the limit price for a
	/// buy, base for a sell.
	Lock {
		/// The locked asset.
		asset: AssetKind,
		/// Amount in the asset's base units.
		amount: u128,
	},
	/// A market buy has no price to lock at. It pays each fill from a budget of quote.
	QuoteBudget,
}

/// What `order` needs set aside. `None` if what it locks does not fit in `u128`.
pub fn order_funds(config: &MarketConfig, order: &PlaceOrder) -> Option<OrderFunds> {
	match (order.side, order.kind) {
		(Side::Buy, OrderKind::Market) => Some(OrderFunds::QuoteBudget),
		_ => {
			let (asset, amount) = lock_of(config, order.side, order.price_ticks, order.qty_lots)?;
			Some(OrderFunds::Lock { asset, amount })
		}
	}
}

/// What `stop` locks while it waits. A stop-market buy has no price, so it locks at the
/// highest buy price the band allows around its trigger. `None` on overflow, and for a
/// stop-market buy in a market with no upper band.
pub fn stop_lock(config: &MarketConfig, stop: &PlaceStop) -> Option<(AssetKind, u128)> {
	let lock_price = match (stop.side, stop.kind) {
		(Side::Buy, StopKind::Market) => config.band_bounds(stop.trigger_ticks).0?,
		_ => stop.price_ticks,
	};
	lock_of(config, stop.side, lock_price, stop.qty_lots)
}

/// Whether the order's fields fit its kind. A limit order needs a price. A market order has
/// none, and it never rests, so it cannot be post-only.
pub fn order_is_well_formed(order: &PlaceOrder) -> bool {
	order.qty_lots > 0
		&& match order.kind {
			OrderKind::Limit => order.price_ticks > 0,
			OrderKind::Market => order.price_ticks == 0 && order.tif != TimeInForce::PostOnly,
		}
}

/// Whether the stop's fields fit its kind and its market. A stop-market has no price of its
/// own. The band on its side is all that bounds the price it trades at when it runs, and a
/// buy locks at the top of the band around its trigger, so the market needs that band.
pub fn stop_is_well_formed(config: &MarketConfig, stop: &PlaceStop) -> bool {
	let priced = match stop.kind {
		StopKind::Limit => stop.price_ticks > 0,
		StopKind::Market => stop.price_ticks == 0,
	};
	let side_band_bps = match stop.side {
		Side::Buy => config.band_up_bps,
		Side::Sell => config.band_down_bps,
	};
	let unbounded = stop.kind == StopKind::Market && side_band_bps == 0;
	stop.qty_lots > 0 && stop.trigger_ticks > 0 && priced && !unbounded
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		AccountId, Funds, Matcher, MatcherInput, MatcherRecord, Message, OrderKind, Output,
		PlaceOrder, PlaceStop, RejectReason, Side, Signer, Source, StopKind, TimeInForce,
	};
	use clob_primitives::{AssetKind, MarketConfig, MarketId};

	const OWNER: AccountId = AccountId([1; 20]);
	const BANDED: MarketId = 0;
	const NO_UP_BAND: MarketId = 1;
	const NO_DOWN_BAND: MarketId = 2;

	fn config_of(market: MarketId) -> MarketConfig {
		MarketConfig {
			base: AssetKind::Asset(1),
			quote: AssetKind::Native,
			tick_size: 10,
			lot_size: 100,
			maker_fee_bps: 10,
			taker_fee_bps: 20,
			enabled: true,
			band_up_bps: if market == NO_UP_BAND { 0 } else { 1_000 },
			band_down_bps: if market == NO_DOWN_BAND { 0 } else { 1_000 },
			max_open_orders: 100,
		}
	}

	fn order(side: Side, kind: OrderKind, price_ticks: u64, qty_lots: u64) -> PlaceOrder {
		PlaceOrder {
			account: OWNER,
			market: BANDED,
			side,
			kind,
			tif: TimeInForce::Gtc,
			price_ticks,
			qty_lots,
			nonce: 1,
			expiry: u64::MAX,
			signer: Signer::Account,
		}
	}

	fn stop(side: Side, kind: StopKind, trigger_ticks: u64, price_ticks: u64) -> PlaceStop {
		PlaceStop {
			account: OWNER,
			market: BANDED,
			side,
			kind,
			trigger_ticks,
			price_ticks,
			qty_lots: 2,
			nonce: 1,
			expiry: u64::MAX,
			signer: Signer::Account,
		}
	}

	/// What a matcher with the three markets at reference price 50 answers to `message`.
	fn answer(message: Message) -> Vec<Output> {
		let account = AccountId([8; 20]);
		let markets = [BANDED, NO_UP_BAND, NO_DOWN_BAND].map(|id| MatcherInput::MarketCreated {
			id,
			config: config_of(id),
			initial_price_ticks: 50,
		});
		let source = Source { from: 1, seq: 1 };
		let inputs = [MatcherInput::FeeAccountSet { account }]
			.into_iter()
			.chain(markets)
			.chain([MatcherInput::Message { source, message }]);
		let mut matcher = Matcher::default();
		let mut outputs = Vec::new();
		for (seq, input) in (1..).zip(inputs) {
			let record = MatcherRecord {
				seq,
				timestamp: 1_000 + seq,
				input,
			};
			outputs = matcher.apply(&record).expect("the record is valid").outputs;
		}
		outputs
	}

	/// More than anything here locks.
	fn plenty(side: Side) -> Funds {
		Funds {
			asset: locked_asset(&config_of(BANDED), side),
			amount: 1_000_000,
		}
	}

	fn place(order: PlaceOrder) -> Vec<Output> {
		let funds = plenty(order.side);
		answer(Message::Place { order, funds })
	}

	fn place_stop(stop: PlaceStop) -> Vec<Output> {
		let funds = plenty(stop.side);
		answer(Message::PlaceStop { stop, funds })
	}

	fn is_invalid(outputs: &[Output]) -> bool {
		matches!(
			outputs,
			[Output::OrderRejected {
				reason: RejectReason::InvalidOrder,
				..
			}]
		)
	}

	#[test]
	fn lock_of_is_quote_for_a_buy_and_base_for_a_sell() {
		let config = config_of(BANDED);
		assert_eq!(
			lock_of(&config, Side::Buy, 50, 2),
			Some((AssetKind::Native, 1_000))
		);
		assert_eq!(
			lock_of(&config, Side::Sell, 50, 2),
			Some((AssetKind::Asset(1), 200))
		);
		assert_eq!(locked_asset(&config, Side::Buy), AssetKind::Native);
		assert_eq!(locked_asset(&config, Side::Sell), AssetKind::Asset(1));
		let huge = MarketConfig {
			tick_size: u128::MAX,
			lot_size: u128::MAX,
			..config
		};
		assert_eq!(lock_of(&huge, Side::Buy, 2, 2), None);
		assert_eq!(lock_of(&huge, Side::Sell, 2, 2), None);
	}

	#[test]
	fn order_funds_gives_a_market_buy_a_budget() {
		let config = config_of(BANDED);
		let funds = |side, kind, price| order_funds(&config, &order(side, kind, price, 2));
		assert_eq!(
			funds(Side::Buy, OrderKind::Market, 0),
			Some(OrderFunds::QuoteBudget)
		);
		let lock = |asset, amount| Some(OrderFunds::Lock { asset, amount });
		assert_eq!(
			funds(Side::Sell, OrderKind::Market, 0),
			lock(AssetKind::Asset(1), 200)
		);
		assert_eq!(
			funds(Side::Buy, OrderKind::Limit, 50),
			lock(AssetKind::Native, 1_000)
		);
		assert_eq!(
			funds(Side::Sell, OrderKind::Limit, 50),
			lock(AssetKind::Asset(1), 200)
		);
	}

	#[test]
	fn stop_lock_uses_the_band_top_for_a_market_buy() {
		let config = config_of(BANDED);
		// The band top around trigger 60 is 66, so two lots lock 66 * 2 * 10.
		let cases = [
			(
				stop(Side::Buy, StopKind::Market, 60, 0),
				(AssetKind::Native, 1_320),
			),
			(
				stop(Side::Buy, StopKind::Limit, 60, 55),
				(AssetKind::Native, 1_100),
			),
			(
				stop(Side::Sell, StopKind::Market, 40, 0),
				(AssetKind::Asset(1), 200),
			),
			(
				stop(Side::Sell, StopKind::Limit, 40, 45),
				(AssetKind::Asset(1), 200),
			),
		];
		for (stop, expected) in cases {
			assert_eq!(stop_lock(&config, &stop), Some(expected), "{stop:?}");
			let outputs = place_stop(stop);
			assert!(
				matches!(
					outputs.as_slice(),
					[Output::StopPlaced { stop: placed }] if placed.locked == expected.1
				),
				"{outputs:?}"
			);
		}
		let unbanded = stop(Side::Buy, StopKind::Market, 60, 0);
		assert_eq!(stop_lock(&config_of(NO_UP_BAND), &unbanded), None);
	}

	#[test]
	fn shape_rules_match_the_matcher() {
		use OrderKind::{Limit, Market};
		use TimeInForce::{Fok, Gtc, Ioc, PostOnly};
		let orders = [
			(Limit, Gtc, 50, 2, true),
			(Limit, PostOnly, 50, 2, true),
			(Limit, Gtc, 0, 2, false),
			(Limit, Gtc, 50, 0, false),
			(Market, Gtc, 0, 2, true),
			(Market, Ioc, 0, 2, true),
			(Market, Fok, 0, 2, true),
			(Market, PostOnly, 0, 2, false),
			(Market, Ioc, 50, 2, false),
			(Market, Ioc, 0, 0, false),
		];
		for side in [Side::Buy, Side::Sell] {
			for (kind, tif, price, qty, well_formed) in orders {
				let order = PlaceOrder {
					tif,
					..order(side, kind, price, qty)
				};
				assert_eq!(order_is_well_formed(&order), well_formed, "{order:?}");
				let outputs = place(order);
				assert_eq!(is_invalid(&outputs), !well_formed, "{order:?}");
			}
		}
		// (market, side, kind, trigger, price, qty, well formed)
		let (buy, sell) = (Side::Buy, Side::Sell);
		let (limit, market) = (StopKind::Limit, StopKind::Market);
		let stops = [
			(BANDED, buy, limit, 60, 55, 2, true),
			(BANDED, buy, limit, 60, 0, 2, false),
			(BANDED, buy, limit, 0, 55, 2, false),
			(BANDED, buy, limit, 60, 55, 0, false),
			(BANDED, buy, market, 60, 0, 2, true),
			(BANDED, sell, market, 40, 0, 2, true),
			(BANDED, buy, market, 60, 55, 2, false),
			(NO_UP_BAND, buy, market, 60, 0, 2, false),
			(NO_UP_BAND, sell, market, 40, 0, 2, true),
			(NO_UP_BAND, buy, limit, 60, 55, 2, true),
			(NO_DOWN_BAND, sell, market, 40, 0, 2, false),
			(NO_DOWN_BAND, buy, market, 60, 0, 2, true),
			(NO_DOWN_BAND, sell, limit, 40, 45, 2, true),
		];
		for (id, side, kind, trigger, price, qty_lots, well_formed) in stops {
			let stop = PlaceStop {
				market: id,
				qty_lots,
				..stop(side, kind, trigger, price)
			};
			assert_eq!(
				stop_is_well_formed(&config_of(id), &stop),
				well_formed,
				"{stop:?}"
			);
			let outputs = place_stop(stop);
			assert_eq!(is_invalid(&outputs), !well_formed, "{stop:?}");
		}
	}
}
