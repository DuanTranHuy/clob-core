//! Matching throughput: limit orders on one market, about half of them crossing.
//!
//! It times the matcher alone: each order comes with its funds, and nobody books the returns.
//! Design target: about 100k orders per second on one core. This benchmark measures progress
//! toward that target; its result is not a claim. Run:
//! `cargo bench --manifest-path clob-engine-core/Cargo.toml --bench matching`.

use clob_engine_core::{
	lock::lock_of, AccountId, Funds, Matcher, MatcherInput, MatcherRecord, Message, OrderKind,
	PlaceOrder, Side, Signer, Source, TimeInForce,
};
use clob_primitives::{AssetKind, MarketConfig};
use criterion::{criterion_group, criterion_main, BatchSize, Criterion, Throughput};
use std::hint::black_box;

const ORDERS: u64 = 10_000;
const ACCOUNTS: u8 = 100;
const CONFIG: MarketConfig = MarketConfig {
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

fn record(seq: u64, input: MatcherInput) -> MatcherRecord {
	MatcherRecord {
		seq,
		timestamp: seq,
		input,
	}
}

/// A listed market with an empty book.
fn setup() -> Matcher {
	let mut matcher = Matcher::default();
	let inputs = [
		MatcherInput::FeeAccountSet {
			account: AccountId([201; 20]),
		},
		MatcherInput::MarketCreated {
			id: 0,
			config: CONFIG,
			initial_price_ticks: 1_000,
		},
	];
	for (seq, input) in (1..).zip(inputs) {
		matcher.apply(&record(seq, input)).expect("setup applies");
	}
	matcher
}

/// `ORDERS` deterministic limit orders priced 990..=1010 around a mid of 1000, each with the
/// funds it locks.
fn orders(first_seq: u64) -> Vec<MatcherRecord> {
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
			let (asset, amount) =
				lock_of(&CONFIG, order.side, order.price_ticks, order.qty_lots).expect("fits");
			let seq = first_seq + i;
			let input = MatcherInput::Message {
				source: Source { from: 0, seq },
				message: Message::Place {
					order,
					funds: Funds { asset, amount },
				},
			};
			record(seq, input)
		})
		.collect()
}

fn matching(c: &mut Criterion) {
	let matcher = setup();
	let records = orders(matcher.last_seq() + 1);
	let mut group = c.benchmark_group("matching");
	group.throughput(Throughput::Elements(ORDERS));
	group.bench_function("limit_orders", |b| {
		b.iter_batched(
			|| matcher.clone(),
			|mut matcher| {
				for record in &records {
					black_box(matcher.apply(record).expect("order applies"));
				}
				matcher
			},
			BatchSize::LargeInput,
		)
	});
	group.finish();
}

criterion_group!(benches, matching);
criterion_main!(benches);
