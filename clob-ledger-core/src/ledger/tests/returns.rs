//! What a matcher group sends back: credits and finished legs under the group's watermark.

use super::*;
use crate::Returns;
use clob_engine_core::{BalanceError, Return};

/// Market 0 listed; account 1 has two buys of 500 quote each open and nothing left.
fn two_open() -> Harness {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	for nonce in [1, 2] {
		h.place(limit(acct(1), Side::Buy, 50, 1, nonce));
	}
	h
}

/// An empty run of group 1.
fn run(first: Seq, last: Seq) -> Returns {
	Returns {
		from: 1,
		first,
		last,
		credits: vec![],
		closed: vec![],
		released: vec![],
	}
}

/// `receive` refuses `returns` and changes nothing, and so does the record that carries it.
fn refused(h: &mut Harness, returns: Returns) -> LedgerError {
	let before = h.ledger.clone();
	let error = h.ledger.receive(&returns).expect_err("refused");
	assert_eq!(h.ledger, before, "an error changes nothing");
	assert_eq!(h.try_apply(Input::Returns(returns)), Err(error.clone()));
	error
}

#[test]
fn credits_and_closed_apply_with_the_watermark() {
	let mut h = two_open();
	assert_eq!(h.ledger.applied(1), 0);
	let step = h.apply(Input::Returns(Returns {
		credits: vec![
			(acct(1), QUOTE, 100),
			(acct(2), BASE, 5),
			(acct(1), QUOTE, 23),
		],
		closed: vec![(acct(1), 0, 1)],
		..run(3, 7)
	}));
	assert_eq!(step, Step::default());
	assert_eq!(h.ledger.available(&acct(1), QUOTE), 123);
	assert_eq!(h.ledger.available(&acct(2), BASE), 5);
	assert_eq!(h.ledger.open_legs(&acct(1), 0), 1);
	assert_eq!(h.ledger.applied(1), 7);
	// `receive` alone does the same and takes no seq.
	let seq = h.ledger.last_seq();
	let returns = Returns {
		closed: vec![(acct(1), 0, 1)],
		..run(8, 8)
	};
	assert_eq!(h.ledger.receive(&returns), Ok(Step::default()));
	assert_eq!(h.ledger.open_legs(&acct(1), 0), 0);
	assert!(h.ledger.open_legs.is_empty(), "no zero is stored");
	assert_eq!(h.ledger.applied(1), 8);
	assert_eq!(h.ledger.last_seq(), seq);
	// Each group has its own watermark.
	assert_eq!(h.ledger.applied(2), 0);
	h.apply(Input::Returns(Returns {
		from: 2,
		..run(1, 1)
	}));
	assert_eq!((h.ledger.applied(1), h.ledger.applied(2)), (8, 1));
}

#[test]
fn stale_returns_are_fatal() {
	let mut h = two_open();
	let credit = |first, last| Returns {
		credits: vec![(acct(1), QUOTE, 1)],
		..run(first, last)
	};
	h.apply(Input::Returns(credit(3, 7)));
	// The same run, one that overlaps it, and one inside it.
	for (first, last) in [(3, 7), (7, 9), (5, 5)] {
		assert_eq!(
			refused(&mut h, credit(first, last)),
			LedgerError::StaleReturns {
				from: 1,
				applied: 7,
				first
			}
		);
	}
	h.apply(Input::Returns(credit(8, 8)));
	assert_eq!(h.ledger.available(&acct(1), QUOTE), 2);
}

#[test]
fn a_run_that_ends_before_it_starts_is_refused() {
	let mut h = two_open();
	assert_eq!(
		refused(&mut h, run(5, 4)),
		LedgerError::InvalidRun { first: 5, last: 4 }
	);
}

#[test]
fn closing_more_legs_than_are_open_is_fatal() {
	let mut h = two_open();
	for (closed, account, market, open, legs) in [
		(vec![(acct(1), 0, 3)], acct(1), 0, 2, 3),
		// The entries of one run add up.
		(vec![(acct(1), 0, 1), (acct(1), 0, 2)], acct(1), 0, 1, 2),
		(vec![(acct(1), 0, 1), (acct(2), 0, 1)], acct(2), 0, 0, 1),
		(vec![(acct(1), 1, 1)], acct(1), 1, 0, 1),
	] {
		let returns = Returns {
			credits: vec![(acct(1), QUOTE, 5)],
			closed,
			..run(1, 1)
		};
		assert_eq!(
			refused(&mut h, returns),
			LedgerError::TooManyClosed {
				account,
				market,
				open,
				closed: legs
			}
		);
	}
}

#[test]
fn a_credit_that_overflows_is_fatal() {
	let mut h = two_open();
	h.deposit(acct(2), QUOTE, 1);
	for credits in [
		vec![(acct(1), QUOTE, 5), (acct(2), QUOTE, u128::MAX)],
		// Each fits; together they do not.
		vec![(acct(1), QUOTE, u128::MAX), (acct(1), QUOTE, 1)],
	] {
		let returns = Returns {
			credits,
			closed: vec![(acct(1), 0, 1)],
			..run(1, 1)
		};
		assert_eq!(
			refused(&mut h, returns),
			LedgerError::Balance(BalanceError::Overflow)
		);
	}
}

#[test]
fn a_released_withdrawal_is_unsupported() {
	let mut h = two_open();
	let returns = Returns {
		credits: vec![(acct(1), QUOTE, 5)],
		released: vec![9],
		..run(1, 1)
	};
	let before = h.ledger.clone();
	// Alone it is part of the record already applied; in a record, of that record.
	let seq = h.seq;
	assert_eq!(
		h.ledger.receive(&returns),
		Err(LedgerError::Unsupported(seq))
	);
	assert_eq!(h.ledger, before);
	assert_eq!(
		h.try_apply(Input::Returns(returns)),
		Err(LedgerError::Unsupported(seq + 1))
	);
}

#[test]
fn from_run_packs_each_kind_in_order() {
	let credit = |n, amount| Return::Credit {
		account: acct(n),
		asset: QUOTE,
		amount,
	};
	let closed = |market, legs| Return::Closed {
		account: acct(1),
		market,
		legs,
	};
	let packed = Returns::from_run(
		4,
		5,
		6,
		[
			credit(2, 10),
			closed(1, 2),
			Return::Released { withdraw_id: 8 },
			credit(1, 11),
			closed(0, 3),
			credit(2, 12),
			Return::Released { withdraw_id: 7 },
		],
	);
	assert_eq!(
		packed,
		Some(Returns {
			from: 4,
			first: 5,
			last: 6,
			credits: vec![
				(acct(2), QUOTE, 10),
				(acct(1), QUOTE, 11),
				(acct(2), QUOTE, 12)
			],
			closed: vec![(acct(1), 1, 2), (acct(1), 0, 3)],
			released: vec![8, 7],
		})
	);
	assert_eq!(Returns::from_run(4, 5, 6, []), None);
}

#[test]
fn the_watermark_is_part_of_the_state_hash() {
	let mut h = two_open();
	let before = h.ledger.state_hash();
	h.ledger.receive(&run(1, 1)).unwrap();
	assert_ne!(h.ledger.state_hash(), before);
}
