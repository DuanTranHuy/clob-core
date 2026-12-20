use super::*;
use crate::{CancelOrder, CancelTarget, RejectReason};
use scale_codec::{Decode, Encode};

const CAP: u32 = 2;

/// Market 0 capped at `CAP` resting orders per account; accounts 1 and 2 are funded.
fn capped() -> Harness {
	let mut h = Harness::listed();
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			max_open_orders: CAP,
			// These tests are about the cap; sells at 41 would be outside the band.
			band_up_bps: 0,
			band_down_bps: 0,
			..config()
		},
	});
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 100_000);
		h.deposit(acct(n), BASE, 100_000);
	}
	h
}

fn rejected_with(outputs: &[Output], expected: RejectReason) -> bool {
	matches!(outputs, [Output::OrderRejected { reason, .. }] if *reason == expected)
}

fn any_rejection(outputs: &[Output]) -> bool {
	outputs
		.iter()
		.any(|o| matches!(o, Output::OrderRejected { .. }))
}

/// Fills the cap with two resting buys by account 1 at prices 40 and 41.
fn full(h: &mut Harness) {
	h.place(limit(acct(1), Side::Buy, 40, 1, 1));
	h.place(limit(acct(1), Side::Buy, 41, 1, 2));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), CAP);
}

#[test]
fn cap_rejects_order_that_would_rest_beyond_n() {
	let mut h = capped();
	full(&mut h);
	let outputs = h.place(limit(acct(1), Side::Buy, 42, 1, 3));
	assert!(rejected_with(&outputs, RejectReason::TooManyOpenOrders));
	let post_only = PlaceOrder {
		tif: TimeInForce::PostOnly,
		..limit(acct(1), Side::Sell, 90, 1, 4)
	};
	assert!(rejected_with(
		&h.place(post_only),
		RejectReason::TooManyOpenOrders
	));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), CAP);
	// Another account is unaffected.
	h.place(limit(acct(2), Side::Buy, 42, 1, 1));
	assert_eq!(h.engine.open_order_count(&acct(2), 0), 1);
}

#[test]
fn cap_ignores_ioc_fok_market() {
	let mut h = capped();
	full(&mut h);
	h.place(limit(acct(2), Side::Sell, 45, 5, 1));
	for (nonce, tif) in [(10, TimeInForce::Ioc), (11, TimeInForce::Fok)] {
		let outputs = h.place(PlaceOrder {
			tif,
			..limit(acct(1), Side::Buy, 45, 1, nonce)
		});
		assert!(!any_rejection(&outputs), "{tif:?}: {outputs:?}");
	}
	let outputs = h.place(market(acct(1), Side::Buy, 1, 20));
	assert!(!any_rejection(&outputs), "{outputs:?}");
	assert_eq!(h.engine.open_order_count(&acct(1), 0), CAP);
}

#[test]
fn cap_counts_only_this_market() {
	let mut h = capped();
	h.apply(Input::MarketCreated {
		id: 1,
		config: MarketConfig {
			max_open_orders: CAP,
			..config()
		},
		initial_price_ticks: 50,
		base_amount: 1,
		quote_amount: 1,
		base_credited: 0,
		quote_credited: 0,
	});
	full(&mut h);
	let outputs = h.place(PlaceOrder {
		market: 1,
		..limit(acct(1), Side::Buy, 40, 1, 3)
	});
	assert!(matches!(outputs.last(), Some(Output::OrderRested { .. })));
	assert_eq!(h.engine.open_order_count(&acct(1), 1), 1);
	assert_eq!(h.engine.open_order_count(&acct(1), 0), CAP);
}

#[test]
fn cap_frees_slot_after_fill_or_cancel() {
	let mut h = capped();
	let first = h.next_seq();
	full(&mut h);
	// Cancel frees one slot.
	h.apply(Input::CancelOrder(CancelOrder {
		account: acct(1),
		market: 0,
		target: CancelTarget::Id(first),
		signer: Signer::Account,
	}));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 1);
	h.place(limit(acct(1), Side::Buy, 39, 1, 3));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), CAP);
	// A full fill frees one too: account 2 sells into the best bid (41).
	h.place(limit(acct(2), Side::Sell, 41, 1, 1));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 1);
	let outputs = h.place(limit(acct(1), Side::Buy, 38, 1, 4));
	assert!(matches!(outputs.last(), Some(Output::OrderRested { .. })));
}

#[test]
fn cap_checked_before_matching() {
	let mut h = capped();
	full(&mut h);
	h.place(limit(acct(2), Side::Sell, 50, 1, 1));
	let before = h.engine.clone();
	// Buys 3 lots at 50: would fill 1 against account 2, then rest 2.
	let outputs = h.place(limit(acct(1), Side::Buy, 50, 3, 3));
	assert!(rejected_with(&outputs, RejectReason::TooManyOpenOrders));
	assert_eq!(h.engine.market(0), before.market(0));
	assert_eq!(h.engine.balances(), before.balances());
	assert_eq!(h.engine.open_orders().count(), before.open_orders().count());
}

#[test]
fn open_order_count_survives_snapshot_restore() {
	let mut h = capped();
	full(&mut h);
	let restored = Engine::decode(&mut &h.engine.encode()[..]).expect("decodes");
	assert_eq!(restored.open_order_count(&acct(1), 0), CAP);
	assert_eq!(restored.state_hash(), h.engine.state_hash());
}
