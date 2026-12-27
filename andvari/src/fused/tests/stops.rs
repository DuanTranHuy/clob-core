//! Stops through both halves: the signer, the nonce, the expiry, the mode, and the balance,
//! and what comes back when a stop ends or runs. The files of the same name in
//! `clob-engine-core/src/matcher/tests/` cover what needs the market, with `triggers.rs` and
//! `cascade.rs` for running a stop.

use super::*;
use crate::ApproveAgent;
use clob_engine_core::{CancelOrder, CancelReason, CancelTarget, OrderId};

/// A stop in market 0, signed by the wallet and never expiring.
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

/// One lot for account 1: it locks 560 quote.
fn buy(nonce: u64) -> PlaceStop {
	stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, nonce)
}

/// Market 0 at reference price 50; accounts 1 and 2 hold base and quote.
fn funded() -> Harness {
	let mut h = Harness::listed();
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 1_000_000);
		h.deposit(acct(n), BASE, 100_000);
	}
	h
}

impl Harness {
	fn place_stop(&mut self, stop: PlaceStop) -> Vec<Output> {
		self.apply(Input::PlaceStop(stop))
	}

	/// What account `n` has free, held by the matcher, and as open legs in market 0.
	fn of(&self, n: u8, asset: AssetKind) -> (u128, u128, u32) {
		let ledger = self.fused.ledger();
		(
			ledger.available(&acct(n), asset),
			self.fused.matcher().held(&acct(n), asset),
			ledger.open_legs(&acct(n), 0),
		)
	}

	fn stop_ids(&self) -> Vec<OrderId> {
		let stops = self.fused.open_stops();
		stops.map(|stop| stop.id).collect()
	}
}

/// Places `stop` and returns its id. Panics unless it was placed.
pub(super) fn placed(h: &mut Harness, stop: PlaceStop) -> OrderId {
	let id = h.next_seq();
	let outputs = h.place_stop(stop);
	assert!(
		matches!(outputs.as_slice(), [Output::StopPlaced { stop }] if stop.id == id),
		"{outputs:?}"
	);
	id
}

fn cancel(target: CancelTarget, signer: Signer) -> Input {
	Input::CancelOrder(CancelOrder {
		account: acct(1),
		market: 0,
		target,
		signer,
	})
}

fn stop_cancelled(stop_id: OrderId) -> Output {
	Output::StopCancelled {
		stop_id,
		account: acct(1),
		market: 0,
		reason: CancelReason::User,
	}
}

fn disabled() -> Input {
	Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			enabled: false,
			..config()
		},
	}
}

#[test]
fn an_expired_stop_is_refused_by_the_ledger() {
	let mut h = funded();
	let expired = PlaceStop {
		expiry: h.now,
		..buy(1)
	};
	assert_eq!(
		reject_reason(&h.place_stop(expired)),
		Some(RejectReason::Expired)
	);
	assert_eq!(h.of(1, QUOTE), (1_000_000, 0, 0));
	// Its nonce is spent, so the same stop cannot come back with a later expiry.
	assert_eq!(
		reject_reason(&h.place_stop(buy(1))),
		Some(RejectReason::NonceReused)
	);
	let live = PlaceStop {
		expiry: h.now + 1,
		..buy(2)
	};
	placed(&mut h, live);
}

#[test]
fn stop_runs_the_shared_checks() {
	let mut h = funded();
	let good = buy(1);
	for (stop, reason) in [
		(PlaceStop { market: 9, ..good }, RejectReason::UnknownMarket),
		(
			PlaceStop {
				qty_lots: 0,
				..good
			},
			RejectReason::InvalidOrder,
		),
		// More than the account holds.
		(
			PlaceStop {
				qty_lots: 1_000_000,
				..good
			},
			RejectReason::InsufficientBalance,
		),
		(
			PlaceStop {
				price_ticks: u64::MAX,
				qty_lots: u64::MAX,
				..good
			},
			RejectReason::Overflow,
		),
	] {
		let nonce = h.next_seq();
		let outputs = h.place_stop(PlaceStop { nonce, ..stop });
		assert_eq!(reject_reason(&outputs), Some(reason), "{stop:?}");
	}
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	assert_eq!(
		reject_reason(&h.place_stop(good)),
		Some(RejectReason::NotActive)
	);
	assert_eq!(h.stop_ids(), []);
	assert_eq!(h.of(1, QUOTE), (1_000_000, 0, 0));
}

#[test]
fn stop_and_order_share_nonces() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 45, 1, 1));
	placed(&mut h, buy(2));
	// A stop's nonce comes from the account's one window.
	assert_eq!(
		reject_reason(&h.place_stop(buy(1))),
		Some(RejectReason::NonceReused)
	);
	assert_eq!(
		reject_reason(&h.place(limit(acct(1), Side::Buy, 45, 1, 2))),
		Some(RejectReason::NonceReused)
	);
}

/// Whether the ledger or the matcher refuses it, the nonce is spent and nothing else is.
#[test]
fn a_refused_stop_spends_its_nonce_and_gets_its_funds_back() {
	let mut h = funded();
	let malformed = PlaceStop {
		trigger_ticks: 0,
		..buy(1)
	};
	let would_trigger = PlaceStop {
		trigger_ticks: 50,
		..buy(2)
	};
	for (stop, reason) in [
		(malformed, RejectReason::InvalidOrder),
		(would_trigger, RejectReason::StopWouldTrigger),
	] {
		assert_eq!(reject_reason(&h.place_stop(stop)), Some(reason));
		assert_eq!(h.of(1, QUOTE), (1_000_000, 0, 0));
		assert_eq!(
			reject_reason(&h.place_stop(stop)),
			Some(RejectReason::NonceReused)
		);
	}
}

/// The engine before the split looked at the trigger and at the open-order cap first and
/// answered `StopWouldTrigger` or `TooManyOpenOrders` to every stop here. The ledger knows
/// neither the reference price nor what the matcher counts, so a lock it cannot pay for or
/// cannot represent comes first. It is the only difference for stops.
#[test]
fn a_lock_that_fails_is_answered_before_the_trigger_and_the_cap() {
	let mut h = funded();
	let short = |stop| PlaceStop {
		qty_lots: 1_000_000,
		..stop
	};
	let too_large = |stop| PlaceStop {
		price_ticks: u64::MAX,
		qty_lots: u64::MAX,
		..stop
	};
	let would_trigger = |nonce| PlaceStop {
		trigger_ticks: 50,
		..buy(nonce)
	};
	let mut check = |stop, reason| {
		assert_eq!(reject_reason(&h.place_stop(stop)), Some(reason), "{stop:?}");
	};
	check(would_trigger(1), RejectReason::StopWouldTrigger);
	check(short(would_trigger(2)), RejectReason::InsufficientBalance);
	check(too_large(would_trigger(3)), RejectReason::Overflow);

	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			max_open_orders: 1,
			..config()
		},
	});
	placed(&mut h, buy(4));
	let mut check = |stop, reason| {
		assert_eq!(reject_reason(&h.place_stop(stop)), Some(reason), "{stop:?}");
	};
	check(buy(5), RejectReason::TooManyOpenOrders);
	check(short(buy(6)), RejectReason::InsufficientBalance);
	check(too_large(buy(7)), RejectReason::Overflow);
}

#[test]
fn agent_signed_stop_needs_grant() {
	let mut h = funded();
	let signer = Signer::Agent([7; 32]);
	let by_agent = |nonce| PlaceStop {
		signer,
		..buy(nonce)
	};
	assert_eq!(
		reject_reason(&h.place_stop(by_agent(1))),
		Some(RejectReason::UnknownAgent)
	);
	h.apply(Input::ApproveAgent(ApproveAgent {
		account: acct(1),
		key_type: 1,
		agent_id: [7; 32],
		expiry: h.now + 10,
		nonce: 2,
		agent_key: [7; 65],
	}));
	// The refused stop spent nothing, so its nonce still works.
	let id = placed(&mut h, by_agent(1));
	// The agent may cancel it, and an expired grant may do neither.
	assert_eq!(
		h.apply(cancel(CancelTarget::Id(id), signer)),
		[stop_cancelled(id)]
	);
	let id = placed(&mut h, by_agent(3));
	h.now += 10;
	assert_eq!(
		reject_reason(&h.place_stop(by_agent(4))),
		Some(RejectReason::AgentExpired)
	);
	assert_eq!(
		h.apply(cancel(CancelTarget::Id(id), signer)),
		[Output::CancelRejected {
			account: acct(1),
			target: CancelTarget::Id(id),
			reason: Some(RejectReason::AgentExpired),
		}]
	);
	assert_eq!(h.stop_ids(), [id]);
	assert_eq!(h.fused.stop(id).map(|stop| stop.locked), Some(560));
}

#[test]
fn cancelling_a_stop_refunds_its_lock_and_closes_a_leg() {
	let mut h = funded();
	let first = placed(&mut h, buy(1));
	let second = placed(&mut h, buy(2));
	assert_eq!(h.of(1, QUOTE), (998_880, 1_120, 2));
	// `Harness` compares every prediction with the answer.
	assert_eq!(
		h.apply(cancel(CancelTarget::Id(first), Signer::Account)),
		[stop_cancelled(first)]
	);
	assert_eq!(h.of(1, QUOTE), (999_440, 560, 1));
	assert_eq!(
		h.apply(cancel(CancelTarget::Nonce(2), Signer::Account)),
		[stop_cancelled(second)]
	);
	assert_eq!(h.of(1, QUOTE), (1_000_000, 0, 0));
	// Gone, which the ledger now knows by itself.
	assert!(matches!(
		h.apply(cancel(CancelTarget::Nonce(2), Signer::Account))[..],
		[Output::CancelRejected { reason: None, .. }]
	));
}

#[test]
fn a_cancel_all_takes_orders_and_stops() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 45, 1, 1));
	let id = placed(&mut h, buy(2));
	let theirs = placed(
		&mut h,
		stop(acct(2), Side::Sell, StopKind::Market, 45, 0, 1, 1),
	);
	let outputs = h.apply(Input::CancelAll(CancelAll {
		account: acct(1),
		market: Some(0),
		nonce: 3,
		signer: Signer::Account,
	}));
	assert!(matches!(outputs[0], Output::OrderCancelled { .. }));
	assert_eq!(outputs[1], stop_cancelled(id));
	assert!(matches!(outputs[2], Output::CancelledAll { count: 2, .. }));
	assert_eq!(h.of(1, QUOTE), (1_000_000, 0, 0));
	assert_eq!(h.stop_ids(), [theirs]);
}

/// The matcher returns money here for a chain input, not for a message.
#[test]
fn disabling_a_market_refunds_its_stops() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 45, 1, 1));
	let first = placed(&mut h, buy(2));
	let second = placed(
		&mut h,
		stop(acct(2), Side::Sell, StopKind::Market, 45, 0, 2, 1),
	);
	assert_eq!(h.of(1, QUOTE), (998_990, 1_010, 2));
	assert_eq!(h.of(2, BASE), (99_800, 200, 1));
	let rejected = |stop_id, n| Output::StopRejected {
		stop_id,
		account: acct(n),
		market: 0,
		reason: RejectReason::MarketDisabled,
	};
	assert_eq!(
		h.apply(disabled()),
		[rejected(first, 1), rejected(second, 2)]
	);
	// The order stays with its lock and its leg.
	assert_eq!(h.of(1, QUOTE), (999_550, 450, 1));
	assert_eq!(h.of(2, BASE), (100_000, 0, 0));
	assert_eq!(
		reject_reason(&h.place_stop(buy(3))),
		Some(RejectReason::MarketDisabled)
	);
}

/// One lot trades at `price`: account 2 sells and account 3 buys.
fn trade(h: &mut Harness, price: u64) -> Vec<Output> {
	let nonce = h.next_seq() + 1_000;
	h.place(limit(acct(2), Side::Sell, price, 1, nonce));
	let outputs = h.place(limit(acct(3), Side::Buy, price, 1, nonce));
	assert!(matches!(outputs[1], Output::Fill(_)), "{outputs:?}");
	outputs
}

/// The trade that reaches a stop only queues it. Running it is a record of its own, whose
/// refund and closed leg reach the ledger.
#[test]
fn a_triggered_stop_runs_and_settles_with_the_ledger() {
	let mut h = funded();
	h.deposit(acct(3), QUOTE, 100_000);
	let rests = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 1),
	);
	let ends = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Market, 52, 0, 1, 2),
	);
	assert!(!h.fused.has_triggered());
	trade(&mut h, 52);
	assert!(h.fused.has_triggered());
	assert_eq!(h.fused.triggered_len(), 2);
	assert!(h.fused.is_triggered(rests) && h.fused.is_triggered(ends));
	assert_eq!(h.stop_ids(), [rests, ends]);
	// 530 for the limit, and 570 for a market order at the top of the band around 52.
	assert_eq!(h.of(1, QUOTE), (998_900, 1_100, 2));

	let outputs = h.apply(Input::RunTriggeredStop);
	assert_eq!(outputs[0], Output::StopTriggered { stop_id: rests });
	assert!(matches!(outputs[2], Output::OrderRested { .. }));
	assert_eq!(h.of(1, QUOTE), (998_900, 1_100, 2));
	assert_eq!(h.open_ids(), [rests]);
	assert!(!h.fused.is_triggered(rests));

	let outputs = h.apply(Input::RunTriggeredStop);
	assert_eq!(outputs[0], Output::StopTriggered { stop_id: ends });
	assert!(matches!(outputs[2], Output::OrderCancelled { .. }));
	assert_eq!(h.of(1, QUOTE), (999_470, 530, 1));
	assert_eq!((h.fused.triggered_len(), h.stop_ids()), (0, vec![]));

	h.apply(cancel(CancelTarget::Nonce(1), Signer::Account));
	assert_eq!(h.of(1, QUOTE), (1_000_000, 0, 0));
}

/// The record always takes its seq, also when there is nothing to run or the exchange is not
/// active.
#[test]
fn a_run_with_nothing_to_do_only_moves_time_on() {
	let mut h = funded();
	h.deposit(acct(3), QUOTE, 100_000);
	let id = placed(&mut h, buy(1));
	let idle = |h: &mut Harness, queued: usize| {
		let before: Vec<_> = h.fused.balances().collect();
		let seq = h.next_seq();
		assert_eq!(h.apply(Input::RunTriggeredStop), []);
		assert_eq!(h.fused.ledger().last_seq(), seq);
		assert_eq!(h.fused.matcher().last_seq(), seq);
		assert_eq!(h.fused.ledger().last_timestamp(), h.now - 1);
		assert!(h.fused.balances().eq(before));
		assert_eq!(h.fused.triggered_len(), queued);
	};
	idle(&mut h, 0);
	trade(&mut h, 55);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	idle(&mut h, 1);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Active,
	});
	let outputs = h.apply(Input::RunTriggeredStop);
	assert_eq!(outputs[0], Output::StopTriggered { stop_id: id });
}
