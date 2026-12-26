//! `Message::Cancel` and `Message::CancelAll`.

use super::*;
use crate::{input::EngineMode, CancelReason};

const OTHER_BASE: AssetKind = AssetKind::Asset(2);

fn resting_buy() -> (Harness, u64) {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	let id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 50, 2, 7));
	(h, id)
}

/// Markets 0 and 1 listed; accounts 1 and 2 funded with quote and both bases.
fn two_markets() -> Harness {
	let mut h = Harness::listed();
	h.apply(market_created(
		1,
		MarketConfig {
			base: OTHER_BASE,
			..config()
		},
	));
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 1_000_000);
		h.deposit(acct(n), BASE, 100_000);
		h.deposit(acct(n), OTHER_BASE, 100_000);
	}
	h
}

fn place_on(h: &mut Harness, market: MarketId, order: PlaceOrder) -> u64 {
	let id = h.next_seq();
	h.place(PlaceOrder { market, ..order });
	id
}

fn open_ids(h: &Harness) -> Vec<u64> {
	h.matcher.open_orders().map(|o| o.id).collect()
}

fn cancelled_ids(outputs: &[Output]) -> Vec<u64> {
	outputs
		.iter()
		.filter_map(|o| match o {
			Output::OrderCancelled {
				order_id,
				reason: CancelReason::User,
				..
			} => Some(*order_id),
			_ => None,
		})
		.collect()
}

#[test]
fn cancel_by_id_unlocks_funds() {
	let (mut h, id) = resting_buy();
	let outputs = h
		.cancel(cancel_order(acct(1), 0, CancelTarget::Id(id)))
		.outputs;
	assert_eq!(
		outputs,
		vec![Output::OrderCancelled {
			order_id: id,
			account: acct(1),
			market: 0,
			remaining_lots: 2,
			reason: CancelReason::User
		}]
	);
	assert_eq!(
		h.balance(acct(1), QUOTE),
		Balance {
			available: 1_000,
			locked: 0
		}
	);
	assert!(h.matcher.market(0).unwrap().book.is_empty());
}

#[test]
fn cancel_by_nonce() {
	let (mut h, id) = resting_buy();
	let outputs = h
		.cancel(cancel_order(acct(1), 0, CancelTarget::Nonce(7)))
		.outputs;
	assert!(matches!(outputs[0], Output::OrderCancelled { order_id, .. } if order_id == id));
	assert_eq!(h.matcher.open_orders().count(), 0);
}

#[test]
fn rejects_cancels_of_other_accounts_markets_or_closed_orders() {
	let (mut h, id) = resting_buy();
	for cancel in [
		cancel_order(acct(2), 0, CancelTarget::Id(id)),
		cancel_order(acct(1), 1, CancelTarget::Id(id)),
		cancel_order(acct(2), 0, CancelTarget::Nonce(7)),
		cancel_order(acct(1), 0, CancelTarget::Id(id + 1)),
	] {
		assert_eq!(h.matcher.cancel_target(&cancel), None);
		let applied = h.cancel(cancel);
		assert_eq!(
			applied.outputs,
			vec![Output::CancelRejected {
				account: cancel.account,
				target: cancel.target,
				reason: None,
			}]
		);
		assert_eq!(applied.returns, []);
	}
	assert_eq!(h.matcher.open_orders().count(), 1);
	h.cancel(cancel_order(acct(1), 0, CancelTarget::Id(id)));
	assert!(matches!(
		h.cancel(cancel_order(acct(1), 0, CancelTarget::Id(id)))
			.outputs[0],
		Output::CancelRejected { .. }
	));
}

#[test]
fn cancels_work_while_draining() {
	let (mut h, id) = resting_buy();
	h.apply(MatcherInput::ModeChanged {
		mode: EngineMode::Draining,
	});
	assert!(matches!(
		h.cancel(cancel_order(acct(1), 0, CancelTarget::Id(id)))
			.outputs[0],
		Output::OrderCancelled { .. }
	));
}

#[test]
fn cancel_all_one_market() {
	let mut h = two_markets();
	let a = place_on(&mut h, 0, limit(acct(1), Side::Buy, 50, 1, 1));
	let b = place_on(&mut h, 0, limit(acct(1), Side::Sell, 52, 1, 2));
	let other = place_on(&mut h, 1, limit(acct(1), Side::Buy, 50, 1, 3));
	let theirs = place_on(&mut h, 0, limit(acct(2), Side::Buy, 49, 1, 1));
	let outputs = h.cancel_all(cancel_all(acct(1), Some(0))).outputs;
	assert_eq!(cancelled_ids(&outputs), vec![a, b]);
	assert_eq!(
		outputs.last(),
		Some(&Output::CancelledAll {
			account: acct(1),
			market: Some(0),
			count: 2
		})
	);
	assert_eq!(outputs.len(), 3);
	assert_eq!(open_ids(&h), vec![other, theirs]);
}

#[test]
fn cancel_all_every_market() {
	let mut h = two_markets();
	let a = place_on(&mut h, 0, limit(acct(1), Side::Buy, 50, 1, 1));
	let b = place_on(&mut h, 1, limit(acct(1), Side::Buy, 50, 1, 2));
	let c = place_on(&mut h, 0, limit(acct(1), Side::Sell, 52, 1, 3));
	let theirs = place_on(&mut h, 1, limit(acct(2), Side::Buy, 49, 1, 1));
	let outputs = h.cancel_all(cancel_all(acct(1), None)).outputs;
	assert_eq!(cancelled_ids(&outputs), vec![a, b, c]);
	assert_eq!(
		outputs.last(),
		Some(&Output::CancelledAll {
			account: acct(1),
			market: None,
			count: 3
		})
	);
	assert_eq!(open_ids(&h), vec![theirs]);
}

#[test]
fn cancel_all_empty_scope_count_zero() {
	let mut h = two_markets();
	place_on(&mut h, 1, limit(acct(1), Side::Buy, 50, 1, 1));
	let outputs = h.cancel_all(cancel_all(acct(1), Some(0))).outputs;
	assert_eq!(
		outputs,
		vec![Output::CancelledAll {
			account: acct(1),
			market: Some(0),
			count: 0
		}]
	);
	assert_eq!(h.matcher.open_orders().count(), 1);
}

#[test]
fn cancel_all_releases_locks() {
	let mut h = two_markets();
	place_on(&mut h, 0, limit(acct(1), Side::Buy, 50, 3, 1));
	place_on(&mut h, 1, limit(acct(1), Side::Sell, 52, 2, 2));
	h.cancel_all(cancel_all(acct(1), None));
	for (asset, total) in [(QUOTE, 1_000_000), (BASE, 100_000), (OTHER_BASE, 100_000)] {
		assert_eq!(
			h.balance(acct(1), asset),
			Balance {
				available: total,
				locked: 0
			}
		);
	}
}

#[test]
fn cancel_all_allowed_when_draining_and_frozen() {
	let mut h = two_markets();
	place_on(&mut h, 0, limit(acct(1), Side::Buy, 50, 1, 1));
	place_on(&mut h, 0, limit(acct(1), Side::Buy, 49, 1, 2));
	h.apply(MatcherInput::ModeChanged {
		mode: EngineMode::Draining,
	});
	let outputs = h.cancel_all(cancel_all(acct(1), Some(0))).outputs;
	assert_eq!(cancelled_ids(&outputs).len(), 2);
	assert!(matches!(
		outputs.last(),
		Some(Output::CancelledAll { count: 2, .. })
	));
	h.apply(MatcherInput::ModeChanged {
		mode: EngineMode::Frozen,
	});
	assert_eq!(
		h.cancel_all(cancel_all(acct(1), None)).outputs,
		vec![Output::CancelledAll {
			account: acct(1),
			market: None,
			count: 0
		}]
	);
}

#[test]
fn cancel_target_names_the_order_by_id_or_nonce() {
	let (h, id) = resting_buy();
	for target in [CancelTarget::Id(id), CancelTarget::Nonce(7)] {
		let cancel = cancel_order(acct(1), 0, target);
		assert_eq!(h.matcher.cancel_target(&cancel), Some(id));
	}
	// The ledger checked the signer; the matcher does not look at it.
	let by_agent = CancelOrder {
		signer: Signer::Agent([9; 32]),
		..cancel_order(acct(1), 0, CancelTarget::Id(id))
	};
	assert_eq!(h.matcher.cancel_target(&by_agent), Some(id));
}

#[test]
fn cancel_unlocks_and_sweeps() {
	let (mut h, id) = resting_buy();
	// One of the two lots trades first, so only the lock of the other is left.
	h.deposit(acct(2), BASE, 100);
	h.place(limit(acct(2), Side::Sell, 50, 1, 1));
	let applied = h.cancel(cancel_order(acct(1), 0, CancelTarget::Id(id)));
	assert_eq!(
		applied.returns,
		[credit(acct(1), QUOTE, 500), closed(acct(1), 1)]
	);
}

#[test]
fn cancel_all_closes_every_leg_in_scope() {
	let mut h = two_markets();
	place_on(&mut h, 0, limit(acct(1), Side::Buy, 50, 1, 1));
	place_on(&mut h, 0, limit(acct(1), Side::Buy, 49, 1, 2));
	place_on(&mut h, 0, limit(acct(1), Side::Sell, 52, 1, 3));
	place_on(&mut h, 1, limit(acct(1), Side::Buy, 50, 2, 4));
	place_on(&mut h, 0, limit(acct(2), Side::Buy, 48, 1, 1));
	let mut one_market = h.clone();
	// The locks of one asset come back as one credit, whatever market they were in.
	assert_eq!(
		h.cancel_all(cancel_all(acct(1), None)).returns,
		[
			credit(acct(1), QUOTE, 500 + 490 + 1_000),
			credit(acct(1), BASE, 100),
			closed(acct(1), 3),
			Return::Closed {
				account: acct(1),
				market: 1,
				legs: 1,
			},
		]
	);
	assert_eq!(
		one_market.cancel_all(cancel_all(acct(1), Some(0))).returns,
		[
			credit(acct(1), QUOTE, 500 + 490),
			credit(acct(1), BASE, 100),
			closed(acct(1), 3),
		]
	);
	assert_eq!(one_market.held(acct(1), QUOTE), 1_000);
}
