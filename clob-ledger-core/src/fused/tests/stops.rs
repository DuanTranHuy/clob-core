//! Stops through both halves: the signer, the nonce, the expiry, the mode, and the balance,
//! and what comes back when a stop ends. `clob-engine-core/src/matcher/tests/stops.rs` covers
//! the checks that need the market.

use super::*;
use crate::ApproveAgent;
use clob_engine_core::{Amend, CancelOrder, CancelReason, CancelTarget, OrderId};
use proptest::prelude::*;

/// A stop in market 0, signed by the wallet and never expiring.
fn stop(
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
fn placed(h: &mut Harness, stop: PlaceStop) -> OrderId {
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

/// `u64::MAX` ticks of this size do not fit `u128`.
const HUGE_TICK: u128 = (1 << 64) + 2;

/// Stops at every scale, resting orders on `side` only so that nothing trades, cancels, amends,
/// and a market that goes off and on. Few enough nonces that most of them name something.
fn any_input(side: Side) -> impl Strategy<Value = Input> {
	let ticks = || prop::sample::select(vec![0, 1, 2, 49, 51, u64::MAX / 2, u64::MAX]);
	let lots = prop::sample::select(vec![1, 3, 1_000, u64::MAX]);
	let sides = prop::sample::select(vec![Side::Buy, Side::Sell]);
	let kind = prop::sample::select(vec![StopKind::Limit, StopKind::Market]);
	let names = (1u8..=3, 1u64..=60, 1u64..=60);
	(names, sides, kind, ticks(), ticks(), lots, 0..12).prop_map(
		move |((account, nonce, other), stop_side, kind, trigger, price, qty, choice)| {
			let account = acct(account);
			match choice {
				0 => Input::CancelOrder(CancelOrder {
					account,
					market: 0,
					target: CancelTarget::Nonce(other),
					signer: Signer::Account,
				}),
				1 => Input::CancelAll(CancelAll {
					account,
					market: None,
					nonce,
					signer: Signer::Account,
				}),
				2 => Input::Amend(Amend {
					account,
					market: 0,
					order_nonce: other,
					price_ticks: price,
					qty_lots: qty,
					nonce,
					expiry: u64::MAX,
					signer: Signer::Account,
				}),
				3..=5 => Input::PlaceOrder(limit(account, side, price, qty, nonce)),
				_ => {
					let price = if kind == StopKind::Market { 0 } else { price };
					Input::PlaceStop(stop(account, stop_side, kind, trigger, price, qty, nonce))
				}
			}
		},
	)
}

proptest! {
	/// Whatever users send, `apply` never returns an `Err`, and no money appears or is lost.
	#[test]
	fn no_pending_stop_stops_the_exchange(
		tick_size in prop::sample::select(vec![1, 1 << 40, HUGE_TICK, 1 << 100, u128::MAX]),
		band_bps in prop::sample::select(vec![0, 9_999]),
		(inputs, off) in prop::sample::select(vec![Side::Buy, Side::Sell])
			.prop_flat_map(|side| prop::collection::vec(any_input(side), 1..60))
			.prop_flat_map(|inputs| { let len = inputs.len(); (Just(inputs), 0..len) }),
	) {
		let rules = MarketConfig {
			tick_size,
			band_up_bps: band_bps,
			band_down_bps: band_bps,
			..config()
		};
		let mut h = Harness::new();
		h.apply(Input::TreasurySet { account: TREASURY });
		h.apply(Input::FeeAccountSet { account: FEES });
		h.apply(market_created(0, rules));
		for n in 1..=3 {
			h.deposit(acct(n), QUOTE, 1 << 120);
			h.deposit(acct(n), BASE, 1 << 120);
		}
		for (at, input) in inputs.into_iter().enumerate() {
			let applied = h.try_apply(input.clone());
			prop_assert!(applied.is_ok(), "{input:?}: {applied:?}");
			if at == off {
				for enabled in [false, true] {
					let config = MarketConfig { enabled, ..rules };
					h.apply(Input::MarketUpdated { id: 0, config });
				}
				prop_assert_eq!(h.stop_ids(), Vec::<OrderId>::new());
			}
		}
		for asset in [BASE, QUOTE] {
			let of_asset = h.fused.balances().filter(|(_, held, _, _)| *held == asset);
			let total: u128 = of_asset.map(|(_, _, available, held)| available + held).sum();
			prop_assert_eq!(total, 3 << 120);
		}
	}
}
