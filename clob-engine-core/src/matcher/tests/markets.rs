use super::*;
use crate::EngineMode;

#[test]
fn market_created_sets_reference_price() {
	let mut h = Harness::new();
	h.apply(market_created(0, config()));
	let market = h.matcher.market(0).unwrap();
	assert_eq!(market.config, config());
	assert_eq!(market.reference_price_ticks, 50);
	assert!(market.book.is_empty());
}

#[test]
fn market_created_rejects_inconsistent_events() {
	let mut h = Harness::new();
	let zero_price = MatcherInput::MarketCreated {
		id: 0,
		config: config(),
		initial_price_ticks: 0,
	};
	assert_eq!(h.try_apply(zero_price), Err(MatcherError::InvalidMarket(0)));
	let zero_lot = MarketConfig {
		lot_size: 0,
		..config()
	};
	assert_eq!(
		h.try_apply(market_created(0, zero_lot)),
		Err(MatcherError::InvalidMarket(0))
	);
	h.apply(market_created(0, config()));
	assert_eq!(
		h.try_apply(market_created(0, config())),
		Err(MatcherError::MarketExists(0))
	);
}

#[test]
fn market_updated_changes_fees_and_enabled_only() {
	let mut h = Harness::listed();
	let mut update = config();
	update.taker_fee_bps = 30;
	update.enabled = false;
	h.apply(MatcherInput::MarketUpdated {
		id: 0,
		config: update,
	});
	assert_eq!(h.matcher.market(0).unwrap().config, update);
	let mut moved = update;
	moved.lot_size = 1;
	assert_eq!(
		h.try_apply(MatcherInput::MarketUpdated {
			id: 0,
			config: moved
		}),
		Err(MatcherError::MarketChanged(0))
	);
	assert_eq!(
		h.try_apply(MatcherInput::MarketUpdated {
			id: 5,
			config: update
		}),
		Err(MatcherError::UnknownMarket(5))
	);
	let invalid = MarketConfig {
		tick_size: 0,
		..config()
	};
	assert_eq!(
		h.try_apply(MatcherInput::MarketUpdated {
			id: 0,
			config: invalid
		}),
		Err(MatcherError::InvalidMarket(0))
	);
}

#[test]
fn frozen_waits_for_unfrozen() {
	let mut h = Harness::listed();
	for (sent, expected) in [
		(EngineMode::Draining, EngineMode::Draining),
		(EngineMode::Active, EngineMode::Active),
		(EngineMode::Frozen, EngineMode::Frozen),
		(EngineMode::Active, EngineMode::Frozen),
		(EngineMode::Draining, EngineMode::Frozen),
		(EngineMode::Active, EngineMode::Frozen),
		(EngineMode::Frozen, EngineMode::Frozen),
	] {
		h.apply(MatcherInput::ModeChanged { mode: sent });
		assert_eq!(h.matcher.mode, expected);
	}
	h.apply(MatcherInput::Unfrozen { epoch: 1 });
	assert_eq!(h.matcher.mode, EngineMode::Active);
}

#[test]
fn markets_iterates_in_id_order() {
	let mut h = Harness::new();
	for id in [3, 0, 1] {
		h.apply(MatcherInput::MarketCreated {
			id,
			config: config(),
			initial_price_ticks: 40 + u64::from(id),
		});
	}
	let listed: Vec<_> = h
		.matcher
		.markets()
		.map(|(id, market)| (id, market.reference_price_ticks))
		.collect();
	assert_eq!(listed, vec![(0, 40), (1, 41), (3, 43)]);
	for (id, market) in h.matcher.markets() {
		assert_eq!(Some(market), h.matcher.market(id));
	}
	assert_eq!(Matcher::default().markets().count(), 0);
}
