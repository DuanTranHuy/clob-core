//! The cost of one cancel-all. It is a single record, applied in one step so that it cancels
//! exactly what is open when it applies; the matching thread serves nobody else meanwhile.
//! The step must therefore stay linear in what the account has open, with a small constant,
//! wherever its orders rest and wherever its stops wait.
//!
//! `cancel_all_stays_linear` runs with every test and fails on a cost far above linear. The
//! numbers come from the timing run, by hand:
//!
//! `cargo test --release -p clob-engine-core cancel_all_timing -- --ignored --nocapture`

use super::{cap_timing::loaded, stops::stop, *};
use crate::{engine::nonces::MAX_WALLET_NONCE_LEAD_MS, CancelAll, OrderId, StopKind};
use std::{
	collections::VecDeque,
	time::{Duration, Instant},
};

/// Its nonce is the furthest ahead a wallet may use, so it is above every order's.
fn cancel_all(account: AccountId, now: Timestamp) -> Input {
	Input::CancelAll(CancelAll {
		account,
		market: None,
		nonce: now + MAX_WALLET_NONCE_LEAD_MS,
		signer: Signer::Account,
	})
}

/// Applies account 1's cancel-all as the next record and returns how long it took. Panics
/// unless it cancelled `expected` orders and stops.
fn timed_cancel_all(engine: &mut Engine, expected: u64) -> Duration {
	let now = engine.last_timestamp();
	let record = Record {
		seq: engine.last_seq() + 1,
		timestamp: now,
		input: cancel_all(acct(1), now),
	};
	let started = Instant::now();
	let outputs = engine.apply(&record).expect("cancel-all applies");
	let elapsed = started.elapsed();
	assert!(
		matches!(
			outputs.last(),
			Some(Output::CancelledAll { count, .. }) if u64::from(*count) == expected
		),
		"{:?}",
		outputs.last()
	);
	assert_eq!(engine.open_order_count(&acct(1), 0), 0);
	elapsed
}

/// An engine whose triggered queue holds `per_account` stops of account 1 and as many of
/// account 2, alternating, and the queue's ids.
fn queued(per_account: u64) -> (Engine, Vec<OrderId>) {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
	h.apply(Input::FeeAccountSet { account: FEES });
	h.apply(Input::MarketCreated {
		id: 0,
		config: MarketConfig {
			max_open_orders: u32::MAX,
			..config()
		},
		initial_price_ticks: 50,
		base_amount: 1,
		quote_amount: 1,
		base_credited: 0,
		quote_credited: 0,
	});
	let mut engine = h.engine;
	let apply = |engine: &mut Engine, input| {
		let record = Record {
			seq: engine.last_seq() + 1,
			timestamp: engine.last_timestamp(),
			input,
		};
		engine.apply(&record).expect("record applies")
	};
	for n in [1, 2, 3] {
		for (asset, amount) in [(QUOTE, u128::MAX / 4), (BASE, 1_000_000)] {
			let who = acct(n);
			apply(&mut engine, Input::Deposited { who, asset, amount });
		}
	}
	for nonce in 0..per_account {
		for n in [1, 2] {
			let placed = stop(acct(n), Side::Buy, StopKind::Limit, 52, 53, 1, nonce);
			apply(&mut engine, Input::PlaceStop(placed));
		}
	}
	// One fill at 52, between accounts 2 and 3, reaches every stop.
	apply(
		&mut engine,
		Input::PlaceOrder(limit(acct(2), Side::Sell, 52, 1, per_account)),
	);
	apply(
		&mut engine,
		Input::PlaceOrder(limit(acct(3), Side::Buy, 52, 1, per_account)),
	);
	let ids: Vec<OrderId> = engine.triggered.iter().copied().collect();
	assert_eq!(ids.len() as u64, 2 * per_account);
	(engine, ids)
}

/// What taking account 1's stops out of the queue cost when each cancel walked the whole
/// queue (`VecDeque::retain`), on the same queue.
fn queue_walks(engine: &Engine, ids: &[OrderId]) -> Duration {
	let mut queue: VecDeque<OrderId> = ids.iter().copied().collect();
	let own: Vec<OrderId> = ids
		.iter()
		.copied()
		.filter(|id| engine.stop(*id).is_some_and(|stop| stop.account == acct(1)))
		.collect();
	let started = Instant::now();
	for id in own {
		queue.retain(|queued| *queued != id);
	}
	let elapsed = started.elapsed();
	assert_eq!(queue.len() * 2, ids.len());
	elapsed
}

fn best_of<T: Ord>(runs: usize, mut measure: impl FnMut() -> T) -> Option<T> {
	(0..runs).map(|_| measure()).min()
}

/// A tripwire, not a benchmark: 20,000 cancels measure a few milliseconds in a release
/// build, and the limit leaves room for a debug build on a busy machine. A cost that grows
/// with the square of the account's orders, or with the length of the triggered queue,
/// lands far above it: the queue walk this replaced took seconds here in a debug build.
#[test]
fn cancel_all_stays_linear() {
	const LIMIT: Duration = Duration::from_millis(750);
	let resting = best_of(2, || {
		let (mut engine, _) = loaded(8, 2_500);
		timed_cancel_all(&mut engine, 20_000)
	});
	assert!(resting < Some(LIMIT), "20,000 resting orders: {resting:?}");
	let queued_stops = best_of(2, || {
		let (mut engine, _) = queued(20_000);
		timed_cancel_all(&mut engine, 20_000)
	});
	assert!(
		queued_stops < Some(LIMIT),
		"20,000 queued stops: {queued_stops:?}"
	);
}

#[test]
#[ignore = "timing, run by hand"]
fn cancel_all_timing() {
	for (label, markets, per_market) in [
		("200 resting orders in 1 market", 1, 200),
		("5,000 resting orders over 25 markets", 25, 200),
		("20,000 resting orders over 100 markets", 100, 200),
		("20,000 resting orders in 1 market", 1, 20_000),
	] {
		let orders = u64::from(markets) * per_market;
		let best = best_of(5, || {
			let (mut engine, _) = loaded(markets, per_market);
			timed_cancel_all(&mut engine, orders)
		})
		.unwrap_or_default();
		println!(
			"cancel-all of {label}: {best:?} ({} ns per order)",
			best.as_nanos() / u128::from(orders)
		);
	}
	for per_account in [200, 5_000, 20_000] {
		let (engine, ids) = queued(per_account);
		let walked = best_of(3, || queue_walks(&engine, &ids)).unwrap_or_default();
		let best = best_of(5, || {
			let mut engine = engine.clone();
			timed_cancel_all(&mut engine, per_account)
		})
		.unwrap_or_default();
		println!(
			"cancel-all of {per_account} queued stops in a queue of {}: {best:?} ({} ns per \
			 stop); the queue walks alone took {walked:?} before",
			ids.len(),
			best.as_nanos() / u128::from(per_account)
		);
	}
}
