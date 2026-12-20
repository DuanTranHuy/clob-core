//! Helpers shared by the integration tests. Each test binary uses a different subset.
#![allow(dead_code)]

use clob_engine_core::{base_units, quote_units, AccountId, Engine, Input, Output, Record, Side};
use clob_primitives::{AssetKind, MarketConfig};
use std::collections::BTreeMap;

pub const BASE: AssetKind = AssetKind::Asset(1);
pub const QUOTE: AssetKind = AssetKind::Native;
pub const TREASURY: AccountId = AccountId([100; 20]);
pub const FEES: AccountId = AccountId([101; 20]);

pub fn acct(n: u8) -> AccountId {
	AccountId([n; 20])
}

/// 10 quote units per tick, 100 base units per lot, maker 10 bps, taker 20 bps.
pub fn config() -> MarketConfig {
	MarketConfig {
		// Bands off: the reference model in matcher_model.rs does not model them (the unit
		// tests in src/engine/tests/band.rs do).
		band_up_bps: 0,
		band_down_bps: 0,
		max_open_orders: 200,
		base: BASE,
		quote: QUOTE,
		tick_size: 10,
		lot_size: 100,
		maker_fee_bps: 10,
		taker_fee_bps: 20,
		enabled: true,
	}
}

pub fn market_created(base_credited: u128, quote_credited: u128) -> Input {
	Input::MarketCreated {
		id: 0,
		config: config(),
		initial_price_ticks: 50,
		base_amount: base_credited,
		quote_amount: quote_credited,
		base_credited,
		quote_credited,
	}
}

/// Applies inputs with consecutive seqs and a clock that advances 1 ms per record.
pub struct Driver {
	pub engine: Engine,
}

impl Driver {
	/// Treasury and fee account set; market 0 listed, crediting the treasury.
	pub fn listed(base_credited: u128, quote_credited: u128) -> Self {
		let mut driver = Self {
			engine: Engine::default(),
		};
		driver.apply(Input::TreasurySet { account: TREASURY });
		driver.apply(Input::FeeAccountSet { account: FEES });
		driver.apply(market_created(base_credited, quote_credited));
		driver
	}

	/// The record `input` would be journalled as next.
	pub fn record(&self, input: Input) -> Record {
		let seq = self.engine.last_seq() + 1;
		Record {
			seq,
			timestamp: 1_000 + seq,
			input,
		}
	}

	pub fn apply(&mut self, input: Input) -> Vec<Output> {
		let record = self.record(input);
		self.engine.apply(&record).expect("record applies")
	}
}

/// Every account's locked balance equals what its open orders and stops lock.
pub fn assert_locks_match_orders(engine: &Engine) {
	let mut expected: BTreeMap<(AccountId, AssetKind), u128> = BTreeMap::new();
	for order in engine.open_orders() {
		let config = engine.market(order.market).expect("market exists").config;
		let (asset, amount) = match order.side {
			Side::Buy => (
				config.quote,
				quote_units(&config, order.price_ticks, order.remaining_lots).expect("fits"),
			),
			Side::Sell => (
				config.base,
				base_units(&config, order.remaining_lots).expect("fits"),
			),
		};
		*expected.entry((order.account, asset)).or_default() += amount;
	}
	for stop in engine.open_stops() {
		let config = engine.market(stop.market).expect("market exists").config;
		let asset = match stop.side {
			Side::Buy => config.quote,
			Side::Sell => config.base,
		};
		*expected.entry((stop.account, asset)).or_default() += stop.locked;
	}
	for ((account, asset), balance) in engine.balances().iter() {
		let locked = expected.remove(&(*account, *asset)).unwrap_or(0);
		assert_eq!(balance.locked, locked, "locked {account:?} {asset:?}");
	}
	assert!(
		expected.is_empty(),
		"orders and stops lock missing funds: {expected:?}"
	);
}
