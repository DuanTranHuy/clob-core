use super::{
	agents::{agent, approve, revoke, DAY_MS},
	*,
};
use crate::Returns;
use clob_engine_core::Signer;

#[test]
fn an_account_is_known_once_it_holds_any_asset() {
	let mut h = Harness::listed();
	// Neighbours on both sides in the balance map must not count for account 2.
	h.deposit(acct(1), BASE, 5);
	h.deposit(acct(3), QUOTE, 5);
	assert!(h.ledger.has_account(&acct(1)), "base only");
	assert!(h.ledger.has_account(&acct(3)), "quote only");
	assert!(!h.ledger.has_account(&acct(2)));
	assert!(!h.ledger.has_account(&acct(4)));
}

/// Without money, spending a nonce is enough: that nonce window is kept for ever.
#[test]
fn an_account_that_spent_a_nonce_is_known() {
	let mut h = Harness::listed();
	let input = approve(&h, acct(1), agent(7), DAY_MS, 1);
	h.apply(input);
	h.apply(revoke(acct(1), agent(7), 2, Signer::Account));
	assert_eq!(h.ledger.agent_accounts().count(), 0);
	assert!(h.ledger.has_account(&acct(1)));
}

#[test]
fn an_emptied_account_that_signed_before_stays_known() {
	let mut h = Harness::listed();
	h.deposit(acct(1), BASE, 100);
	h.place(limit(acct(1), Side::Sell, 50, 1, 1));
	h.apply(Input::WithdrawRequested {
		id: 0,
		who: acct(1),
		asset: BASE,
		amount: 100,
	});
	h.apply(Input::Returns(Returns {
		from: 1,
		first: 1,
		last: 1,
		credits: vec![(acct(1), BASE, 100)],
		closed: vec![(acct(1), 0, 1)],
		released: vec![0],
	}));
	assert_eq!(h.ledger.payout(0).map(|payout| payout.amount), Some(100));
	assert_eq!(h.ledger.balances().iter().count(), 0);
	assert!(h.ledger.has_account(&acct(1)));
}
