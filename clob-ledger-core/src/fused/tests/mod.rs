mod agents;
mod amend;
mod cancel;
mod frozen;
mod huge_tick;
mod place;
mod poison;
mod snapshot;
mod stops;
mod withdraw;

use super::{forwarded, only_message, Fused, FusedError, LEDGER_GROUP, MATCHER_GROUP};
use crate::{Input, LedgerError, Outbound, Record, Returns};
use clob_engine_core::{
	AccountId, CancelAll, EngineMode, FeeInterval, FillCap, MatcherInput, Message, Order,
	OrderKind, Output, PlaceOrder, PlaceStop, RejectReason, Side, Signer, StopKind, TimeInForce,
	Timestamp,
};
use clob_primitives::{AssetKind, MarketConfig, MarketId, Seq};
use std::collections::BTreeMap;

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

fn market_created(id: MarketId, config: MarketConfig) -> Input {
	Input::MarketCreated {
		id,
		config,
		initial_price_ticks: 50,
		base_amount: 1,
		quote_amount: 1,
		base_credited: 0,
		quote_credited: 0,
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

/// An IOC market order (price 0) in market 0 that never expires.
fn market(account: AccountId, side: Side, qty_lots: u64, nonce: u64) -> PlaceOrder {
	PlaceOrder {
		kind: OrderKind::Market,
		tif: TimeInForce::Ioc,
		..limit(account, side, 0, qty_lots, nonce)
	}
}

fn reject_reason(outputs: &[Output]) -> Option<RejectReason> {
	match outputs {
		[Output::OrderRejected { reason, .. }] => Some(*reason),
		_ => None,
	}
}

/// Drives a [`Fused`] with consecutive seqs and a clock that advances 1 ms per record.
#[derive(Clone)]
struct Harness {
	fused: Fused,
	seq: Seq,
	now: Timestamp,
}

impl Harness {
	fn new() -> Self {
		Self {
			fused: Fused::new(FillCap::default(), FeeInterval::default(), 20),
			seq: 0,
			now: 1_000,
		}
	}

	/// Treasury and fee account set, market 0 listed with nothing credited.
	fn listed() -> Self {
		let mut h = Self::new();
		h.apply(Input::TreasurySet { account: TREASURY });
		h.apply(Input::FeeAccountSet { account: FEES });
		h.apply(market_created(0, config()));
		h
	}

	/// The next record, holding `input`.
	fn record(&self, input: Input) -> Record {
		Record {
			seq: self.next_seq(),
			timestamp: self.now,
			input,
		}
	}

	/// Every record the ledger refuses, in any test, must leave everything as it was. After any
	/// other, a snapshot gives the same exchange back, unless there is more of an asset than an
	/// exchange may have.
	fn try_apply(&mut self, input: Input) -> Result<Vec<Output>, FusedError> {
		let record = self.record(input);
		let before = self.fused.clone();
		let outputs = self.fused.apply(&record).inspect_err(|_| {
			assert_eq!(self.fused, before, "a refused record changes nothing");
		})?;
		if self.supply_fits() {
			assert_eq!(snapshot::restored(&self.fused), self.fused);
		}
		self.check_cancel_prediction(before, &record, &outputs);
		self.seq += 1;
		self.now += 1;
		Ok(outputs)
	}

	/// Whether all there is of each asset, but for open payouts, fits `u128`.
	fn supply_fits(&self) -> bool {
		let mut supply: BTreeMap<AssetKind, u128> = BTreeMap::new();
		self.fused.balances().all(|(_, asset, available, held)| {
			let sum = supply.entry(asset).or_default();
			let more = sum
				.checked_add(available)
				.and_then(|sum| sum.checked_add(held));
			more.map(|more| *sum = more).is_some()
		})
	}

	/// Every cancel and cancel-all any test applies checks `cancel_rejection` and
	/// `cancel_all_rejection`: they say what the record answers, and a rejected one leaves what
	/// a record that does nothing leaves. That is why a sequencer may keep it out of the
	/// journal.
	fn check_cancel_prediction(&self, before: Fused, record: &Record, outputs: &[Output]) {
		let predicted = match &record.input {
			Input::CancelOrder(cancel) => before.cancel_rejection(record.timestamp, cancel),
			Input::CancelAll(cancel) => before.cancel_all_rejection(record.timestamp, cancel),
			_ => return,
		};
		let Some(rejected) = predicted else {
			assert!(
				!outputs
					.iter()
					.any(|output| matches!(output, Output::CancelRejected { .. })),
				"{outputs:?}"
			);
			return;
		};
		assert_eq!(outputs, [rejected]);
		let mut idle = before;
		let nothing = Record {
			input: Input::RevokeAgent(crate::RevokeAgent {
				account: acct(0),
				agent_id: [0; 32],
				nonce: 0,
				signer: Signer::Agent([1; 32]),
			}),
			..*record
		};
		idle.apply(&nothing).expect("record applies");
		// The matcher may have noted that it saw the message, so its hash is not compared.
		assert_eq!(self.fused.ledger(), idle.ledger());
		assert!(self.fused.balances().eq(idle.balances()));
		assert!(self
			.fused
			.matcher()
			.open_orders()
			.eq(idle.matcher().open_orders()));
		assert!(self
			.fused
			.matcher()
			.open_stops()
			.eq(idle.matcher().open_stops()));
	}

	fn apply(&mut self, input: Input) -> Vec<Output> {
		self.try_apply(input).expect("record applies")
	}

	fn deposit(&mut self, who: AccountId, asset: AssetKind, amount: u128) {
		self.apply(Input::Deposited { who, asset, amount });
	}

	fn place(&mut self, order: PlaceOrder) -> Vec<Output> {
		self.apply(Input::PlaceOrder(order))
	}

	/// The seq the next record gets, which is also the id of an order it places.
	fn next_seq(&self) -> Seq {
		self.seq + 1
	}

	fn open_ids(&self) -> Vec<u64> {
		let orders = self.fused.matcher().open_orders();
		orders.map(|order: &Order| order.id).collect()
	}
}

#[test]
fn balances_lists_every_non_zero_key_in_order() {
	let mut h = Harness::listed();
	assert_eq!(h.fused.balances().count(), 0);
	h.deposit(acct(1), QUOTE, 2_000);
	h.deposit(acct(2), BASE, 200);
	h.deposit(FEES, QUOTE, 7);
	h.place(limit(acct(1), Side::Buy, 50, 3, 1));
	h.place(limit(acct(2), Side::Sell, 50, 2, 1));
	// 200 base for 1_000 quote; the taker's 2 quote and the maker's 1 base wait as fees.
	assert_eq!(
		h.fused.balances().collect::<Vec<_>>(),
		[
			(acct(1), QUOTE, 500, 500),
			(acct(1), BASE, 199, 0),
			(acct(2), QUOTE, 998, 0),
			(FEES, QUOTE, 7, 2),
			(FEES, BASE, 0, 1),
		]
	);
	for (account, asset, available, held) in h.fused.balances() {
		assert_eq!(h.fused.total(&account, asset), Some(available + held));
	}
	assert_eq!(h.fused.total(&acct(2), BASE), Some(0));
	// The first record of the next interval pays the fees out.
	h.now = 2_000;
	h.deposit(acct(1), QUOTE, 1);
	assert_eq!(h.fused.ledger().available(&FEES, QUOTE), 9);
	assert!(h.fused.balances().any(|key| key == (FEES, BASE, 1, 0)));
}

#[test]
fn a_total_that_overflows_is_none() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 500);
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	h.deposit(acct(1), QUOTE, u128::MAX - 500);
	assert_eq!(h.fused.total(&acct(1), QUOTE), Some(u128::MAX));
	h.deposit(acct(1), QUOTE, 1);
	assert_eq!(h.fused.total(&acct(1), QUOTE), None);
}

#[test]
fn state_hash_covers_both_halves() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 500);
	let hash = h.fused.state_hash();
	let mut ledger_only = h.clone();
	ledger_only.fused.ledger = Harness::new().fused.ledger;
	assert_ne!(ledger_only.fused.state_hash(), hash);
	let mut matcher_only = h.clone();
	matcher_only.fused.matcher = Harness::new().fused.matcher;
	assert_ne!(matcher_only.fused.state_hash(), hash);
	assert_eq!(h.clone().fused.state_hash(), hash);
}

#[test]
fn returns_never_come_from_the_journal() {
	let mut h = Harness::listed();
	let returns = Input::Returns(Returns {
		from: MATCHER_GROUP,
		first: h.next_seq(),
		last: h.next_seq(),
		credits: vec![(acct(1), QUOTE, 1)],
		closed: vec![],
		released: vec![],
	});
	let seq = h.next_seq();
	assert_eq!(
		h.try_apply(returns.clone()),
		Err(FusedError::ReturnsInJournal(seq))
	);
	// Before anything else, a wrong seq included.
	h.seq += 5;
	assert_eq!(
		h.try_apply(returns),
		Err(FusedError::ReturnsInJournal(seq + 5))
	);
}

#[test]
fn at_most_one_message_goes_to_the_only_matcher() {
	let message = Message::CancelAll {
		cancel: CancelAll {
			account: acct(1),
			market: None,
			nonce: 1,
			signer: Signer::Account,
		},
	};
	let to = |to| Outbound { to, message };
	assert_eq!(only_message(3, &[]), Ok(None));
	assert_eq!(only_message(3, &[to(MATCHER_GROUP)]), Ok(Some(message)));
	for messages in [
		vec![to(LEDGER_GROUP)],
		vec![to(MATCHER_GROUP), to(MATCHER_GROUP)],
	] {
		assert_eq!(only_message(3, &messages), Err(FusedError::Routing(3)));
	}
}

/// The ledger refuses orders while the exchange is draining, so no answer shows yet whether the
/// matcher knows the mode too.
#[test]
fn the_matcher_hears_the_chain_inputs_it_needs() {
	let (id, config, mode, account) = (0, config(), EngineMode::Draining, FEES);
	for (input, expected) in [
		(
			market_created(id, config),
			MatcherInput::MarketCreated {
				id,
				config,
				initial_price_ticks: 50,
			},
		),
		(
			Input::MarketUpdated { id, config },
			MatcherInput::MarketUpdated { id, config },
		),
		(
			Input::ModeChanged { mode },
			MatcherInput::ModeChanged { mode },
		),
		(
			Input::FeeAccountSet { account },
			MatcherInput::FeeAccountSet { account },
		),
		(Input::RunTriggeredStop, MatcherInput::RunTriggeredStop),
		(
			Input::Unfrozen {
				epoch: 4,
				ledger: vec![(account, QUOTE, 1)],
			},
			MatcherInput::Unfrozen { epoch: 4 },
		),
		(
			Input::EmergencyWithdrawn {
				who: account,
				asset: QUOTE,
				amount: 1,
			},
			MatcherInput::Advance,
		),
		(Input::TreasurySet { account }, MatcherInput::Advance),
	] {
		assert_eq!(forwarded(&input), expected);
	}
}

#[test]
fn a_record_the_ledger_refuses_changes_nothing() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	assert_eq!(
		h.try_apply(market_created(0, config())),
		Err(FusedError::Ledger(LedgerError::MarketExists(0)))
	);
	// `try_apply` checks that nothing changed, here and below.
	h.seq += 1;
	assert!(matches!(
		h.try_apply(Input::PlaceOrder(limit(acct(1), Side::Buy, 50, 1, 2))),
		Err(FusedError::Ledger(LedgerError::SeqGap { .. }))
	));
	h.seq -= 1;
	h.now -= 2;
	assert!(matches!(
		h.try_apply(Input::PlaceOrder(limit(acct(1), Side::Buy, 50, 1, 2))),
		Err(FusedError::Ledger(LedgerError::TimeWentBack { .. }))
	));
}
