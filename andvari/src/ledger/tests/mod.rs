mod agents;
mod amend;
mod chain;
mod has_account;
mod nonces;
mod orders;
mod returns;
mod rows;
mod snapshot;
mod stops;
mod withdraw;

use super::{Ledger, LedgerError, Step};
use crate::{Input, Record};
use clob_engine_core::{AccountId, OrderKind, PlaceOrder, Side, Signer, TimeInForce, Timestamp};
use clob_primitives::{AssetKind, MarketConfig, MarketId, Seq};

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

/// A GTC limit order in market 0, signed by the wallet and never expiring.
fn limit(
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

/// Drives a ledger with consecutive seqs and a clock that advances 1 ms per record.
#[derive(Clone)]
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

	/// Every record any test applies also checks that an error leaves the ledger as it was, and
	/// that a snapshot gives the same ledger back. No record leaves an empty row or a zero.
	fn try_apply(&mut self, input: Input) -> Result<Step, LedgerError> {
		let record = Record {
			seq: self.seq + 1,
			timestamp: self.now,
			input,
		};
		let before = self.ledger.clone();
		let step = self.ledger.apply(&record).inspect_err(|_| {
			assert_eq!(self.ledger, before, "an error changes nothing");
			self.ledger.rows.assert_tidy();
		})?;
		self.ledger.rows.assert_tidy();
		assert_eq!(snapshot::restored(&self.ledger), self.ledger);
		self.seq += 1;
		self.now += 1;
		Ok(step)
	}

	fn apply(&mut self, input: Input) -> Step {
		self.try_apply(input).expect("record applies")
	}

	fn place(&mut self, order: PlaceOrder) -> Step {
		self.apply(Input::PlaceOrder(order))
	}

	/// Lists market `id` with the assets and rules of market 0.
	fn list(&mut self, id: MarketId) {
		self.apply(Input::MarketCreated {
			id,
			config: config(),
			initial_price_ticks: 50,
			base_amount: 1,
			quote_amount: 1,
			base_credited: 0,
			quote_credited: 0,
		});
	}

	/// The ledger `self` would be after one more record that changed nothing else.
	fn ledger_after_a_record(&self) -> Ledger {
		Ledger {
			last_seq: self.seq + 1,
			last_timestamp: self.now,
			..self.ledger.clone()
		}
	}

	fn deposit(&mut self, who: AccountId, asset: AssetKind, amount: u128) {
		self.apply(Input::Deposited { who, asset, amount });
	}
}
