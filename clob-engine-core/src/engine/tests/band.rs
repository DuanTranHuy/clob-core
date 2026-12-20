use super::*;
use crate::{CancelReason, RejectReason};

/// Market 0 (reference 50, band 10% both ways: buys up to 55, sells down to 45); accounts 1
/// and 2 are funded.
fn banded() -> Harness {
	let mut h = Harness::listed();
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 1_000_000);
		h.deposit(acct(n), BASE, 100_000);
	}
	h
}

fn rejected_with(outputs: &[Output], expected: RejectReason) -> bool {
	matches!(outputs, [Output::OrderRejected { reason, .. }] if *reason == expected)
}

fn fills(outputs: &[Output]) -> usize {
	outputs
		.iter()
		.filter(|o| matches!(o, Output::Fill(_)))
		.count()
}

#[test]
fn limit_buy_at_bound_accepted() {
	let mut h = banded();
	let outputs = h.place(limit(acct(1), Side::Buy, 55, 1, 1));
	assert!(matches!(outputs.last(), Some(Output::OrderRested { .. })));
}

#[test]
fn limit_buy_above_bound_rejected() {
	let mut h = banded();
	let before = h.engine.clone();
	let outputs = h.place(limit(acct(1), Side::Buy, 56, 1, 1));
	assert!(rejected_with(&outputs, RejectReason::PriceOutOfBand));
	assert_eq!(h.engine.balances(), before.balances());
	assert_eq!(h.engine.open_orders().count(), 0);
}

#[test]
fn limit_sell_below_bound_rejected() {
	let mut h = banded();
	let outputs = h.place(limit(acct(1), Side::Sell, 44, 1, 1));
	assert!(rejected_with(&outputs, RejectReason::PriceOutOfBand));
	let outputs = h.place(limit(acct(1), Side::Sell, 45, 1, 2));
	assert!(matches!(outputs.last(), Some(Output::OrderRested { .. })));
}

#[test]
fn market_buy_stops_at_band_rest_unfilled() {
	let mut h = banded();
	h.place(limit(acct(2), Side::Sell, 52, 1, 1));
	h.place(limit(acct(2), Side::Sell, 58, 1, 2));
	let outputs = h.place(market(acct(1), Side::Buy, 2, 1));
	assert_eq!(fills(&outputs), 1);
	assert!(matches!(
		outputs.last(),
		Some(Output::OrderCancelled {
			remaining_lots: 1,
			reason: CancelReason::Unfilled,
			..
		})
	));
	// The 58 ask is untouched.
	assert_eq!(h.engine.open_order_count(&acct(2), 0), 1);
}

#[test]
fn market_sell_stops_at_band() {
	let mut h = banded();
	h.place(limit(acct(2), Side::Buy, 48, 1, 1));
	h.place(limit(acct(2), Side::Buy, 55, 1, 2));
	let outputs = h.place(market(acct(1), Side::Sell, 2, 1));
	assert_eq!(fills(&outputs), 2);
	// Reference is now 48, so sells may go down to ceil(48 * 0.9) = 44; a bid at 43 is out.
	h.place(limit(acct(2), Side::Buy, 43, 1, 3));
	let outputs = h.place(market(acct(1), Side::Sell, 1, 2));
	assert_eq!(fills(&outputs), 0);
}

#[test]
fn band_follows_last_fill_price() {
	let mut h = banded();
	h.place(limit(acct(2), Side::Sell, 52, 1, 1));
	h.place(limit(acct(1), Side::Buy, 52, 1, 1));
	// Reference 52: max buy 52 * 1.1 = 57.2 floors to 57.
	let outputs = h.place(limit(acct(1), Side::Buy, 58, 1, 2));
	assert!(rejected_with(&outputs, RejectReason::PriceOutOfBand));
	let outputs = h.place(limit(acct(1), Side::Buy, 57, 1, 3));
	assert!(matches!(outputs.last(), Some(Output::OrderRested { .. })));
}

#[test]
fn band_zero_disabled() {
	let mut h = banded();
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			band_up_bps: 0,
			band_down_bps: 0,
			..config()
		},
	});
	let outputs = h.place(limit(acct(1), Side::Buy, 500, 1, 1));
	assert!(matches!(outputs.last(), Some(Output::OrderRested { .. })));
	let outputs = h.place(limit(acct(1), Side::Sell, 1, 1, 2));
	assert!(!outputs
		.iter()
		.any(|o| matches!(o, Output::OrderRejected { .. })));
}

#[test]
fn band_check_after_cap() {
	let mut h = banded();
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			max_open_orders: 1,
			..config()
		},
	});
	h.place(limit(acct(1), Side::Buy, 40, 1, 1));
	// Out of band and over the cap: the cap failure wins.
	let outputs = h.place(limit(acct(1), Side::Buy, 100, 1, 2));
	assert!(rejected_with(&outputs, RejectReason::TooManyOpenOrders));
}
