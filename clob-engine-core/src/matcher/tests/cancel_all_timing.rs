//! The cost of one cancel-all. It is a single record, applied in one step so that it cancels
//! exactly what is open when it applies; the matching thread serves nobody else meanwhile.
//! The step must therefore stay linear in what the account has open, with a small constant,
//! wherever its orders rest.
//!
//! `cancel_all_stays_linear` runs with every test and fails on a cost far above linear. The
//! numbers come from the timing run, by hand:
//!
//! `cargo test --release -p clob-engine-core cancel_all_timing -- --ignored --nocapture`

use super::{
	cap_timing::{apply_next, loaded},
	*,
};
use std::time::{Duration, Instant};

/// Applies account 1's cancel-all as the next record and returns how long it took. Panics
/// unless it cancelled `expected` orders.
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

fn best_of(runs: usize, mut measure: impl FnMut() -> Duration) -> Option<Duration> {
	(0..runs).map(|_| measure()).min()
}

/// A tripwire, not a benchmark: 20,000 cancels measure a few milliseconds in a release
/// build, and the limit leaves room for a debug build on a busy machine. A cost that grows
/// with the square of the account's orders lands far above it.
#[test]
fn cancel_all_stays_linear() {
	const LIMIT: Duration = Duration::from_millis(750);
	let resting = best_of(2, || {
		let mut matcher = loaded(8, 2_500);
		timed_cancel_all(&mut matcher, 20_000)
	});
	assert!(resting < Some(LIMIT), "20,000 resting orders: {resting:?}");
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
}
