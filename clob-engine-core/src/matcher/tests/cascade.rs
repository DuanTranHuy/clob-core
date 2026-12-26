//! What other records may do while a stop cascade is still queued. The sequencer runs a
//! bounded turn of triggered stops between two other records, so a cancel, an order, or a
//! market update can land while stops wait in the queue.

use super::{
	stops::{open_stop_ids, placed, stop},
	triggers::{queue, queue_of, run},
	*,
};
use crate::{quote_units, CancelReason, OrderId, RejectReason, StopKind};

/// Account 1's `count` buy stop-limits of one lot, triggered at 52 with limit 53, then one
/// fill at 52 that queues them all. Returns their ids, which is the queue.
fn cascade(h: &mut Harness, count: u64) -> Vec<OrderId> {
	let ids: Vec<OrderId> = (1..=count)
		.map(|nonce| {
			placed(
				h,
				stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, nonce),
			)
		})
		.collect();
	h.place(limit(acct(2), Side::Sell, 52, 1, 1_000));
	h.place(limit(acct(3), Side::Buy, 52, 1, 1_000));
	assert_eq!(queue_of(h), ids);
	ids
}

fn triggered_id(outputs: &[Output]) -> Option<OrderId> {
	match outputs.first() {
		Some(Output::StopTriggered { stop_id }) => Some(*stop_id),
		_ => None,
	}
}

#[test]
fn a_stop_cancelled_while_queued_unlocks_once_and_never_runs() {
	let mut h = funded();
	let ids = cascade(&mut h, 4);
	let lock = quote_units(&config(), 53, 1).unwrap();
	assert_eq!(h.held(acct(1), QUOTE), 4 * lock);
	assert_eq!(triggered_id(&run(&mut h)), Some(ids[0]));
	// The first stop rests at 53 and keeps its lock as an order; three stops wait.
	assert_eq!(h.held(acct(1), QUOTE), 4 * lock);

	// The cancel lands between two turns and takes a stop from the middle of the queue.
	assert!(h.matcher.is_triggered(ids[2]));
	let outputs = h
		.cancel(cancel_order(acct(1), 0, CancelTarget::Id(ids[2])))
		.outputs;
	assert_eq!(
		outputs,
		vec![Output::StopCancelled {
			stop_id: ids[2],
			account: acct(1),
			market: 0,
			reason: CancelReason::User
		}]
	);
	assert_eq!(h.held(acct(1), QUOTE), 3 * lock);
	assert_eq!(queue_of(&h), [ids[1], ids[3]]);
	assert_eq!(h.matcher.triggered_len(), 2);
	assert!(!h.matcher.is_triggered(ids[2]) && h.matcher.stop(ids[2]).is_none());
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 3);
	// It is gone: a second cancel, by id or by its nonce, finds nothing and unlocks nothing.
	for target in [CancelTarget::Id(ids[2]), CancelTarget::Nonce(3)] {
		let outputs = h.cancel(cancel_order(acct(1), 0, target)).outputs;
		assert!(matches!(
			outputs.as_slice(),
			[Output::CancelRejected { reason: None, .. }]
		));
	}
	assert_eq!(h.held(acct(1), QUOTE), 3 * lock);

	// The others run in the order they were queued, and then the queue is empty.
	assert_eq!(triggered_id(&run(&mut h)), Some(ids[1]));
	assert_eq!(triggered_id(&run(&mut h)), Some(ids[3]));
	assert!(!h.matcher.has_triggered());
	assert!(run(&mut h).is_empty());
	assert_eq!(h.held(acct(1), QUOTE), 3 * lock);
	assert_eq!(h.matcher.open_orders().count(), 3);
}

#[test]
fn an_order_placed_mid_cascade_trades_before_a_queued_stop() {
	let mut h = funded();
	let ids = cascade(&mut h, 2);
	// One lot is offered at 53, the stops' limit. Account 3's order arrives while both
	// stops are still queued and takes it.
	h.place(limit(acct(2), Side::Sell, 53, 1, 2_000));
	let outputs = h.place(limit(acct(3), Side::Buy, 53, 1, 2_001));
	assert!(outputs
		.iter()
		.any(|output| matches!(output, Output::Fill(fill) if fill.price_ticks == 53)));
	// That fill reaches no stop twice: the queue is what it was.
	assert_eq!(queue_of(&h), ids);
	// The stops then run against the book as it is now: nothing is left to buy, so each
	// rests at its limit, in queue order.
	for id in ids {
		let outputs = run(&mut h);
		assert_eq!(triggered_id(&outputs), Some(id));
		assert!(!outputs
			.iter()
			.any(|output| matches!(output, Output::Fill(_))));
		assert!(matches!(
			outputs.last(),
			Some(Output::OrderRested { order_id, .. }) if *order_id == id
		));
	}
}

#[test]
fn a_stop_placed_mid_cascade_waits_for_its_own_trigger() {
	let mut h = funded();
	let ids = cascade(&mut h, 2);
	// The market trades at 52 now, so a buy stop at 52 would already be triggered; one at
	// 54 is pending and does not join the queue.
	let outputs = h.place_stop(stop(acct(2), Side::Buy, StopKind::Limit, 52, 53, 1, 50));
	assert!(matches!(
		outputs.as_slice(),
		[Output::OrderRejected {
			reason: RejectReason::StopWouldTrigger,
			..
		}]
	));
	let pending = placed(
		&mut h,
		stop(acct(2), Side::Buy, StopKind::Limit, 54, 55, 1, 51),
	);
	assert_eq!(queue_of(&h), ids);
	assert!(!h.matcher.is_triggered(pending));
}

#[test]
fn disabling_a_market_mid_cascade_rejects_only_its_stops() {
	let mut h = funded();
	h.apply(market_created(1, config()));
	let in_other = |nonce| PlaceStop {
		market: 1,
		..stop(acct(2), Side::Buy, StopKind::Limit, 52, 53, 1, nonce)
	};
	// The queue mixes both markets: 0, 1, 0, 1. Each market also has a pending stop.
	let a = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 1),
	);
	let b = placed(&mut h, in_other(1));
	let c = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 2),
	);
	let d = placed(&mut h, in_other(2));
	let pending = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 1, 3),
	);
	let other_pending = placed(&mut h, in_other(3));
	for id in [a, b, c, d] {
		queue(&mut h, id);
	}
	let applied = h.apply(MatcherInput::MarketUpdated {
		id: 0,
		config: MarketConfig {
			enabled: false,
			..config()
		},
	});
	// Market 0's stops go, queued and pending, in id order.
	let rejected: Vec<OrderId> = applied
		.outputs
		.iter()
		.map(|output| match output {
			Output::StopRejected {
				stop_id,
				market: 0,
				reason: RejectReason::MarketDisabled,
				..
			} => *stop_id,
			other => panic!("{other:?}"),
		})
		.collect();
	assert_eq!(rejected, [a, c, pending]);
	assert_eq!((h.held(acct(1), QUOTE), h.held(acct(1), BASE)), (0, 0));
	// Market 1's keep their places.
	assert_eq!(queue_of(&h), [b, d]);
	assert_eq!(open_stop_ids(&h), [b, d, other_pending]);
	assert_eq!(triggered_id(&run(&mut h)), Some(b));
	assert_eq!(triggered_id(&run(&mut h)), Some(d));
}
