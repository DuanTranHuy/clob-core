//! Records that would break an index, which are refused before they do, and indexes that are
//! broken already, which stop the matcher instead of giving a wrong answer.

use super::{
	stops::{placed, stop},
	triggers::queue,
	*,
};
use crate::{
	matcher::{decode_matcher_snapshot, encode_matcher_snapshot, legs::LegTally},
	EngineMode, FillCap, OrderId, StopKind,
};

fn order_with(nonce: u64) -> Message {
	Message::Place {
		order: limit(acct(1), Side::Buy, 48, 1, nonce),
		funds: quote(480),
	}
}

fn stop_with(nonce: u64) -> Message {
	Message::PlaceStop {
		stop: stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, nonce),
		funds: quote(560),
	}
}

/// The harness checks that the refusal changes nothing.
#[test]
fn a_nonce_that_is_open_is_not_taken_again() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 48, 1, 1));
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2),
	);
	let queued = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 3),
	);
	queue(&mut h, queued);
	for nonce in [1, 2, 3] {
		for again in [order_with(nonce), stop_with(nonce)] {
			let refused = h.try_apply(message(h.seq + 1, again));
			let error = MatcherError::NonceInUse {
				account: acct(1),
				nonce,
			};
			assert_eq!(refused, Err(error), "{again:?}");
		}
	}
	// It is the account's own.
	h.place(limit(acct(2), Side::Buy, 48, 1, 1));
	assert_eq!(h.matcher.rows.nonces().count(), 4);
}

#[test]
fn a_new_epoch_needs_a_freeze() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 48, 1, 1));
	for mode in [EngineMode::Active, EngineMode::Draining] {
		h.apply(MatcherInput::ModeChanged { mode });
		assert_eq!(
			h.try_apply(MatcherInput::Unfrozen { epoch: 1 }),
			Err(MatcherError::NotFrozen)
		);
	}
	assert_eq!(h.matcher.open_orders().count(), 1);
}

/// Breaks one index of a matcher with this order and this stop, both of account 1.
type Fault = fn(&mut Matcher, OrderId, OrderId);

/// Takes `id` out of the ids of account 1.
fn unlist(m: &mut Matcher, id: OrderId) {
	let removed = m.rows.change(&acct(1), |row| row.ids.remove(id));
	assert!(removed.is_some());
}

/// Takes `nonce` out of the nonces of account 1.
fn unname(m: &mut Matcher, nonce: u64) {
	let removed = m.rows.change(&acct(1), |row| row.nonces.remove(nonce));
	assert!(removed.is_some());
}

#[test]
fn a_broken_index_is_fatal() {
	let mut h = funded();
	let order = h.next_seq();
	h.place(limit(acct(1), Side::Sell, 52, 1, 1));
	let waiting = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2),
	);
	let cancel = |id| Message::Cancel {
		cancel: cancel_order(acct(1), 0, CancelTarget::Id(id)),
	};
	let fok = Message::Place {
		order: PlaceOrder {
			tif: TimeInForce::Fok,
			..limit(acct(2), Side::Buy, 52, 1, 1)
		},
		funds: quote(520),
	};
	let cases: [(&str, Fault, Message, OrderId); 6] = [
		(
			"order by account",
			|m, order, _| unlist(m, order),
			cancel(order),
			order,
		),
		(
			"order by nonce",
			|m, _, _| unname(m, 1),
			cancel(order),
			order,
		),
		(
			"stop by account",
			|m, _, stop| unlist(m, stop),
			cancel(waiting),
			waiting,
		),
		(
			"stop by nonce",
			|m, _, _| unname(m, 2),
			cancel(waiting),
			waiting,
		),
		(
			"stop by market",
			|m, _, stop| assert!(m.stops_by_market.remove(&(0, stop))),
			cancel(waiting),
			waiting,
		),
		(
			"order on the book only",
			|m, order, _| assert!(m.orders.remove(&order).is_some()),
			fok,
			order,
		),
	];
	for (what, fault, sent, id) in cases {
		let mut broken = h.matcher.clone();
		fault(&mut broken, order, waiting);
		let record = MatcherRecord {
			seq: h.seq + 1,
			timestamp: h.now,
			input: message(h.seq + 1, sent),
		};
		let answer = broken.apply(&record);
		assert_eq!(answer, Err(MatcherError::BookCorrupt(id)), "{what}");
		assert_eq!(broken.legs, LegTally::default(), "{what}");
		broken.pool.assert_nothing_free();
		broken.rows.assert_tidy();
		broken.pool.assert_counted(&broken.rows);
		let bytes = encode_matcher_snapshot(&broken);
		let (cap, interval) = (FillCap::default(), FeeInterval::default());
		let read = decode_matcher_snapshot(&bytes, broken.last_seq, cap, interval);
		assert!(read.is_err(), "{what}");
	}
	// An id that is open already cannot come in again.
	let twice = h.matcher.step(acct(1)).index_open(acct(1), 0, order, 9);
	assert_eq!(twice, Err(MatcherError::BookCorrupt(order)));
}

/// An error in the middle of a record leaves the money it was moving where a snapshot shows it.
#[test]
fn a_snapshot_after_a_fatal_error_is_refused() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 52, 1, 1));
	let maker = h.seq;
	let buy = |tif| Message::Place {
		order: PlaceOrder {
			tif,
			..limit(acct(2), Side::Buy, 52, 1, 1)
		},
		funds: quote(520),
	};
	let by_nonce: Fault = |m, _, _| unname(m, 1);
	let order: Fault = |m, id, _| assert!(m.orders.remove(&id).is_some());
	// The first fails after the fill moved the money, the second before anything is locked.
	for (what, fault, tif) in [
		("after a fill", by_nonce, TimeInForce::Gtc),
		("before the lock", order, TimeInForce::Fok),
	] {
		let mut broken = h.matcher.clone();
		fault(&mut broken, maker, 0);
		let last_seq = broken.last_seq;
		let answer = broken.apply(&MatcherRecord {
			seq: h.seq + 1,
			timestamp: h.now,
			input: message(h.seq + 1, buy(tif)),
		});
		assert_eq!(answer, Err(MatcherError::BookCorrupt(maker)), "{what}");
		let totals = [(QUOTE, 520), (BASE, 100)].into();
		assert_eq!(*broken.pool.totals(), totals, "{what}");
		broken.rows.assert_tidy();
		broken.pool.assert_counted(&broken.rows);
		let (cap, interval) = (FillCap::default(), FeeInterval::default());
		let bytes = encode_matcher_snapshot(&broken);
		assert_eq!(
			decode_matcher_snapshot(&bytes, last_seq, cap, interval),
			Err("the pool holds funds that nothing locks"),
			"{what}"
		);
	}
}
