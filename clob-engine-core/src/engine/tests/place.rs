use super::*;
use crate::{
	input::EngineMode, Balance, CancelReason, Fill, OrderKind, RejectReason, TimeInForce,
	MAX_FILLS_PER_ORDER,
};

fn reason(outputs: &[Output]) -> RejectReason {
	match outputs {
		[Output::OrderRejected { reason, .. }] => *reason,
		other => panic!("expected one rejection, got {other:?}"),
	}
}

fn fills(outputs: &[Output]) -> Vec<Fill> {
	outputs
		.iter()
		.filter_map(|o| match o {
			Output::Fill(fill) => Some(fill.clone()),
			_ => None,
		})
		.collect()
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

#[test]
fn post_only_rejects_a_crossing_order() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 50, 1, 1));
	let post = PlaceOrder {
		tif: TimeInForce::PostOnly,
		..limit(acct(2), Side::Buy, 50, 1, 1)
	};
	assert_eq!(reason(&h.place(post)), RejectReason::WouldCross);
	let below = PlaceOrder {
		price_ticks: 49,
		nonce: 2,
		..post
	};
	let id = h.next_seq();
	assert_eq!(
		h.place(below)[1],
		Output::OrderRested {
			order_id: id,
			remaining_lots: 1
		}
	);
}

#[test]
fn resting_orders_lock_their_funds() {
	let mut h = funded();
	let id = h.next_seq();
	let outputs = h.place(limit(acct(1), Side::Buy, 50, 2, 1));
	assert_eq!(
		outputs,
		vec![
			Output::OrderAccepted {
				order_id: id,
				account: acct(1),
				market: 0,
				side: Side::Buy,
				price_ticks: 50,
				qty_lots: 2,
				nonce: 1
			},
			Output::OrderRested {
				order_id: id,
				remaining_lots: 2
			},
		]
	);
	// 2 lots at 50 ticks of 10 quote units.
	assert_eq!(
		h.engine.balance(&acct(1), QUOTE),
		Balance {
			available: 0,
			locked: 1_000
		}
	);
	h.place(limit(acct(1), Side::Sell, 60, 3, 2));
	assert_eq!(h.engine.balance(&acct(1), BASE).locked, 300);
	assert_eq!(h.engine.order(id).unwrap().remaining_lots, 2);
	assert_eq!(h.engine.open_orders().count(), 2);
}

#[test]
fn full_match_settles_both_sides_with_fees_rounded_up() {
	let mut h = funded();
	let maker_id = h.next_seq();
	h.place(limit(acct(1), Side::Sell, 50, 2, 1));
	let taker_id = h.next_seq();
	let outputs = h.place(limit(acct(2), Side::Buy, 50, 2, 1));
	assert_eq!(outputs.len(), 2);
	let fill = &fills(&outputs)[0];
	assert_eq!(
		*fill,
		Fill {
			market: 0,
			base: BASE,
			quote: QUOTE,
			maker_order: maker_id,
			taker_order: taker_id,
			maker: acct(1),
			taker: acct(2),
			taker_side: Side::Buy,
			price_ticks: 50,
			qty_lots: 2,
			base_amount: 200,
			quote_amount: 1_000,
			// Maker sells: 10 bps of 1_000 quote = 1.
			maker_fee: 1,
			// Taker buys: 20 bps of 200 base = 0.4, rounded up to 1.
			taker_fee: 1,
			fee_account: FEES,
		}
	);
	assert_eq!(
		h.engine.balance(&acct(1), BASE),
		Balance {
			available: 800,
			locked: 0
		}
	);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).available, 1_999);
	assert_eq!(h.engine.balance(&acct(2), BASE).available, 1_199);
	assert_eq!(
		h.engine.balance(&acct(2), QUOTE),
		Balance {
			available: 0,
			locked: 0
		}
	);
	assert_eq!(h.engine.balance(&FEES, BASE).available, 1);
	assert_eq!(h.engine.balance(&FEES, QUOTE).available, 1);
	assert_eq!(h.engine.balances().total_of(BASE), Some(2_000));
	assert_eq!(h.engine.balances().total_of(QUOTE), Some(2_000));
	assert!(h.engine.market(0).unwrap().book.is_empty());
}

#[test]
fn taker_pays_the_maker_price_and_unlocks_the_difference() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 45, 2, 1));
	h.place(limit(acct(2), Side::Buy, 50, 2, 1));
	// Locked 1_000 at 50 ticks, paid 900 at 45 ticks, got 100 back.
	assert_eq!(
		h.engine.balance(&acct(2), QUOTE),
		Balance {
			available: 100,
			locked: 0
		}
	);
	assert_eq!(h.engine.market(0).unwrap().reference_price_ticks, 45);
}

#[test]
fn matches_in_price_time_priority() {
	let mut h = funded();
	h.deposit(acct(3), BASE, 1_000);
	let late_high = h.next_seq();
	h.place(limit(acct(1), Side::Sell, 51, 1, 1));
	let early_low = h.next_seq();
	h.place(limit(acct(1), Side::Sell, 50, 1, 2));
	let late_low = h.next_seq();
	h.place(limit(acct(3), Side::Sell, 50, 1, 1));
	h.deposit(acct(2), QUOTE, 1_000);
	let outputs = h.place(limit(acct(2), Side::Buy, 51, 3, 1));
	let order: Vec<_> = fills(&outputs)
		.iter()
		.map(|f| (f.maker_order, f.price_ticks))
		.collect();
	assert_eq!(
		order,
		vec![(early_low, 50), (late_low, 50), (late_high, 51)]
	);
}

#[test]
fn gtc_rests_the_unfilled_rest() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 50, 1, 1));
	let id = h.next_seq();
	let outputs = h.place(limit(acct(2), Side::Buy, 50, 2, 1));
	assert_eq!(
		outputs.last(),
		Some(&Output::OrderRested {
			order_id: id,
			remaining_lots: 1
		})
	);
	assert_eq!(h.engine.balance(&acct(2), QUOTE).locked, 500);
}

#[test]
fn ioc_cancels_the_unfilled_rest_and_unlocks_it() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 50, 1, 1));
	let id = h.next_seq();
	let ioc = PlaceOrder {
		tif: TimeInForce::Ioc,
		..limit(acct(2), Side::Buy, 50, 2, 1)
	};
	let outputs = h.place(ioc);
	assert_eq!(
		outputs.last(),
		Some(&Output::OrderCancelled {
			order_id: id,
			account: acct(2),
			market: 0,
			remaining_lots: 1,
			reason: CancelReason::Unfilled
		})
	);
	assert_eq!(
		h.engine.balance(&acct(2), QUOTE),
		Balance {
			available: 500,
			locked: 0
		}
	);
	assert_eq!(h.engine.open_orders().count(), 0);
}

#[test]
fn fills_use_the_fees_in_force_after_market_updated() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 50, 2, 1));
	let mut update = config();
	update.maker_fee_bps = 100;
	update.taker_fee_bps = 500;
	h.apply(Input::MarketUpdated {
		id: 0,
		config: update,
	});
	let outputs = h.place(limit(acct(2), Side::Buy, 50, 2, 1));
	let fill = &fills(&outputs)[0];
	// The maker sells 1_000 quote at 100 bps and the taker buys 200 base at 500 bps. At
	// market 0's old fees (10 and 20 bps) both fees would be 1.
	assert_eq!((fill.maker_fee, fill.taker_fee), (10, 10));
	assert_eq!(h.engine.balance(&FEES, QUOTE).available, 10);
	assert_eq!(h.engine.balance(&FEES, BASE).available, 10);
}

#[test]
fn market_sell_sweeps_levels_and_never_rests() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	h.place(limit(acct(1), Side::Buy, 49, 1, 2));
	let outputs = h.place(market(acct(2), Side::Sell, 3, 1));
	let prices: Vec<_> = fills(&outputs).iter().map(|f| f.price_ticks).collect();
	assert_eq!(prices, vec![50, 49]);
	assert!(matches!(
		outputs.last(),
		Some(Output::OrderCancelled {
			remaining_lots: 1,
			reason: CancelReason::Unfilled,
			..
		})
	));
	assert_eq!(
		h.engine.balance(&acct(2), BASE),
		Balance {
			available: 800,
			locked: 0
		}
	);
	assert_eq!(h.engine.open_orders().count(), 0);
}

#[test]
fn market_buy_spends_at_most_the_available_quote() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 50, 5, 1));
	// Account 2 has 1_000 quote: two lots at 500 each.
	let outputs = h.place(market(acct(2), Side::Buy, 5, 1));
	assert_eq!(fills(&outputs)[0].qty_lots, 2);
	assert!(matches!(
		outputs.last(),
		Some(Output::OrderCancelled {
			remaining_lots: 3,
			reason: CancelReason::Unfilled,
			..
		})
	));
	assert_eq!(h.engine.balance(&acct(2), QUOTE), Balance::default());
	// It locked nothing and got 200 base less the taker fee (20 bps of 200, rounded up to 1).
	assert_eq!(h.engine.balance(&acct(2), BASE).available, 1_199);
	let empty = h.place(market(acct(2), Side::Buy, 1, 2));
	assert_eq!(reason(&empty), RejectReason::InsufficientBalance);
}

#[test]
fn market_orders_never_rest_whatever_their_tif() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 46, 1, 1));
	// A GTC market sell fills the one bid and cancels the other two lots instead of resting
	// them.
	let gtc_sell = PlaceOrder {
		tif: TimeInForce::Gtc,
		..market(acct(2), Side::Sell, 3, 1)
	};
	let outputs = h.place(gtc_sell);
	assert_eq!(fills(&outputs).len(), 1);
	assert!(matches!(
		outputs.last(),
		Some(Output::OrderCancelled {
			remaining_lots: 2,
			reason: CancelReason::Unfilled,
			..
		})
	));
	// Against an empty book a GTC market buy fills nothing and still does not rest.
	let gtc_buy = PlaceOrder {
		tif: TimeInForce::Gtc,
		..market(acct(2), Side::Buy, 2, 2)
	};
	assert!(matches!(
		h.place(gtc_buy).as_slice(),
		[
			Output::OrderAccepted { .. },
			Output::OrderCancelled {
				remaining_lots: 2,
				reason: CancelReason::Unfilled,
				..
			}
		]
	));
	assert_eq!(h.engine.open_orders().count(), 0);
	for asset in [BASE, QUOTE] {
		assert_eq!(h.engine.balance(&acct(2), asset).locked, 0);
	}
}

#[test]
fn fill_limit_cancels_the_rest_instead_of_resting_it() {
	let mut h = Harness::listed();
	let makers = MAX_FILLS_PER_ORDER as u64 + 1;
	// Account 1 rests more orders than the default cap allows.
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			max_open_orders: 2_000,
			..config()
		},
	});
	h.deposit(acct(1), BASE, 100 * u128::from(makers));
	h.deposit(acct(2), QUOTE, 500 * u128::from(makers));
	for nonce in 1..=makers {
		h.place(limit(acct(1), Side::Sell, 50, 1, nonce));
	}
	let outputs = h.place(limit(acct(2), Side::Buy, 50, makers, 1));
	assert_eq!(fills(&outputs).len(), MAX_FILLS_PER_ORDER);
	assert!(matches!(
		outputs.last(),
		Some(Output::OrderCancelled {
			remaining_lots: 1,
			reason: CancelReason::FillLimit,
			..
		})
	));
	assert_eq!(h.engine.balance(&acct(2), QUOTE).locked, 0);
	assert_eq!(h.engine.open_orders().count(), 1);
}
