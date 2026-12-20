use super::*;
use crate::{Balance, CancelReason, Payout};

fn request(id: u64, who: AccountId, asset: AssetKind, amount: u128) -> Input {
	Input::WithdrawRequested {
		id,
		who,
		asset,
		amount,
	}
}

fn answer(outputs: &[Output]) -> (u128, u128) {
	match outputs.last() {
		Some(Output::WithdrawAnswered {
			requested, paid, ..
		}) => (*requested, *paid),
		other => panic!("expected an answer, got {other:?}"),
	}
}

#[test]
fn pays_from_available_and_debits_now() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	let outputs = h.apply(request(3, acct(1), QUOTE, 600));
	assert_eq!(
		outputs,
		vec![Output::WithdrawAnswered {
			id: 3,
			account: acct(1),
			asset: QUOTE,
			requested: 600,
			paid: 600
		}]
	);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).available, 400);
	assert_eq!(
		h.engine.payout(3),
		Some(&Payout {
			who: acct(1),
			asset: QUOTE,
			amount: 600
		})
	);
}

#[test]
fn cancels_newest_orders_locking_the_asset_until_covered() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.deposit(acct(1), BASE, 100);
	let older = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	let newer = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 40, 1, 2));
	let sell = h.next_seq();
	h.place(limit(acct(1), Side::Sell, 90, 1, 3));
	// Available quote is 100; freeing the newest buy (400) covers 500.
	let outputs = h.apply(request(1, acct(1), QUOTE, 500));
	assert_eq!(
		outputs[0],
		Output::OrderCancelled {
			order_id: newer,
			account: acct(1),
			market: 0,
			remaining_lots: 1,
			reason: CancelReason::Withdraw
		}
	);
	assert_eq!(answer(&outputs), (500, 500));
	assert!(h.engine.order(older).is_some());
	assert!(h.engine.order(sell).is_some());
	assert_eq!(
		h.engine.balance(&acct(1), QUOTE),
		Balance {
			available: 0,
			locked: 500
		}
	);
}

#[test]
fn pays_what_it_can_and_zero_only_when_nothing_is_free() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 300);
	assert_eq!(
		answer(&h.apply(request(1, acct(1), QUOTE, 500))),
		(500, 300)
	);
	assert_eq!(answer(&h.apply(request(2, acct(1), QUOTE, 500))), (500, 0));
	assert_eq!(h.engine.payout(2), None);
}

#[test]
fn chain_outcomes_settle_or_restore_the_payout() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.apply(request(1, acct(1), QUOTE, 400));
	h.apply(request(2, acct(1), QUOTE, 100));
	h.apply(Input::Withdrawn { id: 1 });
	assert_eq!(h.engine.payout(1), None);
	h.apply(Input::WithdrawFailed { id: 2 });
	assert_eq!(h.engine.balance(&acct(1), QUOTE).available, 600);
	assert_eq!(
		h.try_apply(Input::Withdrawn { id: 1 }),
		Err(CoreError::UnknownWithdrawal(1))
	);
	assert_eq!(
		h.try_apply(Input::WithdrawFailed { id: 9 }),
		Err(CoreError::UnknownWithdrawal(9))
	);
}

#[test]
fn rejects_a_duplicate_request_id() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.apply(request(1, acct(1), QUOTE, 400));
	assert_eq!(
		h.try_apply(request(1, acct(1), QUOTE, 400)),
		Err(CoreError::DuplicateWithdrawal(1))
	);
}
