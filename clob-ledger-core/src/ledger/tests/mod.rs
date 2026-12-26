mod agents;
mod chain;
mod has_account;
mod nonces;

use super::{Ledger, LedgerError, Step};
use crate::{Input, Record};
use clob_engine_core::{AccountId, Timestamp};
use clob_primitives::{AssetKind, MarketConfig, Seq};

const BASE: AssetKind = AssetKind::Asset(1);
const QUOTE: AssetKind = AssetKind::Native;
const TREASURY: AccountId = AccountId([100; 20]);
const FEES: AccountId = AccountId([101; 20]);

fn acct(n: u8) -> AccountId {
	AccountId([n; 20])
}

/// Market 0: 10 quote units per tick, 100 base units per lot, maker 10 bps, taker 20 bps.
fn config() -> MarketConfig {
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

fn market_created(base_credited: u128, quote_credited: u128) -> Input {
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

/// Drives a ledger with consecutive seqs and a clock that advances 1 ms per record.
struct Harness {
	ledger: Ledger,
	seq: Seq,
	now: Timestamp,
}

impl Harness {
	fn new() -> Self {
		Self {
			ledger: Ledger::default(),
			seq: 0,
			now: 1_000,
		}
	}

	/// Treasury and fee account set, market 0 listed with nothing credited.
	fn listed() -> Self {
		let mut h = Self::new();
		h.apply(Input::TreasurySet { account: TREASURY });
		h.apply(Input::FeeAccountSet { account: FEES });
		h.apply(market_created(0, 0));
		h
	}

	/// Every record any test applies also checks that an error leaves the ledger as it was.
	fn try_apply(&mut self, input: Input) -> Result<Step, LedgerError> {
		let record = Record {
			seq: self.seq + 1,
			timestamp: self.now,
			input,
		};
		let before = self.ledger.clone();
		let step = self.ledger.apply(&record).inspect_err(|_| {
			assert_eq!(self.ledger, before, "an error changes nothing");
		})?;
		self.seq += 1;
		self.now += 1;
		Ok(step)
	}

	fn apply(&mut self, input: Input) -> Step {
		self.try_apply(input).expect("record applies")
	}

	fn deposit(&mut self, who: AccountId, asset: AssetKind, amount: u128) {
		self.apply(Input::Deposited { who, asset, amount });
	}
}
