//! Pins the bytes a running exchange keeps on disk. If this fails, records or snapshots
//! written by an older release no longer give the same state: raise `SNAPSHOT_VERSION` and
//! say in the changelog what to do with old data.

use clob_engine_core::{
	decode_snapshot, encode_snapshot, AccountId, ApproveAgent, Engine, Input, OrderKind,
	PlaceOrder, PlaceStop, Record, Side, Signer, StopKind, TimeInForce, SNAPSHOT_VERSION,
};
use clob_primitives::{AssetKind, MarketConfig};

const MAKER: AccountId = AccountId([1; 20]);
const TAKER: AccountId = AccountId([2; 20]);

fn limit(account: AccountId, side: Side, price_ticks: u64, qty_lots: u64, nonce: u64) -> Input {
	Input::PlaceOrder(PlaceOrder {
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
	})
}

/// Records that leave something in every part of the state.
fn records() -> Vec<Record> {
	let config = MarketConfig {
		base: AssetKind::Asset(1),
		quote: AssetKind::Native,
		tick_size: 10,
		lot_size: 100,
		maker_fee_bps: 10,
		taker_fee_bps: 20,
		enabled: true,
		band_up_bps: 1_000,
		band_down_bps: 1_000,
		max_open_orders: 100,
	};
	let mut inputs = vec![
		Input::ChainBlock {
			number: 7,
			hash: [7; 32],
			timestamp_ms: 700,
			inputs: 8,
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
	];
	for who in [MAKER, TAKER] {
		for asset in [config.base, config.quote] {
			inputs.push(Input::Deposited {
				who,
				asset,
				amount: 1_000_000,
			});
		}
	}
	inputs.push(Input::WithdrawRequested {
		id: 3,
		who: TAKER,
		asset: config.quote,
		amount: 500,
	});
	inputs.push(Input::ApproveAgent(ApproveAgent {
		account: MAKER,
		agent_key: [4; 65],
		key_type: 1,
		agent_id: [5; 32],
		nonce: 1,
		expiry: 1_000_000,
	}));
	let stop = |trigger_ticks, nonce| {
		Input::PlaceStop(PlaceStop {
			account: MAKER,
			market: 0,
			side: Side::Buy,
			kind: StopKind::Limit,
			trigger_ticks,
			price_ticks: trigger_ticks,
			qty_lots: 1,
			nonce,
			expiry: u64::MAX,
			signer: Signer::Account,
		})
	};
	inputs.push(stop(51, 2));
	inputs.push(stop(54, 3));
	inputs.push(limit(MAKER, Side::Sell, 52, 5, 4));
	inputs.push(limit(MAKER, Side::Buy, 48, 5, 5));
	// Trades at 52: one stop is queued, the other still waits.
	inputs.push(limit(TAKER, Side::Buy, 52, 2, 1));
	(1..)
		.zip(inputs)
		.map(|(seq, input)| Record {
			seq,
			timestamp: 1_000 + seq,
			input,
		})
		.collect()
}

#[test]
fn state_and_snapshot_bytes_are_pinned() {
	let mut engine = Engine::default();
	for record in records() {
		engine.apply(&record).expect("applies");
	}
	assert_eq!(engine.open_orders().count(), 2);
	assert_eq!(engine.open_stops().count(), 2);
	assert_eq!(engine.triggered_len(), 1);
	assert!(engine.payout(3).is_some());

	let hash: String = engine
		.state_hash()
		.iter()
		.map(|byte| format!("{byte:02x}"))
		.collect();
	assert_eq!(SNAPSHOT_VERSION, 7);
	assert_eq!(
		hash,
		"eda8d1b1dec077dbffd2b0dacff8896ce73df07ee5471c22ab07cd16bcc1997f"
	);
	let bytes = encode_snapshot(&engine);
	let snapshot = decode_snapshot(&bytes, engine.last_seq()).expect("decodes");
	assert_eq!(snapshot.engine, engine);
}
