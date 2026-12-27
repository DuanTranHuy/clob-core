//! What a matcher group sends back: credits and finished legs under the group's watermark.

use super::*;
use crate::{ledger::returns::is_in_order, LedgerConfig, Returns, Routes};
use clob_engine_core::{BalanceError, Return};
use proptest::{collection::vec, prelude::*, sample::subsequence};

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
	assert_eq!(h.ledger.rows.legs().count(), 0, "no zero is stored");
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
		],
	);
	assert_eq!(
		packed,
		Ok(Some(Returns {
			from: 4,
			first: 5,
			last: 6,
			credits: vec![
				(acct(2), QUOTE, 10),
				(acct(1), QUOTE, 11),
				(acct(2), QUOTE, 12)
			],
			closed: vec![(acct(1), 1, 2), (acct(1), 0, 3)],
			released: vec![8],
		}))
	);
	assert_eq!(Returns::from_run(4, 5, 6, []), Ok(None));
}

#[test]
fn from_run_refuses_a_second_released() {
	let run = [8, 7].map(|withdraw_id| Return::Released { withdraw_id });
	assert_eq!(
		Returns::from_run(4, 5, 6, run),
		Err(LedgerError::TooManyReleased {
			from: 4,
			released: 2
		})
	);
}

#[test]
fn the_watermark_is_part_of_the_state_hash() {
	let mut h = two_open();
	let before = h.ledger.state_hash();
	h.ledger.receive(&run(1, 1)).unwrap();
	assert_ne!(h.ledger.state_hash(), before);
}

/// Account 1 has two legs open in market 0 and one in market 1, and 5 quote free; account 2 has
/// one leg open in market 0.
fn legs_in_two_markets() -> Ledger {
	let mut h = two_open();
	h.list(1);
	h.deposit(acct(1), QUOTE, 505);
	h.deposit(acct(2), QUOTE, 500);
	h.place(PlaceOrder {
		market: 1,
		..limit(acct(1), Side::Buy, 50, 1, 3)
	});
	h.place(limit(acct(2), Side::Buy, 50, 1, 1));
	h.ledger
}

/// Gives the returns of record `seq` of group 1 to two copies of `ledger`, directly and as a run
/// of one record, and gives the answer if both gave the same and are left the same.
fn received(ledger: &Ledger, seq: Seq, returns: &[Return]) -> Result<Step, LedgerError> {
	let (mut direct, mut packed) = (ledger.clone(), ledger.clone());
	let answer = direct.receive_record(1, seq, returns);
	let expected = Returns::from_run(1, seq, seq, returns.iter().copied())
		.and_then(|run| run.map_or(Ok(Step::default()), |run| packed.receive(&run)));
	assert_eq!(answer, expected, "{returns:?}");
	assert_eq!(direct, packed, "{returns:?}");
	direct.rows.assert_tidy();
	if answer.is_err() {
		assert_eq!(direct, *ledger, "an error changes nothing");
	}
	answer
}

fn credit(n: u8, asset: AssetKind, amount: u128) -> Return {
	Return::Credit {
		account: acct(n),
		asset,
		amount,
	}
}

fn closed(n: u8, market: MarketId, legs: u32) -> Return {
	Return::Closed {
		account: acct(n),
		market,
		legs,
	}
}

const RELEASED: Return = Return::Released { withdraw_id: 7 };

#[test]
fn the_returns_of_one_record_apply_like_a_run() {
	let ledger = legs_in_two_markets();
	let overflow = LedgerError::Balance(BalanceError::Overflow);
	let too_many = LedgerError::TooManyClosed {
		account: acct(1),
		market: 0,
		open: 2,
		closed: 3,
	};
	// QUOTE sorts before BASE. Everything a matcher sends for one record is in order.
	let whole = [
		credit(1, QUOTE, 10),
		credit(1, BASE, 20),
		credit(2, QUOTE, 0),
		closed(1, 0, 2),
		closed(1, 1, 1),
		closed(2, 0, 0),
		RELEASED,
	];
	for (returns, answer) in [
		(&whole[..], Ok(Step::default())),
		(&[], Ok(Step::default())),
		(&[RELEASED], Ok(Step::default())),
		(
			&[credit(1, BASE, 1), credit(2, QUOTE, u128::MAX)],
			Ok(Step::default()),
		),
		(
			&[credit(1, QUOTE, u128::MAX), closed(1, 0, 3)],
			Err(overflow.clone()),
		),
		(&[credit(1, QUOTE, 1), closed(1, 0, 3)], Err(too_many)),
	] {
		assert!(is_in_order(returns), "{returns:?}");
		assert_eq!(received(&ledger, 1, returns), answer, "{returns:?}");
	}
	let mut after = ledger.clone();
	after.receive_record(1, 1, &whole).unwrap();
	assert_eq!(after.available(&acct(1), QUOTE), 15);
	assert_eq!(after.available(&acct(1), BASE), 20);
	assert_eq!(after.open_legs(&acct(1), 0), 0);
	assert_eq!(after.open_legs(&acct(2), 0), 1);
	assert_eq!(after.applied(1), 1);
	// Nothing returned is nothing to apply, not even the watermark.
	after.receive_record(1, 2, &[]).unwrap();
	assert_eq!(after.applied(1), 1);
	let stale = received(&after, 1, &[credit(1, QUOTE, u128::MAX)]);
	assert!(
		matches!(stale, Err(LedgerError::StaleReturns { .. })),
		"{stale:?}"
	);
}

/// An error in the last entry takes back all the ones before it: a balance and a count that were
/// stored, ones that were not, and zeros.
#[test]
fn a_late_error_leaves_no_trace_of_the_entries_before_it() {
	let mut ledger = legs_in_two_markets();
	ledger
		.rows
		.change(&acct(3), |row| row.credit(BASE, u128::MAX))
		.expect("fits");
	// Stored: 5 quote of account 1. Not stored: its base, and any balance of account 2.
	let credits = [
		credit(1, QUOTE, 10),
		credit(1, BASE, 20),
		credit(2, QUOTE, 0),
		credit(2, BASE, 30),
	];
	assert_eq!(ledger.available(&acct(1), QUOTE), 5);
	assert_eq!(ledger.available(&acct(1), BASE), 0);
	let overflow = LedgerError::Balance(BalanceError::Overflow);
	let too_many = LedgerError::TooManyClosed {
		account: acct(3),
		market: 0,
		open: 0,
		closed: 1,
	};
	// One of two legs closes, the only one, none of one, and none of none.
	let legs = [
		closed(1, 0, 1),
		closed(1, 1, 1),
		closed(2, 0, 0),
		closed(2, 1, 0),
	];
	let late_credit = [&credits[..], &[credit(3, BASE, 1)]].concat();
	let late_closed = [&credits[..], &legs, &[closed(3, 0, 1)]].concat();
	let hash = ledger.state_hash();
	for (returns, error) in [(late_credit, overflow), (late_closed, too_many)] {
		assert!(is_in_order(&returns), "{returns:?}");
		let mut after = ledger.clone();
		assert_eq!(after.receive_record(1, 1, &returns), Err(error));
		assert_eq!(after, ledger, "{returns:?}");
		assert_eq!(after.state_hash(), hash, "{returns:?}");
	}
}

/// Entries that repeat a key add up, which only the packed run sees.
#[test]
fn returns_out_of_order_are_not_taken_directly() {
	let ledger = legs_in_two_markets();
	for (returns, ok) in [
		// Each fits; together they do not.
		(&[credit(1, BASE, u128::MAX), credit(1, BASE, 1)][..], false),
		(&[closed(1, 0, 2), closed(1, 0, 1)], false),
		(&[closed(1, 0, 1), closed(1, 0, 1)], true),
		(&[credit(1, BASE, 1), credit(1, QUOTE, 1)], true),
		(&[closed(1, 1, 1), closed(1, 0, 1)], true),
		(&[closed(1, 0, 1), credit(1, QUOTE, 1)], true),
		(&[RELEASED, credit(1, QUOTE, 1)], true),
		(&[RELEASED, closed(1, 0, 1)], true),
		(&[RELEASED, RELEASED], false),
	] {
		assert!(!is_in_order(returns), "{returns:?}");
		assert_eq!(received(&ledger, 1, returns).is_ok(), ok, "{returns:?}");
	}
}

/// The answer to a released request, paid or sent on to the next group, is the same too.
#[test]
fn a_released_request_is_answered_like_in_a_run() {
	for other_groups in [false, true] {
		let mut h = two_open();
		if other_groups {
			h.list(1);
			h.deposit(acct(1), QUOTE, 500);
			h.place(PlaceOrder {
				market: 1,
				..limit(acct(1), Side::Buy, 50, 1, 3)
			});
			h.ledger = h.ledger.clone().with_config(LedgerConfig {
				routes: Routes::by_market([(1, 2)].into(), 1),
				..LedgerConfig::default()
			});
		}
		h.apply(Input::WithdrawRequested {
			id: 7,
			who: acct(1),
			asset: QUOTE,
			amount: 900,
		});
		let returns = [credit(1, QUOTE, 500), closed(1, 0, 1), RELEASED];
		assert!(is_in_order(&returns));
		let step = received(&h.ledger, 1, &returns).unwrap();
		assert_eq!(step.messages.len(), usize::from(other_groups));
		assert_eq!(step.outputs.len(), usize::from(!other_groups));
	}
}

/// One entry, over keys and amounts few enough to repeat, to fit, and not to fit.
fn any_return() -> impl Strategy<Value = Return> {
	let amount = prop_oneof![Just(0), 1..10u128, Just(u128::MAX - 5), Just(u128::MAX)];
	prop_oneof![
		4 => (1..4u8, prop::bool::ANY, amount)
			.prop_map(|(n, base, amount)| credit(n, if base { BASE } else { QUOTE }, amount)),
		4 => (1..4u8, 0..2u32, 0..3u32).prop_map(|(n, market, legs)| closed(n, market, legs)),
		1 => Just(RELEASED),
	]
}

/// Entries in the order of a matcher, each key at most once.
fn in_order() -> impl Strategy<Value = Vec<Return>> {
	let keys: Vec<(u8, u32)> = (1..4).flat_map(|n| [(n, 0), (n, 1)]).collect();
	let amount = prop_oneof![6 => 0..10u128, 1 => Just(u128::MAX - 5), 1 => Just(u128::MAX)];
	(
		subsequence(keys.clone(), 0..=6),
		vec(amount, 6),
		subsequence(keys, 0..=6),
		vec(prop_oneof![4 => 0..2u32, 1 => 2..4u32], 6),
		prop::bool::ANY,
	)
		.prop_map(|(credits, amounts, legs, counts, released)| {
			let credits = credits
				.into_iter()
				.zip(amounts)
				.map(|((n, asset), amount)| credit(n, [QUOTE, BASE][asset as usize], amount));
			let legs = legs
				.into_iter()
				.zip(counts)
				.map(|((n, market), legs)| closed(n, market, legs));
			credits
				.chain(legs)
				.chain(released.then_some(RELEASED))
				.collect()
		})
}

proptest! {
	#[test]
	fn any_returns_of_one_record_apply_like_a_run(
		mixed in vec(any_return(), 0..6),
		ordered in in_order(),
		seq in 1..3u64,
	) {
		prop_assert!(is_in_order(&ordered));
		let mut ledger = legs_in_two_markets();
		ledger.receive(&run(1, 1)).unwrap();
		let _ = received(&ledger, seq, &mixed);
		let _ = received(&ledger, seq, &ordered);
	}
}
