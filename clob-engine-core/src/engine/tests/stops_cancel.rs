//! Cancelling queued stop orders, one by one and through a cancel-all. The matcher's file of
//! the same name covers pending ones.

use super::{
	stops::{cancel, funded, locked, placed, queue, stop},
	*,
};
use crate::{CancelAll, CancelReason, CancelTarget, StopKind};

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
