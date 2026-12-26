use super::*;
use crate::RejectReason;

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
	assert_eq!(h.engine.balance(&acct(1), BASE).total(), Some(0));
	assert!(h.engine.has_account(&acct(1)));
}

#[test]
fn an_unknown_account_cannot_place_an_order() {
	let mut h = Harness::listed();
	assert!(!h.engine.has_account(&acct(1)));
	for (nonce, order) in [
		limit(acct(1), Side::Buy, 50, 1, 0),
		limit(acct(1), Side::Sell, 50, 1, 0),
		market(acct(1), Side::Buy, 1, 0),
		market(acct(1), Side::Sell, 1, 0),
	]
	.into_iter()
	.enumerate()
	{
		let nonce = nonce as u64;
		assert_eq!(
			h.place(PlaceOrder { nonce, ..order }),
			[Output::OrderRejected {
				account: acct(1),
				nonce,
				reason: RejectReason::InsufficientBalance,
			}]
		);
	}
	// Which is what a caller avoids by asking first: the nonces are now kept.
	assert!(h.engine.has_account(&acct(1)));
}
