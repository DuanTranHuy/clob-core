//! Cancelling stop orders: by id, by nonce, while queued, and through a cancel-all.

use super::{
	stops::{cancel, funded, locked, placed, queue, stop},
	*,
};
use crate::{Balance, CancelAll, CancelReason, CancelTarget, StopKind};

#[test]
fn cancel_stop_by_id_and_by_nonce_releases_lock() {
	let mut h = funded();
	let buy = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 2, 7),
	);
	let sell = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 2, 8),
	);
	// Another account, another market, and an unknown nonce find nothing.
	for input in [
		cancel(acct(2), 0, CancelTarget::Id(buy)),
		cancel(acct(1), 1, CancelTarget::Id(buy)),
		cancel(acct(2), 0, CancelTarget::Nonce(7)),
		cancel(acct(1), 0, CancelTarget::Nonce(9)),
	] {
		let outputs = h.apply(input);
		assert!(
			matches!(
				outputs.as_slice(),
				[Output::CancelRejected { reason: None, .. }]
			),
			"{outputs:?}"
		);
	}
	assert_eq!(h.engine.open_stops().count(), 2);
	let outputs = h.apply(cancel(acct(1), 0, CancelTarget::Id(buy)));
	assert_eq!(
		outputs,
		vec![Output::StopCancelled {
			stop_id: buy,
			account: acct(1),
			market: 0,
			reason: CancelReason::User
		}]
	);
	assert_eq!(
		h.engine.balance(&acct(1), QUOTE),
		Balance {
			available: 1_000_000,
			locked: 0
		}
	);
	let outputs = h.apply(cancel(acct(1), 0, CancelTarget::Nonce(8)));
	assert_eq!(
		outputs,
		vec![Output::StopCancelled {
			stop_id: sell,
			account: acct(1),
			market: 0,
			reason: CancelReason::User
		}]
	);
	assert_eq!(
		h.engine.balance(&acct(1), BASE),
		Balance {
			available: 100_000,
			locked: 0
		}
	);
	assert_eq!(h.engine.open_stops().count(), 0);
	assert!(h.engine.stops_by_trigger.is_empty());
	assert!(h.engine.by_account.is_empty() && h.engine.by_nonce.is_empty());
	// Gone: a second cancel finds nothing.
	let outputs = h.apply(cancel(acct(1), 0, CancelTarget::Nonce(8)));
	assert!(matches!(
		outputs.as_slice(),
		[Output::CancelRejected { .. }]
	));
}

#[test]
fn cancel_removes_a_queued_stop() {
	let mut h = funded();
	let first = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
	);
	let second = placed(
		&mut h,
		stop(acct(2), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
	);
	queue(&mut h, first);
	queue(&mut h, second);
	let outputs = h.apply(cancel(acct(1), 0, CancelTarget::Nonce(1)));
	assert!(matches!(
		outputs.as_slice(),
		[Output::StopCancelled { stop_id, .. }] if *stop_id == first
	));
	assert_eq!(
		h.engine.triggered.iter().copied().collect::<Vec<_>>(),
		[second]
	);
	assert_eq!(locked(&h, 1, QUOTE), 0);
	assert!(h.engine.stop(first).is_none() && h.engine.stop(second).is_some());
}

#[test]
fn cancel_all_includes_stops() {
	let mut h = funded();
	let order_id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 45, 1, 1));
	let pending = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 1, 2),
	);
	let queued = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 3),
	);
	queue(&mut h, queued);
	let other = placed(
		&mut h,
		stop(acct(2), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
	);
	// A scope that holds nothing of the account's cancels nothing.
	let outputs = h.apply(Input::CancelAll(CancelAll {
		account: acct(1),
		market: Some(5),
		nonce: 10,
		signer: Signer::Account,
	}));
	assert_eq!(
		outputs,
		vec![Output::CancelledAll {
			account: acct(1),
			market: Some(5),
			count: 0
		}]
	);
	let outputs = h.apply(Input::CancelAll(CancelAll {
		account: acct(1),
		market: Some(0),
		nonce: 11,
		signer: Signer::Account,
	}));
	let stop_cancelled = |stop_id| Output::StopCancelled {
		stop_id,
		account: acct(1),
		market: 0,
		reason: CancelReason::User,
	};
	assert_eq!(
		outputs,
		vec![
			Output::OrderCancelled {
				order_id,
				account: acct(1),
				market: 0,
				remaining_lots: 1,
				reason: CancelReason::User
			},
			stop_cancelled(pending),
			stop_cancelled(queued),
			Output::CancelledAll {
				account: acct(1),
				market: Some(0),
				count: 3
			},
		]
	);
	assert_eq!((locked(&h, 1, QUOTE), locked(&h, 1, BASE)), (0, 0));
	assert!(h.engine.triggered.is_empty());
	assert_eq!(
		h.engine.open_stops().map(|s| s.id).collect::<Vec<_>>(),
		[other]
	);
}
