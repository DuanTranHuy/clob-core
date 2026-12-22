//! Pins the bytes an exchange depends on: the records and snapshots it keeps on disk, and the
//! batches it sends to the chain. If this fails, data written by an older release no longer
//! reads the same: raise `SNAPSHOT_VERSION`, and say in the changelog what to do with it.

use clob_engine_core::{
	decode_snapshot, encode_snapshot, AccountId, AgentId, Amend, ApproveAgent, BatchBuilder,
	BatchLimits, CancelAll, CancelOrder, CancelTarget, Engine, EngineMode, Input, OrderKind,
	PlaceOrder, PlaceStop, Record, RevokeAgent, Side, Signer, StopKind, TimeInForce,
};
use clob_primitives::{AssetKind, MarketConfig};
use scale_codec::Encode;
use sha3::{Digest, Keccak256};
use std::collections::BTreeSet;

const MAKER: AccountId = AccountId([1; 20]);
const TAKER: AccountId = AccountId([2; 20]);
const AGENT: AgentId = [5; 32];
const BASE: AssetKind = AssetKind::Asset(1);
const QUOTE: AssetKind = AssetKind::Native;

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

fn cancel(target: CancelTarget) -> Input {
	Input::CancelOrder(CancelOrder {
		account: MAKER,
		market: 0,
		target,
		signer: Signer::Account,
	})
}

fn withdraw(id: u64) -> Input {
	Input::WithdrawRequested {
		id,
		who: TAKER,
		asset: QUOTE,
		amount: 500,
	}
}

/// One run with every kind of input. It leaves every field of the state at something other
/// than its default.
fn records() -> Vec<Record> {
	let config = MarketConfig {
		base: BASE,
		quote: QUOTE,
		tick_size: 10,
		lot_size: 100,
		maker_fee_bps: 10,
		taker_fee_bps: 20,
		enabled: true,
		band_up_bps: 1_000,
		band_down_bps: 1_000,
		max_open_orders: 100,
	};
	let chain = [
		Input::ChainBlock {
			number: 7,
			hash: [7; 32],
			timestamp_ms: 700,
			inputs: 20,
		},
		Input::TreasurySet {
			account: AccountId([100; 20]),
		},
		Input::FeeAccountSet {
			account: AccountId([101; 20]),
		},
		Input::MarketCreated {
			id: 0,
			config,
			initial_price_ticks: 50,
			base_amount: 1_000,
			quote_amount: 1_000,
			base_credited: 900,
			quote_credited: 800,
		},
		Input::MarketUpdated {
			id: 0,
			config: MarketConfig {
				max_open_orders: 50,
				..config
			},
		},
		Input::Deposited {
			who: MAKER,
			asset: QUOTE,
			amount: 9,
		},
		// A freeze and its end: epoch 1 starts with the balances in `ledger`.
		Input::ModeChanged {
			mode: EngineMode::Frozen,
		},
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
		// Request 3 stays open.
		withdraw(3),
		withdraw(4),
		withdraw(5),
		Input::Withdrawn { id: 4 },
		Input::WithdrawFailed { id: 5 },
		Input::WithdrawRejected { id: 6 },
		Input::BatchSettled {
			epoch: 0,
			batch_id: 2,
			seq_end: 3,
		},
	];
	let users = [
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
		buy_stop(StopKind::Limit, 51, 51, 3),
		buy_stop(StopKind::Limit, 51, 50, 4),
		buy_stop(StopKind::Market, 54, 0, 5),
		Input::PlaceOrder(limit(MAKER, Side::Sell, 52, 5, 6)),
		Input::PlaceOrder(PlaceOrder {
			signer: Signer::Agent(AGENT),
			..limit(MAKER, Side::Buy, 48, 5, 7)
		}),
		Input::PlaceOrder(PlaceOrder {
			tif: TimeInForce::PostOnly,
			..limit(MAKER, Side::Buy, 47, 5, 8)
		}),
		Input::Amend(Amend {
			account: MAKER,
			market: 0,
			order_nonce: 7,
			price_ticks: 48,
			qty_lots: 3,
			nonce: 9,
			expiry: u64::MAX,
			signer: Signer::Account,
		}),
		cancel(CancelTarget::Nonce(8)),
		// No order has this id.
		cancel(CancelTarget::Id(1)),
		Input::CancelAll(CancelAll {
			account: TAKER,
			market: Some(0),
			nonce: 1,
			signer: Signer::Account,
		}),
		// More than the book holds, so it is refused.
		Input::PlaceOrder(PlaceOrder {
			tif: TimeInForce::Fok,
			..limit(TAKER, Side::Sell, 48, 100, 2)
		}),
		// Trades at 52, which triggers two stops. One runs and rests; the other stays queued.
		Input::PlaceOrder(PlaceOrder {
			kind: OrderKind::Market,
			tif: TimeInForce::Ioc,
			..limit(TAKER, Side::Buy, 0, 2, 3)
		}),
		Input::RunTriggeredStop,
		Input::ModeChanged {
			mode: EngineMode::Draining,
		},
	];
	(1..)
		.zip(chain.into_iter().chain(users))
		.map(|(seq, input)| Record {
			seq,
			timestamp: 1_000 + seq,
			input,
		})
		.collect()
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
	// The first byte of an encoded input is its variant.
	let kinds: BTreeSet<u8> = records
		.iter()
		.map(|record| record.input.encode()[0])
		.collect();
	assert_eq!(kinds, (0..=21).collect(), "every kind of input");

	let mut engine = Engine::default();
	let mut builder = BatchBuilder::new(0, 0, 0);
	for record in &records {
		let outputs = engine.apply(record).expect("applies");
		builder.observe(record, &outputs).expect("in order");
	}
	assert_eq!(engine.epoch(), 1);
	assert_eq!(engine.mode(), EngineMode::Draining);
	assert_eq!(engine.open_orders().count(), 3);
	assert_eq!(engine.open_stops().count(), 2);
	assert_eq!(engine.triggered_len(), 1);
	assert!(engine.payout(3).is_some());

	let limits = BatchLimits {
		max_deltas: 10_000,
		max_withdrawals: 256,
	};
	let batches = builder.build(limits).expect("builds");
	let snapshot = encode_snapshot(&engine);
	assert_eq!(batches.len(), 1);
	assert_eq!(
		[&records.encode(), &batches.encode(), &snapshot].map(|bytes| hash(bytes)),
		[
			"c503926e3b1d9befbb306f98d3bb4fa45223c4b90a4c93f7b51ac2a0ab09b3c5",
			"141821ce7439046900b9cf3e31f3a06c09521b31900e7ddbfc37e06fa48ef917",
			"b78bbe1bb9863af9b8dbe88646388a71f7bf6ca853f894b51ee5e6d8ea094f81"
		],
		"records, batches, snapshot"
	);

	let decoded = decode_snapshot(&snapshot, engine.last_seq()).expect("decodes");
	assert_eq!(decoded.engine, engine);
}
