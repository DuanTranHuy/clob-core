use super::*;
use crate::{input::EngineMode, OrderKind, RejectReason, TimeInForce};

fn reason(outputs: &[Output]) -> RejectReason {
	match outputs {
		[Output::OrderRejected { reason, .. }] => *reason,
		other => panic!("expected one rejection, got {other:?}"),
	}
}

/// Listed market; account 1 holds 1_000 quote and 1_000 base, account 2 the same.
fn funded() -> Harness {
	let mut h = Harness::listed();
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 1_000);
		h.deposit(acct(n), BASE, 1_000);
	}
	h
}

#[test]
fn rejects_bad_orders_in_check_order() {
	let mut h = funded();
	let ok = limit(acct(1), Side::Buy, 50, 1, 1);
	let cases = [
		// The record's timestamp is `h.now`, which is not before the expiry.
		(
			PlaceOrder {
				expiry: h.now,
				..ok
			},
			RejectReason::Expired,
		),
		(PlaceOrder { market: 9, ..ok }, RejectReason::UnknownMarket),
		(PlaceOrder { qty_lots: 0, ..ok }, RejectReason::InvalidOrder),
		(
			PlaceOrder {
				price_ticks: 0,
				..ok
			},
			RejectReason::InvalidOrder,
		),
		// A market order has price 0; `ok` has 50.
		(
			PlaceOrder {
				kind: OrderKind::Market,
				..ok
			},
			RejectReason::InvalidOrder,
		),
		// A market order never rests, so it cannot be post-only.
		(
			PlaceOrder {
				tif: TimeInForce::PostOnly,
				..market(acct(1), Side::Buy, 1, 0)
			},
			RejectReason::InvalidOrder,
		),
		(
			PlaceOrder {
				price_ticks: u64::MAX,
				qty_lots: u64::MAX,
				..ok
			},
			RejectReason::Overflow,
		),
		// 3 lots at 50 ticks cost 1_500 quote; account 1 has 1_000.
		(
			PlaceOrder { qty_lots: 3, ..ok },
			RejectReason::InsufficientBalance,
		),
		(
			limit(acct(1), Side::Sell, 50, 11, 0),
			RejectReason::InsufficientBalance,
		),
	];
	for (nonce, (order, expected)) in (10u64..).zip(cases) {
		let order = PlaceOrder { nonce, ..order };
		assert_eq!(reason(&h.place(order)), expected, "{order:?}");
	}
	assert_eq!(h.engine.open_orders().count(), 0);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).locked, 0);
}

#[test]
fn rejects_reused_nonces_even_after_a_rejection() {
	let mut h = funded();
	let expired = PlaceOrder {
		expiry: 0,
		..limit(acct(1), Side::Buy, 50, 1, 5)
	};
	assert_eq!(reason(&h.place(expired)), RejectReason::Expired);
	let retry = limit(acct(1), Side::Buy, 50, 1, 5);
	assert_eq!(reason(&h.place(retry)), RejectReason::NonceReused);
	// Another account's nonce space is separate.
	assert!(matches!(
		h.place(limit(acct(2), Side::Buy, 50, 1, 5))[0],
		Output::OrderAccepted { .. }
	));
}

#[test]
fn expiry_is_in_milliseconds_and_exclusive() {
	let mut h = funded();
	h.now = 5_999;
	let order = |nonce| PlaceOrder {
		expiry: 6_000,
		..limit(acct(1), Side::Buy, 50, 1, nonce)
	};
	assert!(matches!(h.place(order(1))[0], Output::OrderAccepted { .. }));
	// The next record is at 6_000 ms, the order's expiry: too late.
	assert_eq!(reason(&h.place(order(2))), RejectReason::Expired);
}

#[test]
fn rejects_when_draining_disabled_or_without_fee_account() {
	let mut h = funded();
	let mut disabled = config();
	disabled.enabled = false;
	h.apply(Input::MarketUpdated {
		id: 0,
		config: disabled,
	});
	assert_eq!(
		reason(&h.place(limit(acct(1), Side::Buy, 50, 1, 1))),
		RejectReason::MarketDisabled
	);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	assert_eq!(
		reason(&h.place(limit(acct(1), Side::Buy, 50, 1, 2))),
		RejectReason::NotActive
	);

	let mut bare = Harness::new();
	bare.apply(Input::TreasurySet { account: TREASURY });
	bare.apply(market_created(0, 0));
	bare.deposit(acct(1), QUOTE, 1_000);
	assert_eq!(
		reason(&bare.place(limit(acct(1), Side::Buy, 50, 1, 1))),
		RejectReason::FeeAccountUnset
	);
}
