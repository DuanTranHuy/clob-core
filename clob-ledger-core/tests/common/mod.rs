//! Helpers shared by the integration tests. Each test binary uses a different subset.
#![allow(dead_code)]

pub mod op;
pub mod ops;
pub mod oracle;
pub mod skips;
pub mod world;

use clob_engine_core::{
	lock::{lock_of, locked_asset},
	AccountId, FeeInterval, FillCap, Output,
};
use clob_ledger_core::{Fused, Input, Record};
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
		// tests in clob-engine-core/src/matcher/tests/band.rs do).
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
	pub fused: Fused,
}

impl Driver {
	/// Treasury and fee account set; market 0 listed, crediting the treasury.
	pub fn listed(base_credited: u128, quote_credited: u128) -> Self {
		Self::capped(FillCap::default(), base_credited, quote_credited)
	}

	/// The same with another fill cap.
	pub fn capped(fill_cap: FillCap, base_credited: u128, quote_credited: u128) -> Self {
		let mut driver = Self {
			fused: Fused::new(fill_cap, FeeInterval::default(), 20),
		};
		driver.apply(Input::TreasurySet { account: TREASURY });
		driver.apply(Input::FeeAccountSet { account: FEES });
		driver.apply(market_created(base_credited, quote_credited));
		driver
	}

	pub fn next_seq(&self) -> u64 {
		self.fused.ledger().last_seq() + 1
	}

	/// The record `input` would be journalled as next.
	pub fn record(&self, input: Input) -> Record {
		let seq = self.next_seq();
		Record {
			seq,
			timestamp: 1_000 + seq,
			input,
		}
	}

	pub fn apply(&mut self, input: Input) -> Vec<Output> {
		let record = self.record(input);
		self.fused.apply(&record).expect("record applies")
	}
}

/// What the matcher holds for each account is exactly what the account's open orders and stops
/// lock.
pub fn assert_locks_match_orders(fused: &Fused) {
	let matcher = fused.matcher();
	let mut expected: BTreeMap<(AccountId, AssetKind), u128> = BTreeMap::new();
	for order in matcher.open_orders() {
		let config = matcher.market(order.market).expect("market exists").config;
		let (asset, amount) =
			lock_of(&config, order.side, order.price_ticks, order.remaining_lots).expect("fits");
		*expected.entry((order.account, asset)).or_default() += amount;
	}
	for stop in matcher.open_stops() {
		let config = matcher.market(stop.market).expect("market exists").config;
		let asset = locked_asset(&config, stop.side);
		*expected.entry((stop.account, asset)).or_default() += stop.locked;
	}
	let held: BTreeMap<_, _> = matcher
		.locks()
		.map(|(account, asset, amount)| ((account, asset), amount))
		.collect();
	assert_eq!(held, expected);
}
