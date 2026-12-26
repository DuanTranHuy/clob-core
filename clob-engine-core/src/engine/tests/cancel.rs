use super::*;
use crate::{CancelAll, CancelOrder, CancelTarget, RejectReason};
use clob_primitives::AssetKind;

fn cancel(account: AccountId, market: u32, target: CancelTarget) -> Input {
	Input::CancelOrder(CancelOrder {
		account,
		market,
		target,
		signer: Signer::Account,
	})
}

fn resting_buy() -> (Harness, u64) {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	let id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 50, 2, 7));
	(h, id)
}

const OTHER_BASE: AssetKind = AssetKind::Asset(2);

fn cancel_all(account: AccountId, market: Option<u32>, nonce: u64) -> Input {
	Input::CancelAll(CancelAll {
		account,
		market,
		nonce,
		signer: Signer::Account,
	})
}

/// Markets 0 and 1 listed; accounts 1 and 2 funded with quote and both bases.
fn two_markets() -> Harness {
	let mut h = Harness::listed();
	h.apply(Input::MarketCreated {
		id: 1,
		config: MarketConfig {
			base: OTHER_BASE,
			..config()
		},
		initial_price_ticks: 50,
		base_amount: 1,
		quote_amount: 1,
		base_credited: 0,
		quote_credited: 0,
	});
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 1_000_000);
		h.deposit(acct(n), BASE, 100_000);
		h.deposit(acct(n), OTHER_BASE, 100_000);
	}
	h
}

fn place_on(h: &mut Harness, market: u32, order: PlaceOrder) -> u64 {
	let id = h.next_seq();
	h.place(PlaceOrder { market, ..order });
	id
}

fn open_ids(h: &Harness) -> Vec<u64> {
	h.engine.open_orders().map(|o| o.id).collect()
}

#[test]
fn cancel_all_nonce_reused_rejected() {
	let mut h = two_markets();
	let id = place_on(&mut h, 0, limit(acct(1), Side::Buy, 50, 1, 1));
	// Same nonce as the resting order: the window already holds it.
	let outputs = h.apply(cancel_all(acct(1), None, 1));
	assert_eq!(
		outputs,
		vec![Output::CancelRejected {
			account: acct(1),
			target: CancelTarget::Nonce(1),
			reason: None,
		}]
	);
	assert_eq!(open_ids(&h), vec![id]);
	// A fresh nonce works once, and then it is spent for orders too.
	assert!(matches!(
		h.apply(cancel_all(acct(1), None, 5))[..],
		[
			Output::OrderCancelled { .. },
			Output::CancelledAll { count: 1, .. }
		]
	));
	assert!(matches!(
		h.apply(cancel_all(acct(1), None, 5))[..],
		[Output::CancelRejected { .. }]
	));
	assert!(matches!(
		h.place(limit(acct(1), Side::Buy, 50, 1, 5))[..],
		[Output::OrderRejected {
			reason: RejectReason::NonceReused,
			..
		}]
	));
}

#[test]
fn cancel_all_nonce_is_not_an_order_nonce() {
	let mut h = two_markets();
	let id = place_on(&mut h, 0, limit(acct(1), Side::Buy, 50, 1, 7));
	h.apply(cancel_all(acct(1), Some(1), 9));
	// A cancel by nonce 9 finds no order; nonce 7 still finds the resting one.
	assert!(matches!(
		h.apply(cancel(acct(1), 0, CancelTarget::Nonce(9)))[..],
		[Output::CancelRejected { .. }]
	));
	assert!(matches!(
		h.apply(cancel(acct(1), 0, CancelTarget::Nonce(7)))[..],
		[Output::OrderCancelled { order_id, .. }] if order_id == id
	));
}

#[test]
fn a_rejected_cancel_is_known_without_applying_it() {
	let (mut h, id) = resting_buy();
	let of = |input: Input| match input {
		Input::CancelOrder(cancel) => cancel,
		other => panic!("{other:?}"),
	};
	let mine = of(cancel(acct(1), 0, CancelTarget::Nonce(7)));
	let theirs = of(cancel(acct(2), 0, CancelTarget::Nonce(7)));
	assert_eq!(h.engine.cancel_rejection(h.now, &mine), None);
	assert_eq!(
		h.engine.cancel_rejection(h.now, &theirs),
		Some(Output::CancelRejected {
			account: acct(2),
			target: CancelTarget::Nonce(7),
			reason: None,
		})
	);
	let by_stranger = CancelOrder {
		signer: Signer::Agent([9; 32]),
		..mine
	};
	assert_eq!(
		h.engine.cancel_rejection(h.now, &by_stranger),
		Some(Output::CancelRejected {
			account: acct(1),
			target: CancelTarget::Nonce(7),
			reason: Some(RejectReason::UnknownAgent),
		})
	);
	// Once the order is cancelled, the same signed cancel is rejected for ever.
	assert!(matches!(
		h.apply(Input::CancelOrder(mine))[..],
		[Output::OrderCancelled { order_id, .. }] if order_id == id
	));
	assert!(h.engine.cancel_rejection(h.now, &mine).is_some());
	assert!(h.engine.cancel_rejection(u64::MAX, &mine).is_some());

	// A cancel-all: fresh once, then rejected for ever; an account without a nonce window
	// is fresh.
	let all = CancelAll {
		account: acct(1),
		market: None,
		nonce: 9,
		signer: Signer::Account,
	};
	assert_eq!(h.engine.cancel_all_rejection(h.now, &all), None);
	h.apply(Input::CancelAll(all));
	assert_eq!(
		h.engine.cancel_all_rejection(h.now, &all),
		Some(Output::CancelRejected {
			account: acct(1),
			target: CancelTarget::Nonce(9),
			reason: None,
		})
	);
	let unseen = CancelAll {
		account: acct(5),
		..all
	};
	assert_eq!(h.engine.cancel_all_rejection(h.now, &unseen), None);
}
