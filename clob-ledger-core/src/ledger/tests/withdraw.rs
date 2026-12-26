//! Withdrawals: when the ledger answers at once, which group it asks, and what ends the wait.
//! `fused/tests/withdraw.rs` covers them with a matcher that cancels.

use super::{chain::marker, *};
use crate::{LedgerConfig, Outbound, Payout, Returns, Routes, Waiting};
use clob_engine_core::{
	BalanceError, BatchBuilder, BatchLimits, EngineMode, GroupId, Message, Output,
};
use clob_primitives::WithdrawId;
use std::collections::BTreeMap;

/// The groups of markets 0 and 1. The later market has the lower group.
const GROUPS: [GroupId; 2] = [3, 2];

fn request(id: WithdrawId, amount: u128) -> Input {
	Input::WithdrawRequested {
		id,
		who: acct(1),
		asset: QUOTE,
		amount,
	}
}

fn paid(id: WithdrawId, requested: u128, paid: u128) -> Step {
	Step {
		outputs: vec![Output::WithdrawAnswered {
			id,
			account: acct(1),
			asset: QUOTE,
			requested,
			paid,
		}],
		messages: vec![],
	}
}

fn asks(to: GroupId, withdraw_id: WithdrawId, need: u128) -> Step {
	Step {
		outputs: vec![],
		messages: vec![Outbound {
			to,
			message: Message::ReleaseFor {
				withdraw_id,
				account: acct(1),
				asset: QUOTE,
				need,
			},
		}],
	}
}

/// Account 1 has 100 quote free and a buy that holds 500 in each of markets 0 and 1.
fn two_groups() -> Harness {
	let mut h = Harness::listed();
	let map = BTreeMap::from([(0, GROUPS[0]), (1, GROUPS[1])]);
	h.ledger = h.ledger.with_config(LedgerConfig {
		routes: Routes::by_market(map, 9),
		..LedgerConfig::default()
	});
	h.list(1);
	h.deposit(acct(1), QUOTE, 1_100);
	for market in [0, 1] {
		let order = limit(acct(1), Side::Buy, 50, 1, u64::from(market));
		h.place(PlaceOrder { market, ..order });
	}
	h
}

impl Harness {
	/// Group `from` cancelled the account's order in `market`, if one is named, and says it is
	/// done with these requests.
	fn released(&mut self, from: GroupId, market: Option<MarketId>, ids: &[WithdrawId]) -> Step {
		let seq = self.ledger.applied(from) + 1;
		self.apply(Input::Returns(Returns {
			from,
			first: seq,
			last: seq,
			credits: market.map(|_| (acct(1), QUOTE, 500)).into_iter().collect(),
			closed: market.map(|id| (acct(1), id, 1)).into_iter().collect(),
			released: ids.to_vec(),
		}))
	}

	fn free(&self) -> u128 {
		self.ledger.available(&acct(1), QUOTE)
	}
}

#[test]
fn a_covered_request_is_paid_at_once() {
	let mut h = two_groups();
	assert_eq!(h.apply(request(1, 0)), paid(1, 0, 0));
	assert_eq!(h.ledger.payout(1), None);
	assert_eq!(h.apply(request(2, 100)), paid(2, 100, 100));
	assert_eq!(h.free(), 0);
	let payout = Payout {
		who: acct(1),
		asset: QUOTE,
		amount: 100,
	};
	assert_eq!(h.ledger.payout(2), Some(&payout));
	assert_eq!((h.ledger.waiting(1), h.ledger.waiting(2)), (None, None));
}

#[test]
fn a_short_request_waits_and_asks_the_lowest_group_for_the_rest() {
	let mut h = two_groups();
	h.apply(marker(7, 1));
	assert_eq!(h.apply(request(4, 101)), asks(2, 4, 1));
	let waiting = Waiting {
		who: acct(1),
		asset: QUOTE,
		amount: 101,
		block: 7,
		asked: 2,
	};
	assert_eq!(h.ledger.waiting(4), Some(&waiting));
	assert_eq!(h.ledger.payout(4), None);
	assert_eq!(h.free(), 100, "nothing is debited yet");
}

/// Only a market that trades the asset, on either side, can hold some of it.
#[test]
fn without_a_leg_that_may_hold_the_asset_the_answer_comes_at_once() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 100);
	h.deposit(acct(1), BASE, 100);
	// Someone else's order does not count.
	h.deposit(acct(2), QUOTE, 500);
	h.place(limit(acct(2), Side::Buy, 50, 1, 1));
	assert_eq!(h.apply(request(1, 300)), paid(1, 300, 100));
	assert_eq!(h.apply(request(2, 300)), paid(2, 300, 0));
	assert_eq!(h.ledger.payout(2), None);
	// The ledger knows no sides, so a sell counts for quote. Asset 9 is not in market 0.
	h.place(limit(acct(1), Side::Sell, 50, 1, 1));
	let other_asset = Input::WithdrawRequested {
		id: 3,
		who: acct(1),
		asset: AssetKind::Asset(9),
		amount: 5,
	};
	assert_eq!(h.apply(other_asset).messages, []);
	assert_eq!(h.apply(request(4, 300)), asks(1, 4, 300));
}

#[test]
fn an_answer_comes_once_there_is_enough_or_no_group_is_left() {
	// One group frees enough.
	let mut h = two_groups();
	assert_eq!(h.apply(request(1, 600)), asks(2, 1, 500));
	assert_eq!(h.released(2, Some(1), &[1]), paid(1, 600, 600));
	assert_eq!(h.ledger.waiting(1), None);
	assert_eq!(h.ledger.payout(1).map(|payout| payout.amount), Some(600));

	// The next is asked for what is still missing, a deposit in between included.
	let mut h = two_groups();
	assert_eq!(h.apply(request(1, 900)), asks(2, 1, 800));
	h.deposit(acct(1), QUOTE, 50);
	assert_eq!(h.released(2, Some(1), &[1]), asks(3, 1, 250));
	assert_eq!(h.ledger.waiting(1).map(|waiting| waiting.asked), Some(3));
	assert_eq!(h.released(3, Some(0), &[1]), paid(1, 900, 900));
	assert_eq!(h.free(), 250);

	// All of them together do not have it.
	let mut h = two_groups();
	h.apply(request(1, 5_000));
	assert_eq!(h.released(2, Some(1), &[1]), asks(3, 1, 4_400));
	assert_eq!(h.released(3, Some(0), &[1]), paid(1, 5_000, 1_100));
	assert_eq!(h.free(), 0);
}

/// The candidates come from the legs that are open by then.
#[test]
fn a_group_whose_legs_closed_is_not_asked() {
	let mut h = two_groups();
	h.apply(request(1, 5_000));
	assert_eq!(h.released(3, Some(0), &[]), Step::default());
	assert_eq!(h.released(2, Some(1), &[1]), paid(1, 5_000, 1_100));
}

/// A group is asked once, even if the account still has legs there.
#[test]
fn a_group_that_answered_is_not_asked_again() {
	let mut h = two_groups();
	h.apply(request(1, 5_000));
	assert_eq!(h.released(2, None, &[1]), asks(3, 1, 4_900));
	assert_eq!(h.released(3, None, &[1]), paid(1, 5_000, 100));
	assert_eq!(h.ledger.open_legs(&acct(1), 0), 1);
}

/// Both would ask group 3 next, and one record sends a group at most one message.
#[test]
fn a_run_that_releases_two_requests_is_refused() {
	let mut h = two_groups();
	h.apply(request(1, 5_000));
	h.apply(request(2, 5_000));
	let returns = Returns {
		from: 2,
		first: 1,
		last: 2,
		credits: vec![(acct(1), QUOTE, 500)],
		closed: vec![(acct(1), 1, 1)],
		released: vec![1, 2],
	};
	let error = LedgerError::TooManyReleased {
		from: 2,
		released: 2,
	};
	let before = h.ledger.clone();
	assert_eq!(h.ledger.receive(&returns), Err(error.clone()));
	assert_eq!(h.ledger, before);
	assert_eq!(h.try_apply(Input::Returns(returns)), Err(error));
	assert_eq!(h.ledger, before);
	assert!(h.ledger.waiting(1).is_some() && h.ledger.waiting(2).is_some());
	assert_eq!(h.free(), 100);
}

/// A refused run releases nothing, whatever it names.
#[test]
fn a_refused_run_leaves_the_request_waiting() {
	let mut h = two_groups();
	h.apply(request(1, 600));
	let waiting = h.ledger.waiting(1).copied();
	assert!(waiting.is_some());
	let run = |credits, closed| {
		Input::Returns(Returns {
			from: 2,
			first: 1,
			last: 1,
			credits,
			closed,
			released: vec![1],
		})
	};
	let bad_credit = run(vec![(acct(1), QUOTE, u128::MAX)], vec![(acct(1), 1, 1)]);
	let overflow = LedgerError::Balance(BalanceError::Overflow);
	assert_eq!(h.try_apply(bad_credit), Err(overflow));
	let bad_leg = run(vec![(acct(1), QUOTE, 500)], vec![(acct(1), 1, 2)]);
	assert!(matches!(
		h.try_apply(bad_leg),
		Err(LedgerError::TooManyClosed { .. })
	));
	assert_eq!(h.ledger.waiting(1).copied(), waiting);
	assert_eq!(h.free(), 100);
	// The right run, with the same seq, still gets the answer.
	assert_eq!(h.released(2, Some(1), &[1]), paid(1, 600, 600));
}

#[test]
fn a_waiting_request_is_answered_after_withdraw_blocks() {
	let mut h = two_groups();
	// Before any marker a request counts from block 0.
	h.apply(request(8, 5_000));
	h.apply(marker(5, 2));
	h.apply(request(7, 60));
	h.apply(request(6, 70));
	assert_eq!(h.ledger.waiting(8).map(|waiting| waiting.block), Some(0));
	assert_eq!(h.ledger.waiting(6).map(|waiting| waiting.block), Some(5));
	assert_eq!(h.apply(marker(19, 0)), Step::default());
	assert_eq!(h.apply(marker(20, 0)), paid(8, 5_000, 40));
	// 60 of the 100 went to request 7, which was covered at once.
	assert_eq!(h.free(), 0);
	assert_eq!(h.apply(marker(24, 0)), Step::default());
	assert_eq!(h.apply(marker(30, 0)), paid(6, 70, 0));
	assert_eq!((h.ledger.waiting(8), h.ledger.waiting(6)), (None, None));
	assert_eq!(h.ledger.payout(6), None);
}

#[test]
fn requests_that_end_with_one_block_are_answered_in_ascending_id() {
	let mut h = two_groups();
	h.apply(request(9, 150));
	h.apply(request(3, 160));
	let mut expected = paid(3, 160, 100);
	expected.outputs.extend(paid(9, 150, 0).outputs);
	assert_eq!(h.apply(marker(21, 0)), expected);
}

/// A record cannot be split between batches, so it may not answer more than one batch carries,
/// however many requests end with it. The rest follow with the next markers.
#[test]
fn one_block_answers_only_so_many_requests() {
	const REQUESTS: u64 = 260;
	let mut h = Harness::listed();
	for n in 1..=65 {
		h.deposit(acct(n), QUOTE, 501);
		h.place(limit(acct(n), Side::Buy, 50, 1, 1));
	}
	// The group never answers. The accounts take turns, so the ids are not in account order.
	for id in 0..REQUESTS {
		h.apply(Input::WithdrawRequested {
			id,
			who: acct((id % 65) as u8 + 1),
			asset: QUOTE,
			amount: 501,
		});
	}
	assert_eq!(h.ledger.waiting.len(), REQUESTS as usize);
	let limits = BatchLimits {
		max_deltas: 10_000,
		max_withdrawals: 64,
	};
	let mut answered = Vec::new();
	let mut per_block = Vec::new();
	for number in 20..26 {
		let step = h.apply(marker(number, 0));
		assert_eq!(step.messages, []);
		let mut builder = BatchBuilder::new(0, 0, h.seq - 1);
		assert_eq!(builder.observe_leaf(h.seq, [0; 32], &step.outputs), Ok(()));
		assert!(builder.build(limits).is_ok(), "block {number}");
		per_block.push(step.outputs.len());
		answered.extend(step.outputs.iter().map(|output| match output {
			Output::WithdrawAnswered { id, .. } => *id,
			other => panic!("{other:?}"),
		}));
	}
	assert_eq!(per_block, [64, 64, 64, 64, 4, 0]);
	assert!(answered.into_iter().eq(0..REQUESTS));
	assert!(h.ledger.waiting.is_empty());
}

#[test]
fn the_answers_per_block_are_configured() {
	let mut h = two_groups();
	let config = LedgerConfig {
		withdraw_answers: 1,
		..h.ledger.config.clone()
	};
	h.ledger = h.ledger.with_config(config);
	for id in [9, 3] {
		h.apply(request(id, 150));
	}
	assert_eq!(h.apply(marker(20, 0)), paid(3, 150, 100));
	// The other still waits, and its group may still answer it.
	assert!(h.ledger.waiting(9).is_some());
	assert_eq!(h.apply(marker(21, 0)), paid(9, 150, 0));
}

/// A wait that would end after the last block number does not end early.
#[test]
fn a_wait_past_the_last_block_does_not_end() {
	let mut h = two_groups();
	h.apply(marker(u32::MAX - 19, 1));
	h.apply(request(1, 200));
	assert_eq!(h.apply(marker(u32::MAX, 0)), Step::default());
	assert!(h.ledger.waiting(1).is_some());
}

#[test]
fn a_late_released_only_credits() {
	let mut h = two_groups();
	h.apply(request(1, 600));
	assert_eq!(h.apply(marker(20, 1)), paid(1, 600, 100));
	let payout = h.ledger.payout(1).copied();
	assert_eq!(h.released(2, Some(1), &[1]), Step::default());
	assert_eq!(h.free(), 500);
	assert_eq!(h.ledger.open_legs(&acct(1), 1), 0);
	assert_eq!(h.ledger.payout(1).copied(), payout);
	// The same once the payout is over too.
	h.apply(Input::Withdrawn { id: 1 });
	assert_eq!(h.released(2, None, &[1]), Step::default());
	assert_eq!(h.free(), 500);
}

/// The harness checks that each error changes nothing.
#[test]
fn a_waiting_request_is_a_duplicate_and_has_no_outcome() {
	let mut h = two_groups();
	h.apply(request(1, 600));
	assert_eq!(
		h.try_apply(request(1, 50)),
		Err(LedgerError::DuplicateWithdrawal(1))
	);
	// The chain cannot have settled an answer that was never given.
	for outcome in [Input::Withdrawn { id: 1 }, Input::WithdrawFailed { id: 1 }] {
		assert_eq!(h.try_apply(outcome), Err(LedgerError::UnknownWithdrawal(1)));
	}
	assert_eq!(h.released(2, Some(1), &[1]), paid(1, 600, 600));
	assert_eq!(
		h.try_apply(request(1, 50)),
		Err(LedgerError::DuplicateWithdrawal(1))
	);
}

/// The chain rejects only what was answered with zero. The harness checks that a refusal
/// changes nothing.
#[test]
fn a_rejection_is_only_for_a_request_answered_with_zero() {
	let mut h = two_groups();
	h.apply(request(1, 600));
	h.apply(request(2, 60));
	h.apply(request(3, 0));
	let reject = |id| Input::WithdrawRejected { id };
	assert!(h.ledger.waiting(1).is_some() && h.ledger.payout(2).is_some());
	for id in [1, 2] {
		assert_eq!(
			h.try_apply(reject(id)),
			Err(LedgerError::WrongRejection(id))
		);
	}
	// Request 3 got nothing, 2 is settled by then, and nobody sent 4.
	h.apply(Input::Withdrawn { id: 2 });
	for id in [3, 2, 4] {
		let expected = h.ledger_after_a_record();
		assert_eq!(h.apply(reject(id)), Step::default());
		assert_eq!(h.ledger, expected);
	}
}

/// The payout stays open when the credit fails; the harness checks it.
#[test]
fn a_failed_payout_that_overflows_changes_nothing() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 5);
	h.apply(request(1, 5));
	h.deposit(acct(1), QUOTE, u128::MAX);
	assert_eq!(
		h.try_apply(Input::WithdrawFailed { id: 1 }),
		Err(LedgerError::Balance(BalanceError::Overflow))
	);
}

#[test]
fn payouts_and_waiting_requests_are_part_of_the_state_hash() {
	let mut h = two_groups();
	h.apply(request(1, 50));
	h.apply(request(2, 600));
	let hash = h.ledger.state_hash();
	let mut no_payouts = h.ledger.clone();
	no_payouts.payouts.clear();
	let mut none_waiting = h.ledger.clone();
	none_waiting.waiting.clear();
	assert_ne!(no_payouts.state_hash(), hash);
	assert_ne!(none_waiting.state_hash(), hash);
}

/// A [`Fused`](crate::Fused) has no request that waits and no group that lags, so this is only
/// seen here.
#[test]
fn a_new_epoch_forgets_requests_legs_and_watermarks() {
	let mut h = two_groups();
	h.apply(request(1, 50));
	h.apply(request(2, 600));
	h.released(3, None, &[]);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Frozen,
	});
	let step = h.apply(Input::Unfrozen {
		epoch: 1,
		ledger: vec![(acct(1), QUOTE, 700)],
	});
	assert_eq!(step.outputs, [Output::EpochReset { epoch: 1 }]);
	assert_eq!(step.messages, []);
	assert_eq!((h.ledger.payout(1), h.ledger.waiting(2)), (None, None));
	assert_eq!([0, 1].map(|id| h.ledger.open_legs(&acct(1), id)), [0, 0]);
	assert_eq!([2, 3].map(|group| h.ledger.applied(group)), [0, 0]);
	// The first run of a group in the new epoch may have any seq, and the old request has no
	// answer left to give, not even at its block bound.
	assert_eq!(h.released(2, None, &[2]), Step::default());
	assert_eq!(h.apply(marker(30, 2)), Step::default());
	assert_eq!(h.free(), 700);
	// Both ids are free again.
	assert_eq!(h.apply(request(1, 300)), paid(1, 300, 300));
	assert_eq!(h.apply(request(2, 900)), paid(2, 900, 400));
}
