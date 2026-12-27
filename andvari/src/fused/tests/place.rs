//! Orders: the order of the checks, the nonce, the expiry, and the mode.

use super::*;

/// Listed market; account 1 holds 1_000 quote and 1_000 base, account 2 the same.
fn funded() -> Harness {
	let mut h = Harness::listed();
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 1_000);
		h.deposit(acct(n), BASE, 1_000);
	}
	h
}

fn buy(nonce: u64) -> PlaceOrder {
	limit(acct(1), Side::Buy, 50, 1, nonce)
}

#[test]
fn rejects_bad_orders_in_check_order() {
	let mut h = funded();
	let ok = buy(1);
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
	let before: Vec<_> = h.fused.balances().collect();
	for (nonce, (order, expected)) in (10u64..).zip(cases) {
		let order = PlaceOrder { nonce, ..order };
		assert_eq!(reject_reason(&h.place(order)), Some(expected), "{order:?}");
	}
	assert!(h.open_ids().is_empty());
	assert_eq!(h.fused.balances().collect::<Vec<_>>(), before);
}

#[test]
fn rejects_reused_nonces_even_after_a_rejection() {
	let mut h = funded();
	let expired = PlaceOrder {
		expiry: 0,
		..buy(5)
	};
	assert_eq!(
		reject_reason(&h.place(expired)),
		Some(RejectReason::Expired)
	);
	assert_eq!(
		reject_reason(&h.place(buy(5))),
		Some(RejectReason::NonceReused)
	);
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
		..buy(nonce)
	};
	assert!(matches!(h.place(order(1))[0], Output::OrderAccepted { .. }));
	// The next record is at 6_000 ms, the order's expiry: too late.
	assert_eq!(
		reject_reason(&h.place(order(2))),
		Some(RejectReason::Expired)
	);
}

#[test]
fn rejects_when_draining_disabled_or_without_fee_account() {
	let mut h = funded();
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			enabled: false,
			..config()
		},
	});
	assert_eq!(
		reject_reason(&h.place(buy(1))),
		Some(RejectReason::MarketDisabled)
	);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	assert_eq!(
		reject_reason(&h.place(buy(2))),
		Some(RejectReason::NotActive)
	);

	let mut bare = Harness::new();
	bare.apply(Input::TreasurySet { account: TREASURY });
	bare.apply(market_created(0, config()));
	bare.deposit(acct(1), QUOTE, 1_000);
	assert_eq!(
		reject_reason(&bare.place(buy(1))),
		Some(RejectReason::FeeAccountUnset)
	);
}

#[test]
fn an_unknown_account_cannot_place_an_order() {
	let mut h = Harness::listed();
	assert!(!h.fused.ledger().has_account(&acct(1)));
	for (nonce, order) in (0u64..).zip([
		limit(acct(1), Side::Buy, 50, 1, 0),
		limit(acct(1), Side::Sell, 50, 1, 0),
		market(acct(1), Side::Buy, 1, 0),
		market(acct(1), Side::Sell, 1, 0),
	]) {
		assert_eq!(
			h.place(PlaceOrder { nonce, ..order }),
			[Output::OrderRejected {
				account: acct(1),
				nonce,
				reason: RejectReason::InsufficientBalance,
			}]
		);
	}
	// Which is what a caller avoids by asking first: the nonces are now kept.
	assert!(h.fused.ledger().has_account(&acct(1)));
}

#[test]
fn a_refused_nonce_does_not_make_an_account_known() {
	let mut h = Harness::listed();
	let outputs = h.place(limit(acct(9), Side::Buy, 50, 1, u64::MAX));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::NonceTooFar));
	assert!(!h.fused.ledger().has_account(&acct(9)));
}
