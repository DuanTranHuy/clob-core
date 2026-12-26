//! Cancelling pending and queued stop orders: by id, by nonce, and through a cancel-all.

use super::{
	stops::{open_stop_ids, placed, stop},
	triggers::{queue, queue_of},
	*,
};
use crate::{CancelReason, OrderId, StopKind};

fn stop_cancelled(stop_id: OrderId) -> Output {
	Output::StopCancelled {
		stop_id,
		account: acct(1),
		market: 0,
		reason: CancelReason::User,
	}
}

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
	for cancel in [
		cancel_order(acct(2), 0, CancelTarget::Id(buy)),
		cancel_order(acct(1), 1, CancelTarget::Id(buy)),
		cancel_order(acct(2), 0, CancelTarget::Nonce(7)),
		cancel_order(acct(1), 0, CancelTarget::Nonce(9)),
	] {
		assert_eq!(h.matcher.cancel_target(&cancel), None);
		let applied = h.cancel(cancel);
		assert!(
			matches!(
				applied.outputs.as_slice(),
				[Output::CancelRejected { reason: None, .. }]
			),
			"{applied:?}"
		);
		assert_eq!(applied.returns, []);
	}
	assert_eq!(open_stop_ids(&h), [buy, sell]);

	let by_id = cancel_order(acct(1), 0, CancelTarget::Id(buy));
	assert_eq!(h.matcher.cancel_target(&by_id), Some(buy));
	let applied = h.cancel(by_id);
	assert_eq!(applied.outputs, [stop_cancelled(buy)]);
	assert_eq!(
		applied.returns,
		[credit(acct(1), QUOTE, 1_120), closed(acct(1), 1)]
	);
	let by_nonce = cancel_order(acct(1), 0, CancelTarget::Nonce(8));
	assert_eq!(h.matcher.cancel_target(&by_nonce), Some(sell));
	let applied = h.cancel(by_nonce);
	assert_eq!(applied.outputs, [stop_cancelled(sell)]);
	assert_eq!(
		applied.returns,
		[credit(acct(1), BASE, 200), closed(acct(1), 1)]
	);
	assert_eq!(h.free(acct(1), QUOTE), 100_000);
	assert_eq!(h.free(acct(1), BASE), 100_000);
	assert_eq!(h.matcher.open_stops().count(), 0);
	assert!(h.matcher.stops_by_trigger.is_empty());
	assert!(h.matcher.by_account.is_empty() && h.matcher.by_nonce.is_empty());
	// Gone: a second cancel finds nothing.
	assert!(matches!(
		h.cancel(by_nonce).outputs.as_slice(),
		[Output::CancelRejected { .. }]
	));
}

#[test]
fn cancel_all_includes_pending_stops() {
	let mut h = funded();
	h.apply(market_created(1, config()));
	let first = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 1, 1),
	);
	let order_id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 45, 1, 2));
	let elsewhere = placed(
		&mut h,
		PlaceStop {
			market: 1,
			..stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 3)
		},
	);
	let last = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 4),
	);
	let other = placed(
		&mut h,
		stop(acct(2), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
	);
	let summary = |market, count| Output::CancelledAll {
		account: acct(1),
		market,
		count,
	};
	// A scope that holds nothing of the account's cancels nothing.
	let applied = h.cancel_all(cancel_all(acct(1), Some(5)));
	assert_eq!(applied.outputs, [summary(Some(5), 0)]);
	assert_eq!(applied.returns, []);
	// Orders and stops go in the order of their ids.
	let applied = h.cancel_all(cancel_all(acct(1), Some(0)));
	assert_eq!(
		applied.outputs,
		[
			stop_cancelled(first),
			Output::OrderCancelled {
				order_id,
				account: acct(1),
				market: 0,
				remaining_lots: 1,
				reason: CancelReason::User
			},
			stop_cancelled(last),
			summary(Some(0), 3),
		]
	);
	assert_eq!(
		applied.returns,
		[
			credit(acct(1), QUOTE, 450 + 560),
			credit(acct(1), BASE, 100),
			closed(acct(1), 3),
		]
	);
	assert_eq!(open_stop_ids(&h), [elsewhere, other]);
	let applied = h.cancel_all(cancel_all(acct(1), None));
	assert_eq!(applied.outputs.last(), Some(&summary(None, 1)));
	assert_eq!(open_stop_ids(&h), [other]);
	assert_eq!((h.held(acct(1), QUOTE), h.held(acct(1), BASE)), (0, 0));
}

/// Cancelling is allowed in every mode, so a waiting stop never traps its funds.
#[test]
fn a_stop_can_be_cancelled_in_every_mode() {
	use crate::input::EngineMode;
	for mode in [EngineMode::Draining, EngineMode::Frozen] {
		let mut h = funded();
		let id = placed(
			&mut h,
			stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
		);
		h.apply(MatcherInput::ModeChanged { mode });
		assert_eq!(open_stop_ids(&h), [id]);
		let applied = h.cancel(cancel_order(acct(1), 0, CancelTarget::Id(id)));
		assert_eq!(applied.outputs, [stop_cancelled(id)]);
	}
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
	let applied = h.cancel(cancel_order(acct(1), 0, CancelTarget::Nonce(1)));
	assert_eq!(applied.outputs, [stop_cancelled(first)]);
	assert_eq!(
		applied.returns,
		[credit(acct(1), QUOTE, 560), closed(acct(1), 1)]
	);
	assert_eq!(queue_of(&h), [second]);
	assert_eq!(h.held(acct(1), QUOTE), 0);
	assert!(h.matcher.stop(first).is_none() && h.matcher.stop(second).is_some());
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
	queue(&mut h, other);
	let summary = |market, count| Output::CancelledAll {
		account: acct(1),
		market,
		count,
	};
	// A scope that holds nothing of the account's cancels nothing.
	let applied = h.cancel_all(cancel_all(acct(1), Some(5)));
	assert_eq!(applied.outputs, [summary(Some(5), 0)]);
	let applied = h.cancel_all(cancel_all(acct(1), Some(0)));
	assert_eq!(
		applied.outputs,
		[
			Output::OrderCancelled {
				order_id,
				account: acct(1),
				market: 0,
				remaining_lots: 1,
				reason: CancelReason::User
			},
			stop_cancelled(pending),
			stop_cancelled(queued),
			summary(Some(0), 3),
		]
	);
	assert_eq!((h.held(acct(1), QUOTE), h.held(acct(1), BASE)), (0, 0));
	assert_eq!(queue_of(&h), [other]);
	assert_eq!(open_stop_ids(&h), [other]);
}
