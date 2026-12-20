use super::*;
use crate::{Balance, CancelAll, CancelOrder, CancelReason, CancelTarget, RejectReason};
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

#[test]
fn cancel_by_id_unlocks_funds() {
	let (mut h, id) = resting_buy();
	let outputs = h.apply(cancel(acct(1), 0, CancelTarget::Id(id)));
	assert_eq!(
		outputs,
		vec![Output::OrderCancelled {
			order_id: id,
			account: acct(1),
			market: 0,
			remaining_lots: 2,
			reason: CancelReason::User
		}]
	);
	assert_eq!(
		h.engine.balance(&acct(1), QUOTE),
		Balance {
			available: 1_000,
			locked: 0
		}
	);
	assert!(h.engine.market(0).unwrap().book.is_empty());
}

#[test]
fn cancel_by_nonce() {
	let (mut h, id) = resting_buy();
	let outputs = h.apply(cancel(acct(1), 0, CancelTarget::Nonce(7)));
	assert!(matches!(outputs[0], Output::OrderCancelled { order_id, .. } if order_id == id));
	assert_eq!(h.engine.open_orders().count(), 0);
}

#[test]
fn rejects_cancels_of_other_accounts_markets_or_closed_orders() {
	let (mut h, id) = resting_buy();
	for input in [
		cancel(acct(2), 0, CancelTarget::Id(id)),
		cancel(acct(1), 1, CancelTarget::Id(id)),
		cancel(acct(2), 0, CancelTarget::Nonce(7)),
		cancel(acct(1), 0, CancelTarget::Id(id + 1)),
	] {
		let Input::CancelOrder(c) = input.clone() else {
			unreachable!()
		};
		assert_eq!(
			h.apply(input),
			vec![Output::CancelRejected {
				account: c.account,
				target: c.target,
				reason: None,
			}]
		);
	}
	assert_eq!(h.engine.open_orders().count(), 1);
	h.apply(cancel(acct(1), 0, CancelTarget::Id(id)));
	assert!(matches!(
		h.apply(cancel(acct(1), 0, CancelTarget::Id(id)))[0],
		Output::CancelRejected { .. }
	));
}

#[test]
fn cancels_work_while_draining() {
	let (mut h, id) = resting_buy();
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	assert!(matches!(
		h.apply(cancel(acct(1), 0, CancelTarget::Id(id)))[0],
		Output::OrderCancelled { .. }
	));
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

fn cancelled_ids(outputs: &[Output]) -> Vec<u64> {
	outputs
		.iter()
		.filter_map(|o| match o {
			Output::OrderCancelled {
				order_id,
				reason: CancelReason::User,
				..
			} => Some(*order_id),
			_ => None,
		})
		.collect()
}

#[test]
fn cancel_all_one_market() {
	let mut h = two_markets();
	let a = place_on(&mut h, 0, limit(acct(1), Side::Buy, 50, 1, 1));
	let b = place_on(&mut h, 0, limit(acct(1), Side::Sell, 52, 1, 2));
	let other = place_on(&mut h, 1, limit(acct(1), Side::Buy, 50, 1, 3));
	let theirs = place_on(&mut h, 0, limit(acct(2), Side::Buy, 49, 1, 1));
	let outputs = h.apply(cancel_all(acct(1), Some(0), 10));
	assert_eq!(cancelled_ids(&outputs), vec![a, b]);
	assert_eq!(
		outputs.last(),
		Some(&Output::CancelledAll {
			account: acct(1),
			market: Some(0),
			count: 2
		})
	);
	assert_eq!(outputs.len(), 3);
	assert_eq!(open_ids(&h), vec![other, theirs]);
}

#[test]
fn cancel_all_every_market() {
	let mut h = two_markets();
	let a = place_on(&mut h, 0, limit(acct(1), Side::Buy, 50, 1, 1));
	let b = place_on(&mut h, 1, limit(acct(1), Side::Buy, 50, 1, 2));
	let c = place_on(&mut h, 0, limit(acct(1), Side::Sell, 52, 1, 3));
	let theirs = place_on(&mut h, 1, limit(acct(2), Side::Buy, 49, 1, 1));
	let outputs = h.apply(cancel_all(acct(1), None, 10));
	assert_eq!(cancelled_ids(&outputs), vec![a, b, c]);
	assert_eq!(
		outputs.last(),
		Some(&Output::CancelledAll {
			account: acct(1),
			market: None,
			count: 3
		})
	);
	assert_eq!(open_ids(&h), vec![theirs]);
}

#[test]
fn cancel_all_empty_scope_count_zero() {
	let mut h = two_markets();
	place_on(&mut h, 1, limit(acct(1), Side::Buy, 50, 1, 1));
	let outputs = h.apply(cancel_all(acct(1), Some(0), 10));
	assert_eq!(
		outputs,
		vec![Output::CancelledAll {
			account: acct(1),
			market: Some(0),
			count: 0
		}]
	);
	assert_eq!(h.engine.open_orders().count(), 1);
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
fn cancel_all_releases_locks() {
	let mut h = two_markets();
	place_on(&mut h, 0, limit(acct(1), Side::Buy, 50, 3, 1));
	place_on(&mut h, 1, limit(acct(1), Side::Sell, 52, 2, 2));
	h.apply(cancel_all(acct(1), None, 10));
	for (asset, total) in [(QUOTE, 1_000_000), (BASE, 100_000), (OTHER_BASE, 100_000)] {
		assert_eq!(
			h.engine.balance(&acct(1), asset),
			Balance {
				available: total,
				locked: 0
			}
		);
	}
}

#[test]
fn cancel_all_allowed_when_draining_and_frozen() {
	let mut h = two_markets();
	place_on(&mut h, 0, limit(acct(1), Side::Buy, 50, 1, 1));
	place_on(&mut h, 0, limit(acct(1), Side::Buy, 49, 1, 2));
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	let outputs = h.apply(cancel_all(acct(1), Some(0), 10));
	assert_eq!(cancelled_ids(&outputs).len(), 2);
	assert!(matches!(
		outputs.last(),
		Some(Output::CancelledAll { count: 2, .. })
	));
	h.apply(Input::ModeChanged {
		mode: EngineMode::Frozen,
	});
	assert_eq!(
		h.apply(cancel_all(acct(1), None, 11)),
		vec![Output::CancelledAll {
			account: acct(1),
			market: None,
			count: 0
		}]
	);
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
