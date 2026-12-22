//! A `tick_size` so large that one lot at a high price costs more than `u128` can hold. A
//! seller locks only base, so such an ask can rest, and no order that meets it may stop the
//! engine.

use super::*;
use crate::{Amend, CancelAll, CancelOrder, CancelReason, CancelTarget, RejectReason, StopKind};
use proptest::prelude::*;

/// `u64::MAX` ticks of this size do not fit `u128`.
const HUGE_TICK: u128 = (1 << 64) + 2;

/// Market 0 with this tick size and price band, and three accounts that hold both assets.
fn listed(tick_size: u128, band_bps: u16) -> Harness {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
	h.apply(Input::FeeAccountSet { account: FEES });
	h.apply(Input::MarketCreated {
		id: 0,
		config: MarketConfig {
			tick_size,
			band_up_bps: band_bps,
			band_down_bps: band_bps,
			..config()
		},
		initial_price_ticks: 50,
		base_amount: 1,
		quote_amount: 1,
		base_credited: 0,
		quote_credited: 0,
	});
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
	assert_eq!(h.engine.balance(&acct(2), QUOTE).locked, 0);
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

/// Everything a user can sign to trade in market 0, and the turn that runs a triggered stop.
/// Few enough nonces that amends and cancels often name an open order.
fn any_input() -> impl Strategy<Value = Input> {
	let price = || prop::sample::select(vec![1, 2, 49, 51, u64::MAX / 2, u64::MAX - 1, u64::MAX]);
	let lots = prop::sample::select(vec![1, 3, 1_000, u64::MAX]);
	let tif = prop::sample::select(vec![
		TimeInForce::Gtc,
		TimeInForce::Ioc,
		TimeInForce::Fok,
		TimeInForce::PostOnly,
	]);
	let order = (
		1u8..=3,
		any::<bool>(),
		any::<bool>(),
		tif,
		price(),
		lots,
		1u64..=60,
	)
		.prop_map(
			|(account, buy, is_market, tif, price_ticks, qty_lots, nonce)| {
				let side = if buy { Side::Buy } else { Side::Sell };
				let order = if is_market {
					market(acct(account), side, qty_lots, nonce)
				} else {
					limit(acct(account), side, price_ticks, qty_lots, nonce)
				};
				PlaceOrder { tif, ..order }
			},
		);
	(order, 0..12, 1u64..=60, price()).prop_map(|(order, choice, order_nonce, trigger_ticks)| {
		let PlaceOrder {
			account,
			market,
			side,
			price_ticks,
			qty_lots,
			nonce,
			expiry,
			signer,
			..
		} = order;
		match choice {
			0 => Input::CancelOrder(CancelOrder {
				account,
				market,
				target: CancelTarget::Nonce(order_nonce),
				signer,
			}),
			1 => Input::CancelAll(CancelAll {
				account,
				market: None,
				nonce,
				signer,
			}),
			2 | 3 => Input::Amend(Amend {
				account,
				market,
				order_nonce,
				price_ticks,
				qty_lots,
				nonce,
				expiry,
				signer,
			}),
			4 | 5 => Input::PlaceStop(PlaceStop {
				account,
				market,
				side,
				kind: match order.kind {
					OrderKind::Limit => StopKind::Limit,
					OrderKind::Market => StopKind::Market,
				},
				trigger_ticks,
				price_ticks,
				qty_lots,
				nonce,
				expiry,
				signer,
			}),
			6 | 7 => Input::RunTriggeredStop,
			_ => Input::PlaceOrder(order),
		}
	})
}

proptest! {
	/// Whatever users send, `apply` never returns an `Err`, and no money appears or is lost.
	#[test]
	fn no_user_input_stops_the_engine(
		tick_size in prop::sample::select(vec![1, 1 << 40, HUGE_TICK, 1 << 100, u128::MAX]),
		band_bps in prop::sample::select(vec![0, 9_999]),
		inputs in prop::collection::vec(any_input(), 1..60),
	) {
		let mut h = listed(tick_size, band_bps);
		for input in inputs {
			let applied = h.try_apply(input.clone());
			prop_assert!(applied.is_ok(), "{input:?}: {applied:?}");
		}
		for asset in [BASE, QUOTE] {
			prop_assert_eq!(h.engine.balances().total_of(asset), Some(3 << 120));
		}
	}
}
