//! A `tick_size` so large that one lot at a high price costs more than `u128` can hold. A
//! seller locks only base, so such an ask can rest, and no order that meets it may stop the
//! engine.

use super::*;
use crate::{CancelReason, RejectReason};

/// `u64::MAX` ticks of this size do not fit `u128`.
const HUGE_TICK: u128 = (1 << 64) + 2;

/// Market 0 with this tick size and price band, and three accounts that hold both assets.
fn listed(tick_size: u128, band_bps: u16) -> Harness {
	let mut h = Harness::new();
	h.apply(MatcherInput::FeeAccountSet { account: FEES });
	let config = MarketConfig {
		tick_size,
		band_up_bps: band_bps,
		band_down_bps: band_bps,
		..config()
	};
	h.apply(market_created(0, config));
	for n in 1..=3 {
		h.deposit(acct(n), QUOTE, 1 << 120);
		h.deposit(acct(n), BASE, 1 << 120);
	}
	h
}

#[test]
fn market_buy_stops_at_an_ask_whose_price_overflows() {
	let mut h = listed(HUGE_TICK, 0);
	h.place(limit(acct(1), Side::Sell, 50, 1, 1));
	h.place(limit(acct(1), Side::Sell, u64::MAX, 1, 2));
	let outputs = h.place(market(acct(2), Side::Buy, 5, 1));
	assert!(matches!(
		outputs.as_slice(),
		[
			Output::OrderAccepted { .. },
			Output::Fill(_),
			Output::OrderCancelled {
				remaining_lots: 4,
				reason: CancelReason::Unfilled,
				..
			},
		]
	));
	assert_eq!(h.held(acct(2), QUOTE), 0);
}

#[test]
fn fok_market_buy_is_refused_at_an_ask_whose_price_overflows() {
	let mut h = listed(HUGE_TICK, 0);
	h.place(limit(acct(1), Side::Sell, u64::MAX, 1, 1));
	let outputs = h.place(PlaceOrder {
		tif: TimeInForce::Fok,
		..market(acct(2), Side::Buy, 1, 1)
	});
	assert!(matches!(
		outputs.as_slice(),
		[Output::OrderRejected {
			reason: RejectReason::FokNotFilled,
			..
		}]
	));
}
