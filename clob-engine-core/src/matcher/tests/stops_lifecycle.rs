//! What disabling a market does to its pending stops.

use super::{
	stops::{open_stop_ids, placed, stop},
	*,
};
use crate::{OrderId, RejectReason, StopKind};

fn rejected(stop_id: OrderId, n: u8, market: MarketId) -> Output {
	Output::StopRejected {
		stop_id,
		account: acct(n),
		market,
		reason: RejectReason::MarketDisabled,
	}
}

fn update(h: &mut Harness, id: MarketId, enabled: bool) -> Applied {
	let config = MarketConfig {
		enabled,
		taker_fee_bps: 30,
		..config()
	};
	h.apply(MatcherInput::MarketUpdated { id, config })
}

#[test]
fn disabling_a_market_rejects_its_pending_stops() {
	let mut h = funded();
	let order = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 45, 1, 1));
	// The outputs come in id order, the returns by account.
	let first = placed(
		&mut h,
		stop(acct(2), Side::Sell, StopKind::Market, 45, 0, 1, 1),
	);
	let second = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2),
	);
	let third = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 54, 54, 1, 3),
	);
	// An update that leaves the market enabled touches nothing.
	assert_eq!(update(&mut h, 0, true), Applied::default());
	assert_eq!(open_stop_ids(&h), [first, second, third]);

	let applied = update(&mut h, 0, false);
	assert_eq!(
		applied.outputs,
		[
			rejected(first, 2, 0),
			rejected(second, 1, 0),
			rejected(third, 1, 0),
		]
	);
	assert_eq!(
		applied.returns,
		[
			credit(acct(1), QUOTE, 560 + 540),
			credit(acct(2), BASE, 100),
			closed(acct(1), 2),
			closed(acct(2), 1),
		]
	);
	assert_eq!(h.matcher.open_stops().count(), 0);
	// The resting order stays, as before, with its lock.
	assert!(h.matcher.order(order).is_some());
	assert_eq!(h.held(acct(1), QUOTE), 450);
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 1);
	// Disabled again: nothing left to reject.
	assert_eq!(update(&mut h, 0, false), Applied::default());
}

#[test]
fn disabling_one_market_leaves_the_others_stops() {
	let mut h = funded();
	h.apply(market_created(1, config()));
	let here = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
	);
	let there = placed(
		&mut h,
		PlaceStop {
			market: 1,
			..stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2)
		},
	);
	let applied = update(&mut h, 1, false);
	assert_eq!(applied.outputs, [rejected(there, 1, 1)]);
	assert_eq!(open_stop_ids(&h), [here]);
	assert_eq!(h.held(acct(1), QUOTE), h.matcher.stop(here).unwrap().locked);
}
