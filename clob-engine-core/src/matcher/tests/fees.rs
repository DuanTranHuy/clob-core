//! When accrued fees leave, and to whom.

use super::*;

/// Account 2 sells two lots at 50 to account 1. Each trade pays 1 quote (10 bps of 1_000) and
/// 1 base (20 bps of 200, rounded up). Returns what the taker's record did.
fn trade(h: &mut Harness, nonce: u64) -> Applied {
	h.place(limit(acct(2), Side::Sell, 50, 2, nonce));
	let taker = limit(acct(1), Side::Buy, 50, 2, nonce);
	let funds = h.funds_of(&taker);
	h.send(taker, funds)
}

fn advance_at(h: &mut Harness, timestamp: Timestamp) -> Vec<Return> {
	h.now = timestamp;
	h.apply(MatcherInput::Advance).returns
}

fn accrued(h: &Harness, account: AccountId) -> [u128; 2] {
	[QUOTE, BASE].map(|asset| h.matcher.accrued(&account, asset))
}

#[test]
fn a_fee_interval_is_at_least_one_ms() {
	assert_eq!(FeeInterval::new(0), None);
	assert!(FeeInterval::new(1).is_some());
	assert_eq!(FeeInterval::new(1_000), Some(FeeInterval::default()));
}

#[test]
fn fees_leave_once_per_interval() {
	let mut h = funded();
	trade(&mut h, 1);
	trade(&mut h, 2);
	assert_eq!(advance_at(&mut h, 1_999), []);
	assert_eq!(accrued(&h, FEES), [2, 2]);
	assert_eq!(
		advance_at(&mut h, 2_000),
		[credit(FEES, QUOTE, 2), credit(FEES, BASE, 2)]
	);
	assert_eq!(accrued(&h, FEES), [0, 0]);
	// The rest of the interval pays nothing more, whatever accrues in it.
	assert_eq!(advance_at(&mut h, 2_000), []);
	trade(&mut h, 3);
	assert_eq!(advance_at(&mut h, 2_999), []);
	// Any later interval will do, not only the next one.
	assert_eq!(
		advance_at(&mut h, 9_500),
		[credit(FEES, QUOTE, 1), credit(FEES, BASE, 1)]
	);
	// With nothing accrued there is nothing to pay.
	assert_eq!(advance_at(&mut h, 10_000), []);
}

/// The interval is configuration, and the payout comes after the record's own fills.
#[test]
fn a_record_pays_the_fees_of_its_own_fills() {
	let mut h = funded().with_fee_interval(1);
	let applied = trade(&mut h, 1);
	assert_eq!(
		applied.returns,
		[
			credit(acct(1), BASE, 199),
			credit(acct(2), QUOTE, 999),
			credit(FEES, QUOTE, 1),
			credit(FEES, BASE, 1),
			closed(acct(1), 1),
			closed(acct(2), 1),
		]
	);
	assert_eq!(accrued(&h, FEES), [0, 0]);
}

#[test]
fn fees_follow_the_fee_account_of_the_fill() {
	let mut h = funded();
	let next = acct(102);
	trade(&mut h, 1);
	h.apply(MatcherInput::FeeAccountSet { account: next });
	trade(&mut h, 2);
	trade(&mut h, 3);
	// Even the record that changes the account pays the old ones.
	h.now = 2_000;
	let applied = h.apply(MatcherInput::FeeAccountSet { account: acct(103) });
	assert_eq!(
		applied.returns,
		[
			credit(FEES, QUOTE, 1),
			credit(FEES, BASE, 1),
			credit(next, QUOTE, 2),
			credit(next, BASE, 2),
		]
	);
}

/// A fee account that trades gets its fees and its own proceeds as one credit per asset.
#[test]
fn a_payout_merges_with_the_fee_accounts_own_credit() {
	let mut h = funded().with_fee_interval(1);
	h.apply(MatcherInput::FeeAccountSet { account: acct(1) });
	let applied = trade(&mut h, 1);
	assert_eq!(
		applied.returns,
		[
			credit(acct(1), QUOTE, 1),
			credit(acct(1), BASE, 199 + 1),
			credit(acct(2), QUOTE, 999),
			closed(acct(1), 1),
			closed(acct(2), 1),
		]
	);
}

/// A refused record does not use the payout up: the next one that applies pays.
#[test]
fn a_refused_record_pays_nothing() {
	let mut h = funded();
	trade(&mut h, 1);
	h.now = 2_000;
	let refused = MatcherInput::MarketCreated {
		id: 0,
		config: config(),
		initial_price_ticks: 50,
	};
	assert_eq!(h.try_apply(refused), Err(MatcherError::MarketExists(0)));
	assert_eq!(accrued(&h, FEES), [1, 1]);
	assert_eq!(
		advance_at(&mut h, 2_000),
		[credit(FEES, QUOTE, 1), credit(FEES, BASE, 1)]
	);
}

/// Two matchers whose next payouts differ must not have equal hashes. The interval itself is
/// configuration and stays out.
#[test]
fn state_hash_covers_the_interval_of_the_last_record() {
	let after = |timestamp| {
		let mut h = funded();
		advance_at(&mut h, timestamp);
		h.matcher
	};
	assert_ne!(after(1_999).state_hash(), after(2_000).state_hash());
	let other = after(1_999).with_fee_interval(FeeInterval::new(7).unwrap());
	assert_eq!(after(1_999).state_hash(), other.state_hash());
}
