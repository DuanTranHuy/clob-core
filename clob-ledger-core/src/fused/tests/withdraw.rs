//! Withdrawals through both halves: the matcher frees what orders and stops hold within the
//! record of the request, so the answer is always in that record.

use super::{
	stops::{placed, stop},
	*,
};
use crate::Payout;
use clob_engine_core::{CancelOrder, CancelReason, CancelTarget};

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

fn order_cancelled(order_id: u64) -> Output {
	Output::OrderCancelled {
		order_id,
		account: acct(1),
		market: 0,
		remaining_lots: 1,
		reason: CancelReason::Withdraw,
	}
}

impl Harness {
	/// What account `n` has free, and what the matcher holds for it.
	fn money(&self, n: u8, asset: AssetKind) -> (u128, u128) {
		let free = self.fused.ledger().available(&acct(n), asset);
		(free, self.fused.matcher().held(&acct(n), asset))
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
	assert_eq!(h.money(1, QUOTE), (400, 0));
	assert_eq!(
		h.fused.ledger().payout(3),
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
	assert_eq!(outputs[..outputs.len() - 1], [order_cancelled(newer)]);
	assert_eq!(answer(&outputs), (500, 500));
	assert_eq!(h.open_ids(), [older, sell]);
	assert_eq!(h.money(1, QUOTE), (0, 500));
	assert_eq!(h.fused.ledger().open_legs(&acct(1), 0), 2);
	assert_eq!(h.fused.ledger().waiting(1), None);
}

#[test]
fn cancels_stops_to_free_funds() {
	let mut h = Harness::listed();
	h.deposit(acct(1), BASE, 300);
	let old = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 1, 1),
	);
	let new = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Limit, 44, 43, 2, 2),
	);
	assert_eq!(h.money(1, BASE), (0, 300));
	// 200 short: the newest stop frees it, the older one stays.
	let outputs = h.apply(request(1, acct(1), BASE, 200));
	assert_eq!(
		outputs,
		vec![
			Output::StopCancelled {
				stop_id: new,
				account: acct(1),
				market: 0,
				reason: CancelReason::Withdraw,
			},
			Output::WithdrawAnswered {
				id: 1,
				account: acct(1),
				asset: BASE,
				requested: 200,
				paid: 200
			},
		]
	);
	assert_eq!(h.money(1, BASE), (0, 100));
	assert!(h.fused.stop(old).is_some());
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
	assert_eq!(h.fused.ledger().payout(2), None);
}

/// An order that locks the other asset is a reason to ask the matcher, which then finds nothing.
#[test]
fn an_order_on_the_other_side_frees_nothing() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 300);
	h.deposit(acct(1), BASE, 100);
	let sell = h.next_seq();
	h.place(limit(acct(1), Side::Sell, 90, 1, 1));
	let outputs = h.apply(request(1, acct(1), QUOTE, 500));
	assert_eq!((outputs.len(), answer(&outputs)), (1, (500, 300)));
	assert_eq!(h.open_ids(), [sell]);
	assert_eq!(h.fused.ledger().waiting(1), None);
}

#[test]
fn chain_outcomes_settle_or_restore_the_payout() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.apply(request(1, acct(1), QUOTE, 400));
	h.apply(request(2, acct(1), QUOTE, 100));
	h.apply(Input::Withdrawn { id: 1 });
	assert_eq!(h.fused.ledger().payout(1), None);
	h.apply(Input::WithdrawFailed { id: 2 });
	assert_eq!(h.fused.ledger().payout(2), None);
	assert_eq!(h.money(1, QUOTE), (600, 0));
	assert_eq!(
		h.try_apply(Input::Withdrawn { id: 1 }),
		Err(LedgerError::UnknownWithdrawal(1).into())
	);
	assert_eq!(
		h.try_apply(Input::WithdrawFailed { id: 9 }),
		Err(LedgerError::UnknownWithdrawal(9).into())
	);
}

#[test]
fn rejects_a_duplicate_request_id() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.apply(request(1, acct(1), QUOTE, 400));
	assert_eq!(
		h.try_apply(request(1, acct(1), QUOTE, 400)),
		Err(LedgerError::DuplicateWithdrawal(1).into())
	);
}

#[test]
fn chain_inputs_before_any_marker_are_not_counted() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 10_000);
	h.deposit(acct(2), BASE, 1_000);
	h.place(limit(acct(1), Side::Buy, 50, 2, 1));
	h.apply(Input::CancelOrder(CancelOrder {
		account: acct(1),
		market: 0,
		target: CancelTarget::Nonce(1),
		signer: Signer::Account,
	}));
	let outputs = h.apply(request(0, acct(2), BASE, 400));
	assert_eq!(answer(&outputs), (400, 400));
	h.apply(Input::Withdrawn { id: 0 });
	assert_eq!(h.fused.ledger().chain_cursor(), None);
	assert_eq!(h.money(1, QUOTE), (10_000, 0));
	assert_eq!(h.money(2, BASE), (600, 0));
}
