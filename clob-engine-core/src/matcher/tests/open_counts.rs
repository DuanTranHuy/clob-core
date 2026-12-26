//! The open-order cap counter. The harness compares it with the index after every record.

use super::*;
use scale_codec::Encode;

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
	assert_eq!(h.matcher.open_counts.len(), 2);
	h.cancel_all(cancel_all(acct(1), None));
	assert!(h.matcher.open_counts.is_empty());
}

/// The counter is not in the encoding: a matcher with open orders encodes to its other
/// fields, one by one.
#[test]
fn counter_is_not_encoded() {
	let mut h = start();
	h.place(limit(acct(1), Side::Buy, 46, 1, 1));
	let m = &h.matcher;
	let fields = (
		(m.last_seq, m.last_timestamp, m.mode, m.fee_account),
		(&m.markets, &m.pool, &m.orders),
		(&m.by_account, &m.by_nonce, &m.applied),
		(&m.stops, &m.stops_by_trigger, &m.triggered),
	);
	assert_eq!(m.encode(), fields.encode());
}
