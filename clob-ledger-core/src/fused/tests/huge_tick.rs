//! A `tick_size` so large that one lot at a high price costs more than `u128` can hold. A
//! seller locks only base, so such an ask can rest, and no order that meets it may stop the
//! exchange.

use super::*;
use clob_engine_core::{Amend, CancelOrder, CancelTarget};
use proptest::prelude::*;

/// `u64::MAX` ticks of this size do not fit `u128`.
pub(super) const HUGE_TICK: u128 = (1 << 64) + 2;

fn rules(tick_size: u128, band_bps: u16, enabled: bool) -> MarketConfig {
	MarketConfig {
		tick_size,
		band_up_bps: band_bps,
		band_down_bps: band_bps,
		enabled,
		..config()
	}
}

/// Market 0 with this tick size and price band, and three accounts that hold both assets.
pub(super) fn huge(tick_size: u128, band_bps: u16) -> Harness {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
	h.apply(Input::FeeAccountSet { account: FEES });
	h.apply(market_created(0, rules(tick_size, band_bps, true)));
	for n in 1..=3 {
		h.deposit(acct(n), QUOTE, 1 << 120);
		h.deposit(acct(n), BASE, 1 << 120);
	}
	h
}

/// Orders, stops, amends, and cancels in market 0, and the turn that runs a triggered stop.
/// Cancels and amends name one of the last few nonces, so they often find something open.
fn any_input(nonce: u64) -> impl Strategy<Value = Input> {
	let ticks =
		|| prop::sample::select(vec![0, 1, 2, 49, 51, u64::MAX / 2, u64::MAX - 1, u64::MAX]);
	let lots = prop::sample::select(vec![1, 1, 3, 3, 1_000, u64::MAX]);
	let tif = prop::sample::select(vec![
		TimeInForce::Gtc,
		TimeInForce::Ioc,
		TimeInForce::Fok,
		TimeInForce::PostOnly,
	]);
	let side = prop::sample::select(vec![Side::Buy, Side::Sell]);
	let names = (1u8..=3, 1u64..12);
	let prices = (any::<bool>(), ticks(), ticks());
	(names, side, prices, tif, lots, 0..14).prop_map(
		move |((account, back), side, (at_market, price, trigger_ticks), tif, qty, choice)| {
			let account = acct(account);
			let other = nonce.saturating_sub(back);
			match choice {
				0 => Input::CancelOrder(CancelOrder {
					account,
					market: 0,
					target: CancelTarget::Nonce(other),
					signer: Signer::Account,
				}),
				1 => Input::CancelAll(CancelAll {
					account,
					market: None,
					nonce,
					signer: Signer::Account,
				}),
				2 | 3 => Input::Amend(Amend {
					account,
					market: 0,
					order_nonce: other,
					price_ticks: price,
					qty_lots: qty,
					nonce,
					expiry: u64::MAX,
					signer: Signer::Account,
				}),
				4..=6 => Input::PlaceStop(PlaceStop {
					account,
					market: 0,
					side,
					kind: if at_market {
						StopKind::Market
					} else {
						StopKind::Limit
					},
					trigger_ticks,
					price_ticks: if at_market { 0 } else { price },
					qty_lots: qty,
					nonce,
					expiry: u64::MAX,
					signer: Signer::Account,
				}),
				7 | 8 => Input::RunTriggeredStop,
				_ if at_market => Input::PlaceOrder(PlaceOrder {
					tif,
					..market(account, side, qty, nonce)
				}),
				_ => Input::PlaceOrder(PlaceOrder {
					tif,
					..limit(account, side, price, qty, nonce)
				}),
			}
		},
	)
}

proptest! {
	/// Whatever users send, `apply` never returns an `Err`, and no money appears or is lost.
	#[test]
	fn no_user_input_stops_the_exchange(
		tick_size in prop::sample::select(vec![1, 1 << 40, HUGE_TICK, 1 << 100, u128::MAX]),
		band_bps in prop::sample::select(vec![0, 9_999]),
		(inputs, off) in (1u64..200)
			.prop_flat_map(|len| (1..=len).map(any_input).collect::<Vec<_>>())
			.prop_flat_map(|inputs| { let len = inputs.len(); (Just(inputs), 0..len) }),
	) {
		let mut h = huge(tick_size, band_bps);
		for (at, input) in inputs.into_iter().enumerate() {
			let applied = h.try_apply(input.clone());
			prop_assert!(applied.is_ok(), "{input:?}: {applied:?}");
			if at == off {
				for enabled in [false, true] {
					let config = rules(tick_size, band_bps, enabled);
					h.apply(Input::MarketUpdated { id: 0, config });
				}
				prop_assert_eq!(h.fused.open_stops().count(), 0);
				prop_assert!(!h.fused.has_triggered());
			}
		}
		for asset in [BASE, QUOTE] {
			let of_asset = h.fused.balances().filter(|(_, held, _, _)| *held == asset);
			let total: u128 = of_asset.map(|(_, _, available, held)| available + held).sum();
			prop_assert_eq!(total, 3 << 120);
		}
	}
}
