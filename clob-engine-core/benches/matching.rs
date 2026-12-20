//! Matching throughput: limit orders on one market, about half of them crossing.
//!
//! Design target: about 100k orders per second on one core. This
//! benchmark measures progress toward that target; its result is not a claim. Run:
//! `cargo bench -p clob-engine-core --bench matching`.

use clob_engine_core::{
	AccountId, Engine, Input, OrderKind, PlaceOrder, Record, Side, Signer, TimeInForce,
};
use clob_primitives::{AssetKind, MarketConfig};
use criterion::{criterion_group, criterion_main, BatchSize, Criterion, Throughput};
use std::hint::black_box;

const ORDERS: u64 = 10_000;
const ACCOUNTS: u8 = 100;

fn record(seq: u64, input: Input) -> Record {
	Record {
		seq,
		timestamp: seq,
		input,
	}
}

/// A listed market and `ACCOUNTS` accounts that can afford every order.
fn setup() -> Engine {
	let mut engine = Engine::default();
	let config = MarketConfig {
		band_up_bps: 0,
		band_down_bps: 0,
		max_open_orders: u32::MAX,
		base: AssetKind::Asset(1),
		quote: AssetKind::Native,
		tick_size: 10,
		lot_size: 100,
		maker_fee_bps: 10,
		taker_fee_bps: 20,
		enabled: true,
	};
	let mut inputs = vec![
		Input::TreasurySet {
			account: AccountId([200; 20]),
		},
		Input::FeeAccountSet {
			account: AccountId([201; 20]),
		},
		Input::MarketCreated {
			id: 0,
			config,
			initial_price_ticks: 1_000,
			base_amount: 1,
			quote_amount: 1,
			base_credited: 0,
			quote_credited: 0,
		},
	];
	for n in 0..ACCOUNTS {
		for asset in [config.base, config.quote] {
			inputs.push(Input::Deposited {
				who: AccountId([n; 20]),
				asset,
				amount: 1 << 100,
			});
		}
	}
	for (seq, input) in (1..).zip(inputs) {
		engine.apply(&record(seq, input)).expect("setup applies");
	}
	engine
}

/// `ORDERS` deterministic limit orders priced 990..=1010 around a mid of 1000.
fn orders(first_seq: u64) -> Vec<Record> {
	let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
	(0..ORDERS)
		.map(|i| {
			x ^= x << 13;
			x ^= x >> 7;
			x ^= x << 17;
			let account = AccountId([(x % u64::from(ACCOUNTS)) as u8; 20]);
			let order = PlaceOrder {
				account,
				market: 0,
				side: if (x >> 8) & 1 == 0 {
					Side::Buy
				} else {
					Side::Sell
				},
				price_ticks: 990 + (x >> 16) % 21,
				qty_lots: 1 + (x >> 32) % 10,
				tif: TimeInForce::Gtc,
				kind: OrderKind::Limit,
				nonce: i,
				expiry: u64::MAX,
				signer: Signer::Account,
			};
			record(first_seq + i, Input::PlaceOrder(order))
		})
		.collect()
}

fn matching(c: &mut Criterion) {
	let engine = setup();
	let records = orders(engine.last_seq() + 1);
	let mut group = c.benchmark_group("matching");
	group.throughput(Throughput::Elements(ORDERS));
	group.bench_function("limit_orders", |b| {
		b.iter_batched(
			|| engine.clone(),
			|mut engine| {
				for record in &records {
					black_box(engine.apply(record).expect("order applies"));
				}
				engine
			},
			BatchSize::LargeInput,
		)
	});
	group.finish();
}

criterion_group!(benches, matching);
criterion_main!(benches);
