//! The open-order cap counter. The harness compares it with the index after every record.

use super::*;
use scale_codec::Encode;
use std::collections::BTreeSet;

/// Markets 0 and 1 listed; account 1 funded.
fn start() -> Harness {
	let mut h = Harness::listed();
	h.apply(market_created(1, config()));
	h.deposit(acct(1), QUOTE, 100_000);
	h
}

#[test]
fn closing_everything_leaves_no_entry() {
	let mut h = start();
	h.place(limit(acct(1), Side::Buy, 46, 1, 1));
	h.place(PlaceOrder {
		market: 1,
		..limit(acct(1), Side::Buy, 46, 1, 2)
	});
	assert_eq!(h.matcher.rows.open_counts().len(), 2);
	h.cancel_all(cancel_all(acct(1), None));
	assert!(h.matcher.rows.open_counts().is_empty());
}

/// The counter is not in the encoding: a matcher with open orders encodes to its other
/// fields, one by one, and what the rows hold as one collection for all accounts each.
#[test]
fn counter_is_not_encoded() {
	let mut h = start();
	h.place(limit(acct(1), Side::Buy, 46, 1, 1));
	let m = &h.matcher;
	let balances: BTreeMap<_, _> = m.rows.balances().collect();
	let by_account: BTreeSet<_> = m.rows.ids().collect();
	let by_nonce: BTreeMap<_, _> = m.rows.nonces().collect();
	let fields = (
		(m.last_seq, m.last_timestamp, m.mode, m.fee_account),
		(&m.markets, &balances, m.pool.accruals(), &m.orders),
		(&by_account, &by_nonce, &m.applied),
		(&m.stops, &m.stops_by_trigger, &m.triggered),
	);
	assert_eq!(m.encode(), fields.encode());
	assert_eq!(m.size_hint(), fields.size_hint());
}
