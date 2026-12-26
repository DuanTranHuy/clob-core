use super::*;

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
