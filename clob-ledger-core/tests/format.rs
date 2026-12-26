//! Pins the bytes an exchange depends on: the ledger's records, the snapshots of a ledger and of
//! a fused exchange, and the batches that go to the chain. If this fails, data written by an
//! older release no longer reads the same: raise the snapshot version that changed, and say in
//! the changelog what to do with old data. `clob-engine-core/tests/matcher_format.rs` pins the
//! matcher's.

mod common;

use clob_engine_core::{
	AccountId, AgentId, Amend, BatchBuilder, BatchLimits, CancelAll, CancelOrder, CancelReason,
	CancelTarget, EngineMode, FeeInterval, FillCap, OrderKind, Output, PlaceOrder, PlaceStop, Side,
	Signer, StopKind, TimeInForce,
};
use clob_ledger_core::{
	decode_fused_snapshot, decode_ledger_snapshot, encode_fused_snapshot, encode_ledger_snapshot,
	observe, ApproveAgent, Fused, Input, Ledger, LedgerConfig, Record, Returns, RevokeAgent,
	Routes, Step, LEDGER_SNAPSHOT_MAGIC, LEDGER_SNAPSHOT_VERSION,
};
use clob_primitives::{AssetKind, MarketConfig, MarketId};
use common::{market_created, BASE, FEES, QUOTE, TREASURY};
use scale_codec::Encode;
use std::collections::{BTreeMap, BTreeSet};

const MAKER: AccountId = AccountId([1; 20]);
const TAKER: AccountId = AccountId([2; 20]);
const AGENT: AgentId = [5; 32];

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

fn by_agent(order: PlaceOrder) -> Input {
	Input::PlaceOrder(PlaceOrder {
		signer: Signer::Agent(AGENT),
		..order
	})
}

fn buy_stop(kind: StopKind, trigger_ticks: u64, price_ticks: u64, nonce: u64) -> Input {
	Input::PlaceStop(PlaceStop {
		account: MAKER,
		market: 0,
		side: Side::Buy,
		kind,
		trigger_ticks,
		price_ticks,
		qty_lots: 1,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	})
}

fn amend(order_nonce: u64, price_ticks: u64, qty_lots: u64, nonce: u64) -> Input {
	Input::Amend(Amend {
		account: MAKER,
		market: 0,
		order_nonce,
		price_ticks,
		qty_lots,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	})
}

fn cancel(target: CancelTarget) -> Input {
	Input::CancelOrder(CancelOrder {
		account: MAKER,
		market: 0,
		target,
		signer: Signer::Account,
	})
}

fn cancel_all_of_taker(nonce: u64) -> Input {
	Input::CancelAll(CancelAll {
		account: TAKER,
		market: Some(0),
		nonce,
		signer: Signer::Account,
	})
}

fn agents() -> [Input; 2] {
	[
		Input::ApproveAgent(ApproveAgent {
			account: MAKER,
			agent_key: [4; 65],
			key_type: 1,
			agent_id: AGENT,
			nonce: 1,
			expiry: 1_000_000,
		}),
		Input::RevokeAgent(RevokeAgent {
			account: MAKER,
			agent_id: [6; 32],
			nonce: 2,
			signer: Signer::Account,
		}),
	]
}

fn withdraw(id: u64, who: AccountId, asset: AssetKind, amount: u128) -> Input {
	Input::WithdrawRequested {
		id,
		who,
		asset,
		amount,
	}
}

fn mode(mode: EngineMode) -> Input {
	Input::ModeChanged { mode }
}

/// Block `number`: its marker, which announces `extra` inputs more than follow, and its inputs.
fn block(number: u32, extra: u32, inputs: Vec<Input>) -> Vec<Input> {
	let marker = Input::ChainBlock {
		number,
		hash: [7; 32],
		timestamp_ms: 700,
		inputs: u32::try_from(inputs.len()).expect("few") + extra,
	};
	[vec![marker], inputs].concat()
}

/// The start of both journals: the accounts, market 0, and a freeze that starts epoch 1 with a
/// million of each asset for both users.
fn opening() -> Vec<Input> {
	let config = MarketConfig {
		band_up_bps: 1_000,
		band_down_bps: 1_000,
		max_open_orders: 50,
		..common::config()
	};
	vec![
		Input::TreasurySet { account: TREASURY },
		Input::FeeAccountSet { account: FEES },
		market_created(900, 800),
		Input::MarketUpdated { id: 0, config },
		Input::Deposited {
			who: MAKER,
			asset: QUOTE,
			amount: 9,
		},
		mode(EngineMode::Frozen),
		Input::EmergencyWithdrawn {
			who: MAKER,
			asset: QUOTE,
			amount: 9,
		},
		Input::Unfrozen {
			epoch: 1,
			ledger: vec![
				(MAKER, QUOTE, 1_000_000),
				(MAKER, BASE, 1_000_000),
				(TAKER, QUOTE, 1_000_000),
				(TAKER, BASE, 1_000_000),
			],
		},
	]
}

/// Request 3 stays open, 4 is paid, and 5 fails.
fn withdrawals() -> Vec<Input> {
	vec![
		withdraw(3, TAKER, QUOTE, 500),
		withdraw(4, TAKER, QUOTE, 500),
		withdraw(5, TAKER, QUOTE, 500),
		Input::Withdrawn { id: 4 },
		Input::WithdrawFailed { id: 5 },
		Input::WithdrawRejected { id: 6 },
		Input::BatchSettled {
			epoch: 0,
			batch_id: 2,
			seq_end: 3,
		},
	]
}

fn numbered(inputs: impl IntoIterator<Item = Input>) -> Vec<Record> {
	(1..)
		.zip(inputs)
		.map(|(seq, input)| Record {
			seq,
			timestamp: 1_000 + seq,
			input,
		})
		.collect()
}

/// Two matcher groups and a short wait: not the default, and `ledger_records` steps differently
/// with that.
fn ledger_config() -> LedgerConfig {
	LedgerConfig {
		routes: Routes::by_market(BTreeMap::from([(1, 2)]), 1),
		withdraw_blocks: 2,
		withdraw_answers: 64,
	}
}

/// A journal of a ledger with every kind of input. It leaves every field of the state at
/// something other than its default.
fn ledger_records() -> Vec<Record> {
	let in_market = |market: MarketId, order| Input::PlaceOrder(PlaceOrder { market, ..order });
	let mut opening = opening();
	opening.push(Input::MarketCreated {
		id: 1,
		config: common::config(),
		initial_price_ticks: 50,
		base_amount: 1,
		quote_amount: 1,
		base_credited: 0,
		quote_credited: 0,
	});
	let users = [
		in_market(0, limit(MAKER, Side::Sell, 52, 5, 3)),
		in_market(1, limit(MAKER, Side::Buy, 48, 5, 4)),
		by_agent(limit(MAKER, Side::Buy, 48, 5, 5)),
		buy_stop(StopKind::Limit, 51, 51, 6),
		amend(5, 48, 3, 7),
		cancel(CancelTarget::Nonce(5)),
		cancel_all_of_taker(1),
		Input::RunTriggeredStop,
		Input::Returns(Returns {
			from: 1,
			first: 1,
			last: 4,
			credits: vec![(MAKER, QUOTE, 2_400), (TAKER, BASE, 7)],
			closed: vec![(MAKER, 0, 1)],
			released: vec![],
		}),
	];
	// More than is free. Request 7 is passed on to group 2, and two blocks later both are
	// answered with what there is.
	let mut withdrawals = withdrawals();
	withdrawals.extend([7, 8].map(|id| withdraw(id, MAKER, BASE, 2_000_000)));
	let released = Input::Returns(Returns {
		from: 1,
		first: 5,
		last: 6,
		credits: vec![],
		closed: vec![],
		released: vec![7],
	});
	// Request 9 still waits, and the last block is not complete.
	let last = vec![
		withdraw(9, MAKER, QUOTE, 2_000_000),
		mode(EngineMode::Draining),
	];
	numbered(
		[
			block(5, 0, opening),
			agents().to_vec(),
			users.to_vec(),
			block(6, 0, withdrawals),
			vec![released],
			block(7, 0, vec![]),
			block(8, 1, last),
		]
		.concat(),
	)
}

fn fill_cap() -> FillCap {
	FillCap::new(1).expect("in range")
}

fn fee_interval() -> FeeInterval {
	FeeInterval::new(16).expect("not zero")
}

/// Not the default either.
const WITHDRAW_BLOCKS: u32 = 3;

fn empty_fused() -> Fused {
	Fused::new(fill_cap(), fee_interval(), WITHDRAW_BLOCKS)
}

/// The same for a fused exchange, whose journal never holds returns.
fn fused_records() -> Vec<Record> {
	let users = vec![
		buy_stop(StopKind::Limit, 51, 51, 3),
		buy_stop(StopKind::Limit, 51, 50, 4),
		buy_stop(StopKind::Market, 54, 0, 5),
		Input::PlaceOrder(limit(MAKER, Side::Sell, 52, 1, 6)),
		by_agent(limit(MAKER, Side::Buy, 48, 5, 7)),
		Input::PlaceOrder(PlaceOrder {
			tif: TimeInForce::PostOnly,
			..limit(MAKER, Side::Buy, 47, 5, 8)
		}),
		amend(7, 48, 3, 9),
		cancel(CancelTarget::Nonce(8)),
		// No order has this id.
		cancel(CancelTarget::Id(1)),
		cancel_all_of_taker(1),
		// More than the book holds, so it is refused.
		Input::PlaceOrder(PlaceOrder {
			tif: TimeInForce::Fok,
			..limit(TAKER, Side::Sell, 48, 100, 2)
		}),
		Input::PlaceOrder(limit(MAKER, Side::Sell, 52, 5, 10)),
		// One fill at 52, where the cap stops it. That triggers two stops: one runs and rests,
		// and the other stays queued.
		Input::PlaceOrder(PlaceOrder {
			kind: OrderKind::Market,
			tif: TimeInForce::Ioc,
			..limit(TAKER, Side::Buy, 0, 2, 3)
		}),
		Input::RunTriggeredStop,
		mode(EngineMode::Draining),
	];
	let chain = [opening(), withdrawals()].concat();
	numbered([block(7, 9, chain), agents().to_vec(), users].concat())
}

fn hash(bytes: &[u8]) -> String {
	clob_engine_core::hash::keccak256(bytes)
		.iter()
		.map(|byte| format!("{byte:02x}"))
		.collect()
}

/// The variants of the inputs: the first byte of an encoded one.
fn kinds(records: &[Record]) -> BTreeSet<u8> {
	let kind = |record: &Record| record.input.encode()[0];
	records.iter().map(kind).collect()
}

fn apply_to_ledger(ledger: &mut Ledger, records: &[Record]) -> Vec<Step> {
	let apply = |record| ledger.apply(record).expect("applies");
	records.iter().map(apply).collect()
}

fn apply_to_fused(fused: &mut Fused, records: &[Record]) -> Vec<Vec<Output>> {
	let apply = |record| fused.apply(record).expect("applies");
	records.iter().map(apply).collect()
}

fn restored_ledger(ledger: &Ledger) -> Ledger {
	let bytes = encode_ledger_snapshot(ledger);
	decode_ledger_snapshot(&bytes, ledger.last_seq(), ledger_config()).expect("decodes")
}

fn restored_fused(fused: &Fused) -> Fused {
	let (bytes, seq) = (
		encode_fused_snapshot(fused).expect("whole"),
		fused.ledger().last_seq(),
	);
	decode_fused_snapshot(&bytes, seq, fill_cap(), fee_interval(), WITHDRAW_BLOCKS)
		.expect("decodes")
}

#[test]
fn stored_bytes_are_pinned() {
	let ledger_records = ledger_records();
	assert_eq!(kinds(&ledger_records), (0..=22).collect(), "every input");
	let mut ledger = Ledger::default().with_config(ledger_config());
	apply_to_ledger(&mut ledger, &ledger_records);
	assert_eq!((ledger.epoch(), ledger.mode()), (1, EngineMode::Draining));
	assert!(ledger.payout(3).is_some() && ledger.payout(4).is_none());
	assert_eq!(ledger.waiting(9).map(|request| request.asked), Some(1));
	assert_eq!([0, 1].map(|id| ledger.open_legs(&MAKER, id)), [2, 1]);
	assert_eq!((ledger.applied(1), ledger.applied(2)), (6, 0));
	assert_eq!(ledger.agents_of(&MAKER).count(), 1);
	assert!(ledger.chain_cursor().is_some_and(|at| !at.is_complete()));

	let fused_records = fused_records();
	assert_eq!(kinds(&fused_records), (0..=21).collect());
	let mut fused = empty_fused();
	let mut builder = BatchBuilder::new(0, 0, 0);
	for record in &fused_records {
		let outputs = fused.apply(record).expect("applies");
		observe(&mut builder, record, &outputs).expect("in order");
	}
	assert_eq!(fused.matcher().open_orders().count(), 3);
	assert_eq!(fused.open_stops().count(), 2);
	assert_eq!(fused.triggered_len(), 1);
	assert_eq!(fused.matcher().accruals().count(), 2);
	let limits = BatchLimits {
		max_deltas: 10_000,
		max_withdrawals: 256,
	};
	let batches = builder.build(limits).expect("builds");
	assert_eq!(batches.len(), 1);

	let snapshot = encode_ledger_snapshot(&ledger);
	assert_eq!(snapshot[..8], LEDGER_SNAPSHOT_MAGIC);
	assert_eq!(snapshot[8..12], LEDGER_SNAPSHOT_VERSION.to_le_bytes());
	assert_eq!(
		[
			ledger_records.encode(),
			snapshot,
			batches.encode(),
			encode_fused_snapshot(&fused).expect("whole"),
		]
		.map(|bytes: Vec<u8>| hash(&bytes)),
		[
			"fb2e705633f0bcaebe42770e2b352d0c339583db7a180e6ae16c2eeb78b5a622",
			"ceaaf5b1c525a05f60d9a036f4c473dfa19df8069ef1e4baad7b2b05a1094809",
			"92aee7dd404adc971ee1847227d5b20b8c43968ef6579f46406090a6f048e535",
			"2bb081edd0688a020c52697740d0637073c5adb43fd09fd49e2e79a5433544ce"
		],
		"records, ledger snapshot, batches, fused snapshot"
	);
}

#[test]
fn derived_indexes_are_rebuilt_on_decode() {
	// Equality covers the matcher's derived fields too, and the configuration.
	let mut ledger = Ledger::default().with_config(ledger_config());
	for record in ledger_records() {
		ledger.apply(&record).expect("applies");
		assert_eq!(restored_ledger(&ledger), ledger, "after {record:?}");
	}
	let mut fused = empty_fused();
	for record in fused_records() {
		fused.apply(&record).expect("applies");
		assert_eq!(restored_fused(&fused), fused, "after {record:?}");
	}
}

/// From a snapshot after any record, the rest of the journal gives what it gave.
#[test]
fn ledger_snapshot_then_replay_equals_straight_replay() {
	let records = ledger_records();
	let empty = Ledger::default().with_config(ledger_config());
	let mut straight = empty.clone();
	let expected = apply_to_ledger(&mut straight, &records);
	let mut live = empty.clone();
	for at in 0..=records.len() {
		let mut restored = restored_ledger(&live);
		assert_eq!(
			apply_to_ledger(&mut restored, &records[at..]),
			expected[at..]
		);
		assert_eq!(restored, straight, "restored after {at} records");
		assert_eq!(restored.state_hash(), straight.state_hash());
		if let Some(record) = records.get(at) {
			live.apply(record).expect("applies");
		}
	}

	// The routes and the bound both matter to this journal, so losing one would show.
	for config in [
		LedgerConfig {
			routes: Routes::single(1),
			..ledger_config()
		},
		LedgerConfig {
			withdraw_blocks: 20,
			..ledger_config()
		},
	] {
		let bytes = encode_ledger_snapshot(&empty);
		let mut other = decode_ledger_snapshot(&bytes, 0, config).expect("decodes");
		assert_ne!(apply_to_ledger(&mut other, &records), expected);
	}
}

#[test]
fn fused_snapshot_then_replay_equals_straight_replay() {
	let records = fused_records();
	let mut straight = empty_fused();
	let expected = apply_to_fused(&mut straight, &records);
	let capped = |output: &Output| {
		let reason = CancelReason::FillLimit;
		matches!(output, Output::OrderCancelled { reason: r, .. } if *r == reason)
	};
	assert!(expected.iter().flatten().any(capped));
	let mut live = empty_fused();
	for at in 0..=records.len() {
		let mut restored = restored_fused(&live);
		assert_eq!(
			apply_to_fused(&mut restored, &records[at..]),
			expected[at..]
		);
		assert_eq!(restored, straight, "restored after {at} records");
		assert_eq!(restored.state_hash(), straight.state_hash());
		if let Some(record) = records.get(at) {
			live.apply(record).expect("applies");
		}
	}

	// Nothing waits in a fused exchange, so its answers do not show `withdraw_blocks`.
	let bytes = encode_fused_snapshot(&straight).expect("whole");
	let decode = |cap, interval, blocks| {
		decode_fused_snapshot(&bytes, straight.ledger().last_seq(), cap, interval, blocks)
			.expect("decodes")
	};
	assert_ne!(decode(fill_cap(), fee_interval(), 20), straight);
	assert_ne!(decode(fill_cap(), FeeInterval::default(), 3), straight);
	assert_ne!(decode(FillCap::default(), fee_interval(), 3), straight);
	// Each can be read back, to store it beside the journal.
	let restored = restored_fused(&straight);
	assert_eq!(restored.fill_cap(), fill_cap());
	assert_eq!(restored.fee_interval().get(), fee_interval().get());
	assert_eq!(restored.withdraw_blocks(), WITHDRAW_BLOCKS);
}
