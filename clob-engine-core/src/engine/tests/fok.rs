use super::*;
use crate::{CancelReason, RejectReason, MAX_FILLS_PER_ORDER};

/// Market 0 (reference 50, band 10%: buys up to 55, sells down to 45, cap 2_000); accounts 1
/// and 2 hold plenty of both assets.
fn funded() -> Harness {
	let mut h = Harness::listed();
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			max_open_orders: 2_000,
			..config()
		},
	});
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 100_000_000);
		h.deposit(acct(n), BASE, 100_000_000);
	}
	h
}

fn fok(account: AccountId, side: Side, price_ticks: u64, qty_lots: u64, nonce: u64) -> PlaceOrder {
	PlaceOrder {
		tif: TimeInForce::Fok,
		..limit(account, side, price_ticks, qty_lots, nonce)
	}
}

fn fok_market(account: AccountId, side: Side, qty_lots: u64, nonce: u64) -> PlaceOrder {
	PlaceOrder {
		tif: TimeInForce::Fok,
		..market(account, side, qty_lots, nonce)
	}
}

fn fills(outputs: &[Output]) -> usize {
	outputs
		.iter()
		.filter(|o| matches!(o, Output::Fill(_)))
		.count()
}

fn is_fok_reject(outputs: &[Output]) -> bool {
	matches!(
		outputs,
		[Output::OrderRejected {
			reason: RejectReason::FokNotFilled,
			..
		}]
	)
}

#[test]
fn fok_fills_in_full() {
	let mut h = funded();
	h.place(limit(acct(2), Side::Sell, 50, 2, 1));
	h.place(limit(acct(2), Side::Sell, 51, 2, 2));
	let outputs = h.place(fok(acct(1), Side::Buy, 51, 3, 1));
	assert_eq!(fills(&outputs), 2);
	assert!(!outputs.iter().any(|o| matches!(
		o,
		Output::OrderCancelled { .. } | Output::OrderRested { .. }
	)));
	assert_eq!(h.engine.open_orders().count(), 1);
}

#[test]
fn fok_short_rejected_book_untouched() {
	let mut h = funded();
	h.place(limit(acct(2), Side::Sell, 50, 2, 1));
	let balances = h.engine.balances().clone();
	let orders: Vec<_> = h.engine.open_orders().cloned().collect();
	let outputs = h.place(fok(acct(1), Side::Buy, 51, 3, 1));
	assert!(is_fok_reject(&outputs));
	assert_eq!(h.engine.balances(), &balances);
	assert_eq!(h.engine.open_orders().cloned().collect::<Vec<_>>(), orders);
}

#[test]
fn fok_skips_own_orders_when_counting() {
	let mut h = funded();
	let own = h.place(limit(acct(1), Side::Sell, 50, 2, 1));
	h.place(limit(acct(2), Side::Sell, 51, 1, 1));
	let balances = h.engine.balances().clone();
	// Own lots do not count: only 1 foreign lot is available. No self-cancel either.
	let outputs = h.place(fok(acct(1), Side::Buy, 51, 2, 2));
	assert!(is_fok_reject(&outputs));
	assert_eq!(h.engine.balances(), &balances);
	assert_eq!(h.engine.open_orders().count(), 2);
	assert!(matches!(own.last(), Some(Output::OrderRested { .. })));
	// With enough foreign depth it fills, and the own order is self-cancelled on the way.
	let outputs = h.place(fok(acct(1), Side::Buy, 51, 1, 3));
	assert_eq!(fills(&outputs), 1);
	assert!(outputs.iter().any(|o| matches!(
		o,
		Output::OrderCancelled {
			reason: CancelReason::SelfTrade,
			..
		}
	)));
}

#[test]
fn fok_market_counts_within_band_only() {
	let mut h = funded();
	h.place(limit(acct(2), Side::Sell, 52, 1, 1));
	h.place(limit(acct(2), Side::Sell, 58, 1, 2));
	let outputs = h.place(fok_market(acct(1), Side::Buy, 2, 1));
	assert!(is_fok_reject(&outputs));
	assert_eq!(h.engine.open_orders().count(), 2);
	let outputs = h.place(fok_market(acct(1), Side::Buy, 1, 2));
	assert_eq!(fills(&outputs), 1);
}

#[test]
fn fok_market_buy_stops_where_quote_runs_out() {
	let mut h = Harness::listed();
	h.deposit(acct(2), BASE, 100_000);
	// 1 lot at 50 costs 500 quote; 3 lots cost 1_500 but the buyer has 1_200.
	h.deposit(acct(1), QUOTE, 1_200);
	h.place(limit(acct(2), Side::Sell, 50, 3, 1));
	let outputs = h.place(fok_market(acct(1), Side::Buy, 3, 1));
	assert!(is_fok_reject(&outputs));
	assert_eq!(h.engine.balance(&acct(1), QUOTE).available, 1_200);
	let outputs = h.place(fok_market(acct(1), Side::Buy, 2, 2));
	assert_eq!(fills(&outputs), 1);
}

#[test]
fn fok_never_rests() {
	let mut h = funded();
	let outputs = h.place(fok(acct(1), Side::Buy, 51, 1, 1));
	assert!(is_fok_reject(&outputs));
	assert_eq!(h.engine.open_orders().count(), 0);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).locked, 0);
}

#[test]
fn fok_depth_walk_bounded_by_fill_limit() {
	let mut h = funded();
	let makers = MAX_FILLS_PER_ORDER as u64 + 1;
	for nonce in 1..=makers {
		h.place(limit(acct(2), Side::Sell, 51, 1, nonce));
	}
	let outputs = h.place(fok(acct(1), Side::Buy, 51, makers, 1));
	assert!(is_fok_reject(&outputs));
	assert_eq!(h.engine.open_orders().count(), makers as usize);
	let outputs = h.place(fok(acct(1), Side::Buy, 51, MAX_FILLS_PER_ORDER as u64, 2));
	assert_eq!(fills(&outputs), MAX_FILLS_PER_ORDER);
}

/// `TimeInForce` is one enum, so "post-only FOK" cannot be built. The nearest malformed
/// combinations stay `InvalidOrder`: a post-only market order, and a FOK with no quantity.
#[test]
fn post_only_fok_invalid() {
	let mut h = funded();
	let post_only_market = PlaceOrder {
		tif: TimeInForce::PostOnly,
		..market(acct(1), Side::Buy, 1, 1)
	};
	let outputs = h.place(post_only_market);
	assert!(matches!(
		outputs.as_slice(),
		[Output::OrderRejected {
			reason: RejectReason::InvalidOrder,
			..
		}]
	));
	let outputs = h.place(fok(acct(1), Side::Buy, 51, 0, 2));
	assert!(matches!(
		outputs.as_slice(),
		[Output::OrderRejected {
			reason: RejectReason::InvalidOrder,
			..
		}]
	));
}
