//! Cancels: the nonce, and rejections known before the record applies.

use super::*;
use clob_engine_core::{CancelOrder, CancelTarget};

const OTHER_BASE: AssetKind = AssetKind::Asset(2);

fn cancel(account: AccountId, market: MarketId, target: CancelTarget) -> CancelOrder {
	CancelOrder {
		account,
		market,
		target,
		signer: Signer::Account,
	}
}

fn cancel_all(market: Option<MarketId>, nonce: u64) -> CancelAll {
	CancelAll {
		account: acct(1),
		market,
		nonce,
		signer: Signer::Account,
	}
}

/// Markets 0 and 1 listed; account 1 has quote.
fn two_markets() -> Harness {
	let mut h = Harness::listed();
	h.apply(market_created(
		1,
		MarketConfig {
			base: OTHER_BASE,
			..config()
		},
	));
	h.deposit(acct(1), QUOTE, 1_000_000);
	h
}

fn rejected(target: CancelTarget, reason: Option<RejectReason>) -> Output {
	Output::CancelRejected {
		account: acct(1),
		target,
		reason,
	}
}

#[test]
fn cancel_all_nonce_reused_rejected() {
	let mut h = two_markets();
	let id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	// Same nonce as the resting order: the window already holds it.
	assert_eq!(
		h.apply(Input::CancelAll(cancel_all(None, 1))),
		[rejected(CancelTarget::Nonce(1), None)]
	);
	assert_eq!(h.open_ids(), [id]);
	// A fresh nonce works once, and then it is spent for orders too.
	assert!(matches!(
		h.apply(Input::CancelAll(cancel_all(None, 5)))[..],
		[
			Output::OrderCancelled { .. },
			Output::CancelledAll { count: 1, .. }
		]
	));
	assert_eq!(
		h.apply(Input::CancelAll(cancel_all(None, 5))),
		[rejected(CancelTarget::Nonce(5), None)]
	);
	let outputs = h.place(limit(acct(1), Side::Buy, 50, 1, 5));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::NonceReused));
}

#[test]
fn cancel_all_nonce_is_not_an_order_nonce() {
	let mut h = two_markets();
	let id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 50, 1, 7));
	h.apply(Input::CancelAll(cancel_all(Some(1), 9)));
	// A cancel by nonce 9 finds no order; nonce 7 still finds the resting one.
	let by_nonce = |nonce| Input::CancelOrder(cancel(acct(1), 0, CancelTarget::Nonce(nonce)));
	assert_eq!(
		h.apply(by_nonce(9)),
		[rejected(CancelTarget::Nonce(9), None)]
	);
	assert!(matches!(
		h.apply(by_nonce(7))[..],
		[Output::OrderCancelled { order_id, .. }] if order_id == id
	));
}

/// `Harness` compares each prediction with what `apply` answers; this pins what they are.
#[test]
fn a_rejected_cancel_is_known_without_applying_it() {
	let mut h = two_markets();
	let id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 50, 2, 7));
	let mine = cancel(acct(1), 0, CancelTarget::Nonce(7));
	assert_eq!(h.fused.cancel_rejection(h.now, &mine), None);
	let by_stranger = CancelOrder {
		signer: Signer::Agent([9; 32]),
		..mine
	};
	let unknown = Some(RejectReason::UnknownAgent);
	for (refused, expected) in [
		// No open leg at all, no leg in that market, and a leg but another target.
		(
			CancelOrder {
				account: acct(2),
				..mine
			},
			Output::CancelRejected {
				account: acct(2),
				target: mine.target,
				reason: None,
			},
		),
		(
			CancelOrder { market: 1, ..mine },
			rejected(mine.target, None),
		),
		(
			cancel(acct(1), 0, CancelTarget::Id(id + 1)),
			rejected(CancelTarget::Id(id + 1), None),
		),
		// The signer comes first, with a leg and without one.
		(by_stranger, rejected(mine.target, unknown)),
		(
			CancelOrder {
				market: 1,
				..by_stranger
			},
			rejected(mine.target, unknown),
		),
	] {
		assert_eq!(
			h.fused.cancel_rejection(h.now, &refused),
			Some(expected.clone())
		);
		assert_eq!(h.apply(Input::CancelOrder(refused)), [expected]);
	}
	// Once the order is cancelled, the same signed cancel is rejected for ever.
	assert!(matches!(
		h.apply(Input::CancelOrder(mine))[..],
		[Output::OrderCancelled { order_id, .. }] if order_id == id
	));
	for now in [h.now, u64::MAX] {
		assert_eq!(
			h.fused.cancel_rejection(now, &mine),
			Some(rejected(mine.target, None))
		);
	}

	// A cancel-all: fresh once, then rejected for ever; an account without a nonce window
	// is fresh.
	let all = cancel_all(None, 9);
	assert_eq!(h.fused.cancel_all_rejection(h.now, &all), None);
	h.apply(Input::CancelAll(all));
	assert_eq!(
		h.fused.cancel_all_rejection(h.now, &all),
		Some(rejected(CancelTarget::Nonce(9), None))
	);
	let unseen = CancelAll {
		account: acct(5),
		..all
	};
	assert_eq!(h.fused.cancel_all_rejection(h.now, &unseen), None);
}
