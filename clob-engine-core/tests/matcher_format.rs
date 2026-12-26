//! Pins the bytes a matcher keeps on disk: its records and its snapshots. If this fails, data
//! written by an older release no longer reads the same: raise `MATCHER_SNAPSHOT_VERSION`, and
//! say in the changelog what to do with it.

use clob_engine_core::{
	decode_matcher_snapshot, encode_matcher_snapshot,
	lock::{order_funds, stop_lock, OrderFunds},
	AccountId, Amend, Applied, CancelAll, CancelOrder, CancelReason, CancelTarget, EngineMode,
	FeeInterval, FillCap, Funds, Matcher, MatcherInput, MatcherRecord, Message, OrderKind, Output,
	PlaceOrder, PlaceStop, Return, Side, Signer, Source, StopKind, TimeInForce,
	MATCHER_SNAPSHOT_MAGIC, MATCHER_SNAPSHOT_VERSION,
};
use clob_primitives::{AssetKind, MarketConfig};
use scale_codec::Encode;
use sha3::{Digest, Keccak256};
use std::collections::BTreeSet;

const MAKER: AccountId = AccountId([1; 20]);
const TAKER: AccountId = AccountId([2; 20]);
const LEAVER: AccountId = AccountId([3; 20]);
const FEES: AccountId = AccountId([101; 20]);
const BASE: AssetKind = AssetKind::Asset(1);
const QUOTE: AssetKind = AssetKind::Native;
/// What a market buy may spend.
const BUDGET: u128 = 10_000;

const CONFIG: MarketConfig = MarketConfig {
	base: BASE,
	quote: QUOTE,
	tick_size: 10,
	lot_size: 100,
	maker_fee_bps: 10,
	taker_fee_bps: 20,
	enabled: true,
	band_up_bps: 1_000,
	band_down_bps: 1_000,
	max_open_orders: 50,
};

/// Not the defaults, and `records` answers differently with those.
fn fill_cap() -> FillCap {
	FillCap::new(2).expect("in range")
}

fn fee_interval() -> FeeInterval {
	FeeInterval::new(16).expect("not zero")
}

fn empty() -> Matcher {
	Matcher::default()
		.with_fill_cap(fill_cap())
		.with_fee_interval(fee_interval())
}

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

/// An order with the funds it needs.
fn place(order: PlaceOrder) -> Message {
	let (asset, amount) = match order_funds(&CONFIG, &order).expect("fits") {
		OrderFunds::Lock { asset, amount } => (asset, amount),
		OrderFunds::QuoteBudget => (QUOTE, BUDGET),
	};
	Message::Place {
		order,
		funds: Funds { asset, amount },
	}
}

fn market_buy(account: AccountId, qty_lots: u64, nonce: u64) -> Message {
	place(PlaceOrder {
		kind: OrderKind::Market,
		tif: TimeInForce::Ioc,
		..limit(account, Side::Buy, 0, qty_lots, nonce)
	})
}

fn buy_stop(kind: StopKind, trigger_ticks: u64, price_ticks: u64, nonce: u64) -> Message {
	let stop = PlaceStop {
		account: MAKER,
		market: 0,
		side: Side::Buy,
		kind,
		trigger_ticks,
		price_ticks,
		qty_lots: 1,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Agent([5; 32]),
	};
	let (asset, amount) = stop_lock(&CONFIG, &stop).expect("fits");
	Message::PlaceStop {
		stop,
		funds: Funds { asset, amount },
	}
}

fn amend(order_nonce: u64, price_ticks: u64, qty_lots: u64, nonce: u64) -> Message {
	Message::Amend {
		amend: Amend {
			account: MAKER,
			market: 0,
			order_nonce,
			price_ticks,
			qty_lots,
			nonce,
			expiry: u64::MAX,
			signer: Signer::Account,
		},
		base: 1_000,
		quote: 10_000,
	}
}

/// One run with every kind of input and message. It leaves every field of the state at
/// something other than its default.
fn records() -> Vec<MatcherRecord> {
	let created = |id| MatcherInput::MarketCreated {
		id,
		config: MarketConfig {
			max_open_orders: 100,
			..CONFIG
		},
		initial_price_ticks: 50,
	};
	let sell = |qty, nonce| place(limit(MAKER, Side::Sell, 52, qty, nonce));
	let messages = [
		sell(1, 1),
		// Its fees are paid out when the next interval starts.
		place(limit(TAKER, Side::Buy, 52, 1, 1)),
		buy_stop(StopKind::Limit, 53, 53, 3),
		buy_stop(StopKind::Limit, 53, 54, 4),
		buy_stop(StopKind::Market, 56, 0, 5),
		place(limit(MAKER, Side::Buy, 48, 5, 6)),
		place(PlaceOrder {
			tif: TimeInForce::PostOnly,
			..limit(MAKER, Side::Buy, 47, 5, 7)
		}),
		place(limit(MAKER, Side::Buy, 46, 5, 8)),
		// The first keeps its place in the queue and the second does not.
		amend(6, 48, 3, 9),
		amend(7, 48, 4, 10),
		Message::Cancel {
			cancel: CancelOrder {
				account: MAKER,
				market: 0,
				target: CancelTarget::Nonce(8),
				signer: Signer::Account,
			},
		},
		place(limit(LEAVER, Side::Buy, 47, 1, 1)),
		place(limit(LEAVER, Side::Buy, 46, 1, 2)),
		Message::ReleaseFor {
			withdraw_id: 9,
			account: LEAVER,
			asset: QUOTE,
			need: 1,
		},
		Message::CancelAll {
			cancel: CancelAll {
				account: LEAVER,
				market: Some(0),
				nonce: 3,
				signer: Signer::Account,
			},
		},
		place(limit(MAKER, Side::Sell, 53, 1, 11)),
		place(limit(MAKER, Side::Sell, 53, 1, 12)),
		place(limit(MAKER, Side::Sell, 53, 4, 13)),
		// Stops at the fill cap. Its price queues two stops.
		market_buy(TAKER, 5, 2),
	];
	let messages = messages
		.into_iter()
		.zip(1u64..)
		.map(|(message, n)| MatcherInput::Message {
			source: Source {
				from: 7,
				seq: 10 * n,
			},
			message,
		});
	let before = [
		MatcherInput::FeeAccountSet { account: FEES },
		created(0),
		created(3),
		MatcherInput::MarketUpdated {
			id: 0,
			config: CONFIG,
		},
		MatcherInput::ModeChanged {
			mode: EngineMode::Frozen,
		},
		MatcherInput::Unfrozen { epoch: 1 },
	];
	let after = [
		MatcherInput::RunTriggeredStop,
		MatcherInput::Advance,
		MatcherInput::ModeChanged {
			mode: EngineMode::Draining,
		},
	];
	(1..)
		.zip(before.into_iter().chain(messages).chain(after))
		.map(|(seq, input)| MatcherRecord {
			seq,
			timestamp: 1_000 + seq,
			input,
		})
		.collect()
}

fn apply_all(matcher: &mut Matcher, records: &[MatcherRecord]) -> Vec<Applied> {
	let apply = |record| matcher.apply(record).expect("applies");
	records.iter().map(apply).collect()
}

fn hash(bytes: &[u8]) -> String {
	Keccak256::digest(bytes)
		.iter()
		.map(|byte| format!("{byte:02x}"))
		.collect()
}

#[test]
fn stored_bytes_are_pinned() {
	let records = records();
	// The first byte of an encoded input is its variant, and so is that of a message.
	let kinds: BTreeSet<u8> = records.iter().map(|r| r.input.encode()[0]).collect();
	assert_eq!(kinds, (0..=7).collect(), "every kind of input");
	let messages = records.iter().filter_map(|record| match &record.input {
		MatcherInput::Message { message, .. } => Some(message.encode()[0]),
		_ => None,
	});
	assert_eq!(messages.collect::<BTreeSet<u8>>(), (0..=5).collect());

	let mut matcher = empty();
	let applied = apply_all(&mut matcher, &records);
	assert_eq!(matcher.mode(), EngineMode::Draining);
	assert_eq!(matcher.applied(7), 190);
	assert_eq!(matcher.open_orders().count(), 3);
	assert_eq!(matcher.open_stops().count(), 2);
	assert_eq!(matcher.triggered_len(), 1);
	assert_eq!(matcher.accruals().count(), 2);
	let pays_fees = |applied: &Applied| {
		let to_fees = |r: &Return| matches!(r, Return::Credit { account: FEES, .. });
		applied.returns.iter().any(to_fees)
	};
	assert!(applied.iter().any(pays_fees), "fees were paid out");

	let snapshot = encode_matcher_snapshot(&matcher);
	assert_eq!(snapshot[..8], MATCHER_SNAPSHOT_MAGIC);
	assert_eq!(snapshot[8..12], MATCHER_SNAPSHOT_VERSION.to_le_bytes());
	assert_eq!(
		[&records.encode(), &snapshot].map(|bytes| hash(bytes)),
		[
			"d837a6c73f58813c07177f46858d684a50cd697cdb29593b84668128a6cd5eb5",
			"b03232ad22353f9c7421860208a8d0a6b670ad20d6d1949cbdff1c3caa11f59e"
		],
		"records, snapshot"
	);
}

#[test]
fn a_version_7_snapshot_is_refused() {
	let matcher = empty();
	let decode = |bytes: &[u8]| decode_matcher_snapshot(bytes, 0, fill_cap(), fee_interval());
	let good = encode_matcher_snapshot(&matcher);
	assert_eq!(decode(&good), Ok(matcher));
	for version in (0..=7).chain([9]) {
		let mut other: Vec<u8> = good.clone();
		other[8..12].copy_from_slice(&u32::to_le_bytes(version));
		assert_eq!(decode(&other), Err("unknown version"), "{version}");
	}
	// The header release 0.2.1 writes: the same magic, then version 7.
	let mut old = b"CLOBSNAP\x07\x00\x00\x00".to_vec();
	old.resize(good.len(), 0);
	assert_eq!(decode(&old), Err("unknown version"));
}

#[test]
fn derived_indexes_are_rebuilt_on_decode() {
	let mut matcher = empty();
	for record in records() {
		matcher.apply(&record).expect("applies");
		let bytes = encode_matcher_snapshot(&matcher);
		let decoded = decode_matcher_snapshot(&bytes, record.seq, fill_cap(), fee_interval());
		// Equality covers the derived fields too, and the configuration.
		assert_eq!(decoded.as_ref(), Ok(&matcher), "after {record:?}");
	}
}

/// From a snapshot after any record, the rest of the journal gives what it gave.
#[test]
fn snapshot_then_replay_equals_straight_replay() {
	let records = records();
	let mut straight = empty();
	let expected = apply_all(&mut straight, &records);
	let capped = |output: &Output| {
		let reason = CancelReason::FillLimit;
		matches!(output, Output::OrderCancelled { reason: r, .. } if *r == reason)
	};
	assert!(expected.iter().flat_map(|a| &a.outputs).any(capped));

	let mut live = empty();
	for at in 0..=records.len() {
		let seq = live.last_seq();
		let bytes = encode_matcher_snapshot(&live);
		let mut restored =
			decode_matcher_snapshot(&bytes, seq, fill_cap(), fee_interval()).expect("decodes");
		assert_eq!(apply_all(&mut restored, &records[at..]), expected[at..]);
		assert_eq!(restored, straight, "restored after record {seq}");
		assert_eq!(restored.state_hash(), straight.state_hash());
		if let Some(record) = records.get(at) {
			live.apply(record).expect("applies");
		}
	}

	// Each of the two settings matters to this journal, so losing one would show.
	for (cap, interval) in [
		(FillCap::default(), fee_interval()),
		(fill_cap(), FeeInterval::default()),
	] {
		let bytes = encode_matcher_snapshot(&empty());
		let mut other = decode_matcher_snapshot(&bytes, 0, cap, interval).expect("decodes");
		assert_ne!(apply_all(&mut other, &records), expected);
	}
}
