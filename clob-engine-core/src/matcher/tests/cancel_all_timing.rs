//! The cost of one cancel-all. It is a single record, applied in one step so that it cancels
//! exactly what is open when it applies; the matching thread serves nobody else meanwhile.
//! The step must therefore stay linear in what the account has open, with a small constant,
//! wherever its orders rest and its stops wait.
//!
//! `cancel_all_stays_linear` runs with every test and fails on a cost far above linear. The
//! numbers come from the timing run, by hand:
//!
//! `cargo test --release --manifest-path clob-engine-core/Cargo.toml cancel_all_timing -- --ignored --nocapture`

use super::{
	cap_timing::{apply_next, loaded},
	stops::stop,
	*,
};
use crate::{OrderId, StopKind};
use std::{
	collections::VecDeque,
	time::{Duration, Instant},
};

/// Applies account 1's cancel-all as the next record and returns how long it took. Panics
/// unless it cancelled `expected` orders and stops.
fn timed_cancel_all(matcher: &mut Matcher, expected: u64) -> Duration {
	let cancel = cancel_all(acct(1), None);
	let input = message(matcher.last_seq() + 1, Message::CancelAll { cancel });
	let started = Instant::now();
	let applied = apply_next(matcher, input);
	let elapsed = started.elapsed();
	assert!(
		matches!(
			applied.outputs.last(),
			Some(Output::CancelledAll { count, .. }) if u64::from(*count) == expected
		),
		"{:?}",
		applied.outputs.last()
	);
	assert_eq!(matcher.open_order_count(&acct(1), 0), 0);
	elapsed
}

/// A matcher whose triggered queue holds `per_account` stops of account 1 and as many of
/// account 2, alternating, and the queue's ids.
fn queued(per_account: u64) -> (Matcher, Vec<OrderId>) {
	let mut matcher = loaded(1, 0);
	let send = |matcher: &mut Matcher, sent| {
		let seq = matcher.last_seq() + 1;
		apply_next(matcher, message(seq, sent))
	};
	for nonce in 0..per_account {
		for n in [1, 2] {
			let stop = stop(acct(n), Side::Buy, StopKind::Limit, 52, 53, 1, nonce);
			let funds = quote(530);
			send(&mut matcher, Message::PlaceStop { stop, funds });
		}
	}
	// One fill at 52, between accounts 2 and 3, reaches every stop.
	let base = Funds {
		asset: BASE,
		amount: 100,
	};
	for (n, side, funds) in [(2, Side::Sell, base), (3, Side::Buy, quote(520))] {
		let order = limit(acct(n), side, 52, 1, per_account);
		send(&mut matcher, Message::Place { order, funds });
	}
	let ids: Vec<OrderId> = matcher.triggered.iter().copied().collect();
	assert_eq!(ids.len() as u64, 2 * per_account);
	(matcher, ids)
}

/// What taking account 1's stops out of the queue costs when each cancel walks the whole
/// queue (`VecDeque::retain`), on the same queue.
fn queue_walks(matcher: &Matcher, ids: &[OrderId]) -> Duration {
	let mut queue: VecDeque<OrderId> = ids.iter().copied().collect();
	let own: Vec<OrderId> = ids
		.iter()
		.copied()
		.filter(|id| {
			matcher
				.stop(*id)
				.is_some_and(|stop| stop.account == acct(1))
		})
		.collect();
	let started = Instant::now();
	for id in own {
		queue.retain(|queued| *queued != id);
	}
	let elapsed = started.elapsed();
	assert_eq!(queue.len() * 2, ids.len());
	elapsed
}

fn best_of(runs: usize, mut measure: impl FnMut() -> Duration) -> Option<Duration> {
	(0..runs).map(|_| measure()).min()
}

/// A tripwire, not a benchmark: 20,000 cancels measure a few milliseconds in a release
/// build, and the limit leaves room for a debug build on a busy machine. A cost that grows
/// with the square of the account's orders, or with the length of the triggered queue, lands
/// far above it.
#[test]
fn cancel_all_stays_linear() {
	const LIMIT: Duration = Duration::from_millis(750);
	let resting = best_of(2, || {
		let mut matcher = loaded(8, 2_500);
		timed_cancel_all(&mut matcher, 20_000)
	});
	assert!(resting < Some(LIMIT), "20,000 resting orders: {resting:?}");
	let queued_stops = best_of(2, || {
		let (mut matcher, _) = queued(20_000);
		timed_cancel_all(&mut matcher, 20_000)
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
			let mut matcher = loaded(markets, per_market);
			timed_cancel_all(&mut matcher, orders)
		})
		.unwrap_or_default();
		println!(
			"cancel-all of {label}: {best:?} ({} ns per order)",
			best.as_nanos() / u128::from(orders)
		);
	}
	for per_account in [200, 5_000, 20_000] {
		let (matcher, ids) = queued(per_account);
		let walked = best_of(3, || queue_walks(&matcher, &ids)).unwrap_or_default();
		let best = best_of(5, || {
			let mut matcher = matcher.clone();
			timed_cancel_all(&mut matcher, per_account)
		})
		.unwrap_or_default();
		println!(
			"cancel-all of {per_account} queued stops in a queue of {}: {best:?} ({} ns per \
			 stop); walking the queue for each would add {walked:?}",
			ids.len(),
			best.as_nanos() / u128::from(per_account)
		);
	}
}
