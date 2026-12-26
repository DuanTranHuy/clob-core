//! Timing of the open-order cap check, not a test of behaviour. Run it by hand:
//!
//! `cargo test --release --manifest-path clob-engine-core/Cargo.toml cap_check_timing -- --ignored --nocapture`

use super::*;
use std::time::Instant;

const PAIRS: u64 = 20_000;

/// Applies `input` as the next record. No harness: its checks would drown what is measured.
pub(super) fn apply_next(matcher: &mut Matcher, input: MatcherInput) -> Applied {
	let record = MatcherRecord {
		seq: matcher.last_seq() + 1,
		timestamp: 1_000,
		input,
	};
	matcher.apply(&record).expect("record applies")
}

/// Sends a buy of one lot with the funds it locks.
fn buy(matcher: &mut Matcher, order: PlaceOrder) -> Applied {
	let funds = quote(u128::from(order.price_ticks) * 10);
	let seq = matcher.last_seq() + 1;
	apply_next(matcher, message(seq, Message::Place { order, funds }))
}

/// A matcher where account 1 rests `per_market` buys in each of `markets` markets.
pub(super) fn loaded(markets: u32, per_market: u64) -> Matcher {
	let mut matcher = Matcher::default();
	apply_next(&mut matcher, MatcherInput::FeeAccountSet { account: FEES });
	for id in 0..markets {
		let config = MarketConfig {
			max_open_orders: u32::MAX,
			..config()
		};
		apply_next(&mut matcher, market_created(id, config));
	}
	let mut nonce = 0;
	for id in 0..markets {
		for _ in 0..per_market {
			nonce += 1;
			let order = PlaceOrder {
				market: id,
				..limit(acct(1), Side::Buy, 46, 1, nonce)
			};
			buy(&mut matcher, order);
		}
	}
	matcher
}

/// Nanoseconds per place-and-cancel pair in market 0, each pair a resting GTC buy and its
/// cancel by id.
fn pair_nanos(markets: u32, per_market: u64) -> u128 {
	let mut matcher = loaded(markets, per_market);
	let mut nonce = u64::from(markets) * per_market;
	let started = Instant::now();
	for _ in 0..PAIRS {
		nonce += 1;
		let placed = buy(&mut matcher, limit(acct(1), Side::Buy, 47, 1, nonce));
		assert!(matches!(
			placed.outputs.last(),
			Some(Output::OrderRested { .. })
		));
		let id = matcher.last_seq();
		let cancel = cancel_order(acct(1), 0, CancelTarget::Id(id));
		apply_next(&mut matcher, message(id + 1, Message::Cancel { cancel }));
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
