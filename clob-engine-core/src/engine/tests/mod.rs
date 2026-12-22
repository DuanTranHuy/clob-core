mod agents;
mod amend;
mod band;
mod cancel;
mod cancel_all_timing;
mod cap_timing;
mod caps;
mod cascade;
mod chain;
mod fok;
mod frozen;
mod has_account;
mod huge_tick;
mod nonces;
mod open_counts;
mod place;
mod stops;
mod stops_cancel;
mod stops_lifecycle;
mod stp;
mod triggers;
mod withdraw;

use crate::{
	AccountId, Engine, EngineMode, Input, OrderKind, Output, PlaceOrder, PlaceStop, Record, Side,
	Signer, TimeInForce, Timestamp,
};
use clob_primitives::{AssetKind, MarketConfig, Seq};

use super::CoreError;

pub(crate) const BASE: AssetKind = AssetKind::Asset(1);
pub(crate) const QUOTE: AssetKind = AssetKind::Native;
pub(super) const TREASURY: AccountId = AccountId([100; 20]);
pub(super) const FEES: AccountId = AccountId([101; 20]);

pub(crate) fn acct(n: u8) -> AccountId {
	AccountId([n; 20])
}

/// Market 0: 10 quote units per tick, 100 base units per lot, maker 10 bps, taker 20 bps.
pub(crate) fn config() -> MarketConfig {
	MarketConfig {
		band_up_bps: 1_000,
		band_down_bps: 1_000,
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

pub(crate) fn market_created(base_credited: u128, quote_credited: u128) -> Input {
	Input::MarketCreated {
		id: 0,
		config: config(),
		initial_price_ticks: 50,
		base_amount: base_credited + 1,
		quote_amount: quote_credited + 1,
		base_credited,
		quote_credited,
	}
}

/// A GTC limit order on market 0 that never expires.
pub(crate) fn limit(
	account: AccountId,
	side: Side,
	price_ticks: u64,
	qty_lots: u64,
	nonce: u64,
) -> PlaceOrder {
	PlaceOrder {
		account,
		market: 0,
		side,
		kind: OrderKind::Limit,
		tif: TimeInForce::Gtc,
		price_ticks,
		qty_lots,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	}
}

/// An IOC market order (price 0) on market 0 that never expires.
pub(super) fn market(account: AccountId, side: Side, qty_lots: u64, nonce: u64) -> PlaceOrder {
	PlaceOrder {
		kind: OrderKind::Market,
		tif: TimeInForce::Ioc,
		..limit(account, side, 0, qty_lots, nonce)
	}
}

/// Drives an engine with consecutive seqs and a clock that advances 1 ms per record.
#[derive(Clone)]
pub(super) struct Harness {
	pub engine: Engine,
	seq: Seq,
	pub now: Timestamp,
}

impl Harness {
	pub fn new() -> Self {
		Self {
			engine: Engine::default(),
			seq: 0,
			now: 1_000,
		}
	}

	/// Treasury and fee account set, market 0 listed with nothing credited.
	pub fn listed() -> Self {
		let mut h = Self::new();
		h.apply(Input::TreasurySet { account: TREASURY });
		h.apply(Input::FeeAccountSet { account: FEES });
		h.apply(market_created(0, 0));
		h
	}

	pub fn try_apply(&mut self, input: Input) -> Result<Vec<Output>, CoreError> {
		let record = Record {
			seq: self.seq + 1,
			timestamp: self.now,
			input,
		};
		let predicted = match &record.input {
			Input::CancelOrder(cancel) => {
				Some(self.engine.cancel_rejection(record.timestamp, cancel))
			}
			Input::CancelAll(cancel) => {
				Some(self.engine.cancel_all_rejection(record.timestamp, cancel))
			}
			_ => None,
		};
		let before = predicted.as_ref().map(|_| self.engine.clone());
		let outputs = self.engine.apply(&record)?;
		// Every record any test applies checks the cap counter against the scan it replaced.
		self.engine.assert_open_counts();
		if let (Some(predicted), Some(before)) = (predicted, before) {
			self.check_cancel_prediction(predicted, before, &outputs);
		}
		self.seq += 1;
		self.now += 1;
		Ok(outputs)
	}

	/// Every cancel and cancel-all any test applies checks `cancel_rejection` and
	/// `cancel_all_rejection`: they say what the record answers, and a rejected one changes
	/// nothing but the record counters, which is why a sequencer may leave it out of the
	/// journal.
	fn check_cancel_prediction(
		&self,
		predicted: Option<Output>,
		before: Engine,
		outputs: &[Output],
	) {
		match predicted {
			Some(rejected) => {
				assert_eq!(outputs, [rejected]);
				let untouched = Engine {
					last_seq: self.engine.last_seq,
					last_timestamp: self.engine.last_timestamp,
					..before
				};
				assert_eq!(untouched, self.engine, "a rejected cancel changes nothing");
			}
			None => assert!(
				!outputs
					.iter()
					.any(|output| matches!(output, Output::CancelRejected { .. })),
				"{outputs:?}"
			),
		}
	}

	pub fn apply(&mut self, input: Input) -> Vec<Output> {
		self.try_apply(input).expect("record applies")
	}

	pub fn deposit(&mut self, who: AccountId, asset: AssetKind, amount: u128) {
		self.apply(Input::Deposited { who, asset, amount });
	}

	pub fn place(&mut self, order: PlaceOrder) -> Vec<Output> {
		self.apply(Input::PlaceOrder(order))
	}

	/// Moves to `Draining`, then `Frozen`, as the pallet does.
	pub fn freeze(&mut self) {
		self.apply(Input::ModeChanged {
			mode: EngineMode::Draining,
		});
		self.apply(Input::ModeChanged {
			mode: EngineMode::Frozen,
		});
	}

	/// The seq the next record gets, which is also the id of an order it places.
	pub fn next_seq(&self) -> Seq {
		self.seq + 1
	}
}
