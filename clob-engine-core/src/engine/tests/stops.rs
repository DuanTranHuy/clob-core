//! Stop orders: placement checks, what they lock, and the cap. Cancelling is in
//! `stops_cancel`; the lifecycle paths (emergency withdraw, unfreeze, a disabled market, the
//! snapshot) are in `stops_lifecycle`.

use super::*;
use crate::{
	base_units, quote_units, Amend, ApproveAgent, Balance, CancelOrder, CancelTarget, OrderId,
	PlaceStop, RejectReason, Stop, StopKind,
};

/// A stop on market 0 that never expires.
pub(super) fn stop(
	account: AccountId,
	side: Side,
	kind: StopKind,
	trigger_ticks: u64,
	price_ticks: u64,
	qty_lots: u64,
	nonce: u64,
) -> PlaceStop {
	PlaceStop {
		account,
		market: 0,
		side,
		kind,
		trigger_ticks,
		price_ticks,
		qty_lots,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	}
}

/// Market 0 at reference price 50; accounts 1 and 2 hold base and quote.
pub(super) fn funded() -> Harness {
	let mut h = Harness::listed();
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 1_000_000);
		h.deposit(acct(n), BASE, 100_000);
	}
	h
}

/// Places `stop` and returns its id. Panics unless it was placed.
pub(super) fn placed(h: &mut Harness, stop: PlaceStop) -> OrderId {
	let id = h.next_seq();
	let outputs = h.apply(Input::PlaceStop(stop));
	assert!(
		matches!(outputs.as_slice(), [Output::StopPlaced { stop }] if stop.id == id),
		"{outputs:?}"
	);
	id
}

/// Moves a pending stop to the triggered queue, as Task 9's trigger pass will.
pub(super) fn queue(h: &mut Harness, id: OrderId) {
	let stop = h.engine.stops[&id];
	let key = (stop.market, stop.side, stop.trigger_ticks, id);
	assert!(h.engine.stops_by_trigger.remove(&key).is_some());
	h.engine.triggered.push_back(id);
}

fn reject_reason(outputs: &[Output]) -> Option<RejectReason> {
	match outputs {
		[Output::OrderRejected { reason, .. }] => Some(*reason),
		_ => None,
	}
}

pub(super) fn cancel(account: AccountId, market: u32, target: CancelTarget) -> Input {
	Input::CancelOrder(CancelOrder {
		account,
		market,
		target,
		signer: Signer::Account,
	})
}

pub(super) fn locked(h: &Harness, n: u8, asset: AssetKind) -> u128 {
	h.engine.balance(&acct(n), asset).locked
}

#[test]
fn stop_limit_buy_locks_quote_at_limit() {
	let mut h = funded();
	let id = h.next_seq();
	let outputs = h.apply(Input::PlaceStop(stop(
		acct(1),
		Side::Buy,
		StopKind::Limit,
		55,
		56,
		2,
		7,
	)));
	let lock = quote_units(&config(), 56, 2).unwrap();
	let expected = Stop {
		id,
		account: acct(1),
		market: 0,
		side: Side::Buy,
		kind: StopKind::Limit,
		trigger_ticks: 55,
		price_ticks: 56,
		qty_lots: 2,
		nonce: 7,
		locked: lock,
	};
	assert_eq!(outputs, vec![Output::StopPlaced { stop: expected }]);
	assert_eq!(h.engine.stop(id), Some(&expected));
	assert_eq!(
		h.engine.balance(&acct(1), QUOTE),
		Balance {
			available: 1_000_000 - lock,
			locked: lock
		}
	);
	assert_eq!(locked(&h, 1, BASE), 0);
	// A pending stop is not an order and not on the book.
	assert_eq!(h.engine.open_orders().count(), 0);
	assert!(h.engine.market(0).unwrap().book.is_empty());
	assert_eq!(h.engine.open_stops().count(), 1);
	assert!(h.engine.triggered.is_empty());
}

#[test]
fn stop_market_buy_locks_at_band_max_of_trigger() {
	let mut h = funded();
	let max_buy = config().band_bounds(60).0.unwrap();
	assert_eq!(max_buy, 66);
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Market, 60, 0, 3, 1),
	);
	let lock = quote_units(&config(), max_buy, 3).unwrap();
	assert_eq!(h.engine.stop(id).unwrap().locked, lock);
	assert_eq!(h.engine.stop(id).unwrap().price_ticks, 0);
	assert_eq!(locked(&h, 1, QUOTE), lock);
}

#[test]
fn stop_market_buy_without_band_rejects_invalid() {
	let mut h = funded();
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			band_up_bps: 0,
			..config()
		},
	});
	let buy = stop(acct(1), Side::Buy, StopKind::Market, 60, 0, 1, 1);
	let outputs = h.apply(Input::PlaceStop(buy));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::InvalidOrder));
	assert_eq!(locked(&h, 1, QUOTE), 0);
	assert_eq!(h.engine.open_stops().count(), 0);
	// The nonce is spent, as for a rejected order.
	let outputs = h.apply(Input::PlaceStop(buy));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::NonceReused));
	// A stop-limit buy and a stop-market sell need no upper band.
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 60, 61, 1, 2),
	);
	placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 40, 0, 1, 3),
	);
}

#[test]
fn stop_market_sell_without_band_rejects_invalid() {
	let mut h = funded();
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			band_down_bps: 0,
			..config()
		},
	});
	// Without a lower band nothing bounds the price it would sell down to when it runs.
	let sell = stop(acct(1), Side::Sell, StopKind::Market, 40, 0, 1, 1);
	let outputs = h.apply(Input::PlaceStop(sell));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::InvalidOrder));
	assert_eq!(locked(&h, 1, BASE), 0);
	assert_eq!(h.engine.open_stops().count(), 0);
	// The nonce is spent, as for a rejected order.
	let outputs = h.apply(Input::PlaceStop(sell));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::NonceReused));
	// A stop-limit sell and a stop-market buy need no lower band.
	placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Limit, 40, 39, 1, 2),
	);
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Market, 60, 0, 1, 3),
	);
}

#[test]
fn stop_sell_locks_base() {
	let mut h = funded();
	let limit_id = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Limit, 45, 44, 2, 1),
	);
	let market_id = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 3, 2),
	);
	assert_eq!(
		h.engine.stop(limit_id).unwrap().locked,
		base_units(&config(), 2).unwrap()
	);
	assert_eq!(
		h.engine.stop(market_id).unwrap().locked,
		base_units(&config(), 3).unwrap()
	);
	assert_eq!(locked(&h, 1, BASE), base_units(&config(), 5).unwrap());
	assert_eq!(locked(&h, 1, QUOTE), 0);
}

#[test]
fn stop_that_would_trigger_now_rejects() {
	let mut h = funded();
	assert_eq!(h.engine.market(0).unwrap().reference_price_ticks, 50);
	let already = [
		stop(acct(1), Side::Buy, StopKind::Limit, 50, 51, 1, 1),
		stop(acct(1), Side::Buy, StopKind::Market, 49, 0, 1, 2),
		stop(acct(1), Side::Sell, StopKind::Limit, 50, 49, 1, 3),
		stop(acct(1), Side::Sell, StopKind::Market, 51, 0, 1, 4),
	];
	for stop in already {
		let outputs = h.apply(Input::PlaceStop(stop));
		assert_eq!(
			outputs,
			vec![Output::OrderRejected {
				account: acct(1),
				nonce: stop.nonce,
				reason: RejectReason::StopWouldTrigger
			}]
		);
	}
	assert_eq!(h.engine.open_stops().count(), 0);
	assert_eq!((locked(&h, 1, QUOTE), locked(&h, 1, BASE)), (0, 0));
	// One tick past the reference is pending.
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 51, 51, 1, 5),
	);
	placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Limit, 49, 49, 1, 6),
	);
}

#[test]
fn stop_shape_is_checked() {
	let mut h = funded();
	let malformed = [
		// No quantity, no trigger, a stop-limit without a price, a stop-market with one.
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 0, 1),
		stop(acct(1), Side::Buy, StopKind::Limit, 0, 56, 1, 2),
		stop(acct(1), Side::Sell, StopKind::Limit, 45, 0, 1, 3),
		stop(acct(1), Side::Sell, StopKind::Market, 45, 44, 1, 4),
	];
	for stop in malformed {
		let outputs = h.apply(Input::PlaceStop(stop));
		assert_eq!(
			reject_reason(&outputs),
			Some(RejectReason::InvalidOrder),
			"{stop:?}"
		);
	}
	assert_eq!(h.engine.open_stops().count(), 0);
}

#[test]
fn stop_runs_the_shared_checks() {
	let mut h = funded();
	let good = stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 1);
	let expired = PlaceStop {
		expiry: h.now,
		..good
	};
	let outputs = h.apply(Input::PlaceStop(expired));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::Expired));
	let elsewhere = PlaceStop {
		market: 9,
		nonce: 2,
		..good
	};
	let outputs = h.apply(Input::PlaceStop(elsewhere));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::UnknownMarket));
	// More than the account holds.
	let huge = stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1_000_000, 3);
	let outputs = h.apply(Input::PlaceStop(huge));
	assert_eq!(
		reject_reason(&outputs),
		Some(RejectReason::InsufficientBalance)
	);
	let overflowing = stop(
		acct(1),
		Side::Buy,
		StopKind::Limit,
		55,
		u64::MAX,
		u64::MAX,
		4,
	);
	let outputs = h.apply(Input::PlaceStop(overflowing));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::Overflow));
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	let outputs = h.apply(Input::PlaceStop(PlaceStop { nonce: 5, ..good }));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::NotActive));
	assert_eq!(h.engine.open_stops().count(), 0);
	assert_eq!(locked(&h, 1, QUOTE), 0);
}

#[test]
fn stop_and_order_share_ids_and_nonces() {
	let mut h = funded();
	let order_id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 45, 1, 1));
	let stop_id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2),
	);
	assert_eq!(stop_id, order_id + 1);
	assert!(h.engine.order(stop_id).is_none() && h.engine.stop(order_id).is_none());
	// A stop's nonce comes from the account's one window.
	let outputs = h.apply(Input::PlaceStop(stop(
		acct(1),
		Side::Buy,
		StopKind::Limit,
		55,
		56,
		1,
		1,
	)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::NonceReused));
	let outputs = h.place(limit(acct(1), Side::Buy, 45, 1, 2));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::NonceReused));
}

#[test]
fn stop_counts_toward_cap() {
	let mut h = funded();
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			max_open_orders: 2,
			..config()
		},
	});
	h.place(limit(acct(1), Side::Buy, 45, 1, 1));
	let stop_id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2),
	);
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 2);
	let before = h.engine.balance(&acct(1), QUOTE);
	let outputs = h.apply(Input::PlaceStop(stop(
		acct(1),
		Side::Sell,
		StopKind::Market,
		45,
		0,
		1,
		3,
	)));
	assert_eq!(
		reject_reason(&outputs),
		Some(RejectReason::TooManyOpenOrders)
	);
	// A pending stop also takes a slot from resting orders.
	let outputs = h.place(limit(acct(1), Side::Buy, 46, 1, 4));
	assert_eq!(
		reject_reason(&outputs),
		Some(RejectReason::TooManyOpenOrders)
	);
	assert_eq!(h.engine.balance(&acct(1), QUOTE), before);
	// A queued stop still holds its slot.
	queue(&mut h, stop_id);
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 2);
	// Another account has its own count, and a cancelled stop frees the slot.
	assert_eq!(h.engine.open_order_count(&acct(2), 0), 0);
	h.apply(cancel(acct(1), 0, CancelTarget::Id(stop_id)));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 1);
	placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 1, 5),
	);
}

#[test]
fn agent_signed_stop_needs_grant() {
	let mut h = funded();
	let agent = [7u8; 32];
	let by_agent = |nonce| PlaceStop {
		signer: Signer::Agent(agent),
		..stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, nonce)
	};
	let outputs = h.apply(Input::PlaceStop(by_agent(1)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::UnknownAgent));
	h.apply(Input::ApproveAgent(ApproveAgent {
		account: acct(1),
		key_type: 1,
		agent_id: agent,
		expiry: h.now + 10,
		nonce: 2,
		agent_key: [7; 65],
	}));
	// The refused stop spent nothing, so its nonce still works.
	let id = placed(&mut h, by_agent(1));
	// The agent may cancel it, and an expired grant may do neither.
	let by_agent_cancel = Input::CancelOrder(CancelOrder {
		account: acct(1),
		market: 0,
		target: CancelTarget::Id(id),
		signer: Signer::Agent(agent),
	});
	let outputs = h.apply(by_agent_cancel.clone());
	assert!(matches!(outputs.as_slice(), [Output::StopCancelled { .. }]));
	let id = placed(&mut h, by_agent(3));
	h.now += 10;
	let outputs = h.apply(Input::PlaceStop(by_agent(4)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::AgentExpired));
	let outputs = h.apply(Input::CancelOrder(CancelOrder {
		account: acct(1),
		market: 0,
		target: CancelTarget::Id(id),
		signer: Signer::Agent(agent),
	}));
	assert!(matches!(
		outputs.as_slice(),
		[Output::CancelRejected {
			reason: Some(RejectReason::AgentExpired),
			..
		}]
	));
	assert!(h.engine.stop(id).is_some());
}

#[test]
fn amend_does_not_find_a_stop() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 2, 1),
	);
	let before = *h.engine.stop(id).unwrap();
	let outputs = h.apply(Input::Amend(Amend {
		account: acct(1),
		market: 0,
		order_nonce: 1,
		price_ticks: 54,
		qty_lots: 1,
		nonce: 2,
		expiry: u64::MAX,
		signer: Signer::Account,
	}));
	assert!(matches!(
		outputs.as_slice(),
		[Output::AmendRejected {
			reason: RejectReason::UnknownOrder,
			..
		}]
	));
	assert_eq!(h.engine.stop(id), Some(&before));
}

#[test]
fn pending_stops_do_not_trade() {
	// Task 9 triggers stops. Until a stop triggers, a crossing order passes it by.
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 51, 52, 1, 1),
	);
	let outputs = h.place(limit(acct(2), Side::Sell, 45, 1, 1));
	assert!(
		matches!(
			outputs.as_slice(),
			[Output::OrderAccepted { .. }, Output::OrderRested { .. }]
		),
		"{outputs:?}"
	);
	assert!(h.engine.stop(id).is_some());
}
