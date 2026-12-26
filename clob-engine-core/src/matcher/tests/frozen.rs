//! What a new epoch drops and what it keeps.

use super::{
	stops::{placed, stop},
	triggers::queue,
	*,
};
use crate::{input::EngineMode, RejectReason, StopKind};

fn freeze(h: &mut Harness) {
	h.apply(MatcherInput::ModeChanged {
		mode: EngineMode::Frozen,
	});
}

/// Frozen, with an order on either side, a pending and a queued stop, fees that wait, and the
/// last price at 52.
fn full() -> Harness {
	let mut h = funded();
	h.place(limit(acct(2), Side::Sell, 52, 2, 1));
	h.place(limit(acct(1), Side::Buy, 52, 2, 1));
	h.place(limit(acct(1), Side::Buy, 48, 1, 2));
	h.place(limit(acct(2), Side::Sell, 55, 1, 2));
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 3),
	);
	let queued = placed(
		&mut h,
		stop(acct(2), Side::Sell, StopKind::Market, 45, 0, 1, 3),
	);
	queue(&mut h, queued);
	freeze(&mut h);
	assert!(h.held(acct(1), QUOTE) > 0 && h.held(acct(2), BASE) > 0);
	assert_eq!(h.matcher.accruals().count(), 2);
	assert!(h.matcher.has_triggered());
	h
}

/// Not even the fees, although the record is the first of its interval and would pay them. The
/// harness checks that no money is left.
#[test]
fn unfrozen_emits_no_returns() {
	let mut h = full();
	h.now = 5_000;
	let applied = h.apply(MatcherInput::Unfrozen { epoch: 1 });
	assert_eq!(applied, Applied::default());
	h.now = 9_000;
	assert_eq!(h.apply(MatcherInput::Advance), Applied::default());
}

/// Field by field against a matcher that only ever saw the market and its last price.
#[test]
fn unfrozen_leaves_only_the_markets_and_the_fee_account() {
	let mut h = full();
	h.apply(MatcherInput::Unfrozen { epoch: 1 });
	let mut fresh = Harness::listed().matcher;
	fresh.markets.get_mut(&0).unwrap().reference_price_ticks = 52;
	fresh.last_seq = h.matcher.last_seq;
	fresh.last_timestamp = h.matcher.last_timestamp;
	assert_eq!(h.matcher, fresh);
	assert_eq!(h.matcher.mode, EngineMode::Active);
	assert_eq!(h.matcher.applied(LEDGER), 0);
}

#[test]
fn trading_starts_again_with_the_new_epoch() {
	let mut h = full();
	// The chain reports `Active` just before the new epoch; it changes nothing.
	h.apply(MatcherInput::ModeChanged {
		mode: EngineMode::Active,
	});
	let refused = h.place(limit(acct(1), Side::Buy, 48, 1, 9));
	assert!(matches!(
		refused.as_slice(),
		[Output::OrderRejected {
			reason: RejectReason::NotActive,
			..
		}]
	));
	h.apply(MatcherInput::Unfrozen { epoch: 1 });
	// A stream starts again, so any message is the first one.
	let order = limit(acct(1), Side::Buy, 55, 1, 2);
	let funds = h.funds_of(&order);
	h.take(order.account, funds);
	h.legs.insert((order.account, 0), 1);
	let applied = h.apply(message(1, Message::Place { order, funds }));
	// Nothing of the old epoch is on the book to trade with.
	assert!(matches!(
		applied.outputs.as_slice(),
		[Output::OrderAccepted { .. }, Output::OrderRested { .. }]
	));
	assert_eq!(h.matcher.open_orders().count(), 1);
	assert_eq!(h.held(acct(1), QUOTE), 550);
}
