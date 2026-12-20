//! Timing of the open-order cap check, not a test of behaviour. Run it by hand:
//!
//! `cargo test --release -p clob-engine-core cap_check_timing -- --ignored --nocapture`

use super::*;
use crate::{CancelOrder, CancelTarget, Record};
use std::time::Instant;

const PAIRS: u64 = 20_000;

/// An engine where account 1 rests `per_market` buys in each of `markets` markets, and the
/// seq of its last record.
pub(super) fn loaded(markets: u32, per_market: u64) -> (Engine, Seq) {
	let mut engine = Engine::default();
	let mut seq = 0;
	let mut apply = |engine: &mut Engine, input| {
		seq += 1;
		let record = Record {
			seq,
			timestamp: 1_000,
			input,
		};
		engine.apply(&record).expect("record applies");
		seq
	};
	apply(&mut engine, Input::TreasurySet { account: TREASURY });
	apply(&mut engine, Input::FeeAccountSet { account: FEES });
	apply(
		&mut engine,
		Input::Deposited {
			who: acct(1),
			asset: QUOTE,
			amount: u128::MAX / 2,
		},
	);
	for id in 0..markets {
		apply(
			&mut engine,
			Input::MarketCreated {
				id,
				config: MarketConfig {
					max_open_orders: u32::MAX,
					..config()
				},
				initial_price_ticks: 50,
				base_amount: 1,
				quote_amount: 1,
				base_credited: 0,
				quote_credited: 0,
			},
		);
	}
	let mut nonce = 0;
	for id in 0..markets {
		for _ in 0..per_market {
			nonce += 1;
			apply(
				&mut engine,
				Input::PlaceOrder(PlaceOrder {
					market: id,
					..limit(acct(1), Side::Buy, 46, 1, nonce)
				}),
			);
		}
	}
	let last = engine.last_seq();
	(engine, last)
}

/// Nanoseconds per place-and-cancel pair in market 0, each pair a resting GTC buy and its
/// cancel by id.
fn pair_nanos(markets: u32, per_market: u64) -> u128 {
	let (mut engine, mut seq) = loaded(markets, per_market);
	let mut nonce = u64::from(markets) * per_market;
	let started = Instant::now();
	for _ in 0..PAIRS {
		nonce += 1;
		seq += 1;
		let placed = engine
			.apply(&Record {
				seq,
				timestamp: 1_000,
				input: Input::PlaceOrder(limit(acct(1), Side::Buy, 47, 1, nonce)),
			})
			.expect("place applies");
		assert!(matches!(placed.last(), Some(Output::OrderRested { .. })));
		seq += 1;
		engine
			.apply(&Record {
				seq,
				timestamp: 1_000,
				input: Input::CancelOrder(CancelOrder {
					account: acct(1),
					market: 0,
					target: CancelTarget::Id(seq - 1),
					signer: Signer::Account,
				}),
			})
			.expect("cancel applies");
	}
	started.elapsed().as_nanos() / u128::from(PAIRS)
}

#[test]
#[ignore = "timing, run by hand"]
fn cap_check_timing() {
	for (label, markets, per_market) in [
		("0 open", 1, 0),
		("200 in 1 market", 1, 200),
		("200 in each of 8 markets", 8, 200),
		("5,000 in 1 market", 1, 5_000),
		("5,000 over 8 markets", 8, 625),
	] {
		// The first run warms the allocator and caches; the best of three is reported.
		let best = (0..3)
			.map(|_| pair_nanos(markets, per_market))
			.min()
			.unwrap_or(0);
		println!("{label}: {best} ns per place-and-cancel pair");
	}
}
