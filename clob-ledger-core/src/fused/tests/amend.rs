//! Amends through both halves: the signer, the nonce, the expiry, the mode, and what the free
//! balance can pay for. `clob-engine-core/src/matcher/tests/amend.rs` covers the matching.

use super::*;
use crate::ApproveAgent;
use clob_engine_core::{quote_units, AgentId, Amend, Balance, CancelOrder, CancelTarget, OrderId};
use proptest::prelude::*;

/// Market 0 (reference 50, band 10%); accounts 1 to 3 hold plenty of both assets.
fn funded() -> Harness {
	let mut h = Harness::listed();
	for n in [1, 2, 3] {
		h.deposit(acct(n), QUOTE, 10_000_000);
		h.deposit(acct(n), BASE, 10_000_000);
	}
	h
}

/// An amend of the order `account` placed with `order_nonce`, signed by the wallet, that
/// never expires.
fn amend(
	account: AccountId,
	order_nonce: u64,
	price_ticks: u64,
	qty_lots: u64,
	nonce: u64,
) -> Amend {
	Amend {
		account,
		market: 0,
		order_nonce,
		price_ticks,
		qty_lots,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	}
}

impl Harness {
	fn amend(&mut self, amend: Amend) -> Vec<Output> {
		self.apply(Input::Amend(amend))
	}

	/// Free and held, as the engine would show the balance.
	fn balance(&self, who: AccountId, asset: AssetKind) -> Balance {
		Balance {
			available: self.fused.ledger().available(&who, asset),
			locked: self.fused.matcher().held(&who, asset),
		}
	}
}

/// Places `order`, which must be accepted, and returns its id.
fn placed(h: &mut Harness, order: PlaceOrder) -> OrderId {
	match h.place(order).first() {
		Some(Output::OrderAccepted { order_id, .. }) => *order_id,
		other => panic!("not accepted: {other:?}"),
	}
}

fn reject_reason(outputs: &[Output]) -> Option<RejectReason> {
	match outputs {
		[Output::AmendRejected { reason, .. }] => Some(*reason),
		_ => None,
	}
}

fn quote(price_ticks: u64, lots: u64) -> u128 {
	quote_units(&config(), price_ticks, lots).expect("fits")
}

/// `(price, remaining)` of open order `id`.
fn resting(h: &Harness, id: OrderId) -> Option<(u64, u64)> {
	h.fused
		.matcher()
		.order(id)
		.map(|order| (order.price_ticks, order.remaining_lots))
}

#[test]
fn amend_increase_needs_balance_insufficient_unchanged() {
	let mut h = Harness::listed();
	h.deposit(acct(4), QUOTE, quote(50, 2));
	let id = placed(&mut h, limit(acct(4), Side::Buy, 50, 2, 1));
	let locked = h.balance(acct(4), QUOTE);
	assert_eq!((locked.available, locked.locked), (0, quote(50, 2)));

	assert_eq!(
		reject_reason(&h.amend(amend(acct(4), 1, 50, 3, 2))),
		Some(RejectReason::InsufficientBalance)
	);
	assert_eq!(
		reject_reason(&h.amend(amend(acct(4), 1, 51, 2, 3))),
		Some(RejectReason::InsufficientBalance)
	);
	assert_eq!(resting(&h, id), Some((50, 2)));
	assert_eq!(h.balance(acct(4), QUOTE), locked);

	// The new lock is paid from what the order already locks plus `available`: a cheaper
	// order always fits, and so does moving back to exactly the old cost.
	assert!(reject_reason(&h.amend(amend(acct(4), 1, 45, 2, 4))).is_none());
	let cheaper = h.balance(acct(4), QUOTE);
	assert_eq!(
		(cheaper.available, cheaper.locked),
		(quote(50, 2) - quote(45, 2), quote(45, 2))
	);
	assert!(reject_reason(&h.amend(amend(acct(4), 1, 50, 2, 5))).is_none());
	assert_eq!(h.balance(acct(4), QUOTE), locked);
	assert_eq!(resting(&h, id), Some((50, 2)));
}

#[test]
fn amend_consumes_nonce() {
	let mut h = funded();
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));

	assert!(reject_reason(&h.amend(amend(acct(1), 1, 48, 4, 2))).is_none());
	// The amend's nonce is spent: neither an amend nor an order may use it again.
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, 48, 3, 2))),
		Some(RejectReason::NonceReused)
	);
	assert!(matches!(
		h.place(limit(acct(1), Side::Buy, 47, 1, 2)).as_slice(),
		[Output::OrderRejected {
			reason: RejectReason::NonceReused,
			..
		}]
	));
	// An order's nonce is spent for amends too.
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, 48, 3, 1))),
		Some(RejectReason::NonceReused)
	);
	// A rejected amend spends its nonce as well.
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 9, 48, 3, 3))),
		Some(RejectReason::UnknownOrder)
	);
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, 48, 3, 3))),
		Some(RejectReason::NonceReused)
	);
	assert_eq!(resting(&h, id), Some((48, 4)));
}

#[test]
fn amend_checks_expiry_and_mode() {
	let mut h = funded();
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));
	let expired = Amend {
		expiry: h.now,
		..amend(acct(1), 1, 48, 4, 2)
	};
	assert_eq!(
		reject_reason(&h.amend(expired)),
		Some(RejectReason::Expired)
	);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, 48, 4, 3))),
		Some(RejectReason::NotActive)
	);
	assert_eq!(resting(&h, id), Some((48, 5)));
}

#[test]
fn amend_with_agent_needs_grant() {
	let mut h = funded();
	let agent: AgentId = [7; 32];
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));
	let by_agent = |nonce, qty| Amend {
		signer: Signer::Agent(agent),
		..amend(acct(1), 1, 48, qty, nonce)
	};

	assert_eq!(
		reject_reason(&h.amend(by_agent(2, 4))),
		Some(RejectReason::UnknownAgent)
	);
	assert_eq!(resting(&h, id), Some((48, 5)));

	h.apply(Input::ApproveAgent(ApproveAgent {
		account: acct(1),
		key_type: 1,
		agent_id: agent,
		expiry: h.now + 10,
		nonce: 3,
		agent_key: [7; 65],
	}));
	// The refused amend spent nothing, so nonce 2 is still fresh.
	assert!(reject_reason(&h.amend(by_agent(2, 4))).is_none());
	assert_eq!(resting(&h, id), Some((48, 4)));
	// A grant from account 1 does not let the agent act for account 2.
	placed(&mut h, limit(acct(2), Side::Buy, 48, 5, 1));
	let foreign = Amend {
		signer: Signer::Agent(agent),
		..amend(acct(2), 1, 48, 4, 2)
	};
	assert_eq!(
		reject_reason(&h.amend(foreign)),
		Some(RejectReason::UnknownAgent)
	);

	h.now += 10;
	assert_eq!(
		reject_reason(&h.amend(by_agent(4, 3))),
		Some(RejectReason::AgentExpired)
	);
	assert_eq!(resting(&h, id), Some((48, 4)));
}

/// The last part of `amend_unknown_or_foreign_order_rejects_unknown_order` in the matcher's
/// tests: the ledger answers this one.
#[test]
fn amend_in_an_unlisted_market_rejects_unknown_market() {
	let mut h = funded();
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 1));
	let unlisted = Amend {
		market: 7,
		..amend(acct(1), 1, 48, 1, 4)
	};
	assert_eq!(
		reject_reason(&h.amend(unlisted)),
		Some(RejectReason::UnknownMarket)
	);
	assert_eq!(resting(&h, id), Some((48, 2)));
}

/// An amend that requeues may finish its order; the ledger must hear of it then, and only then.
#[test]
fn an_amend_keeps_the_leg_until_the_order_is_gone() {
	let mut h = funded();
	let legs = |h: &Harness, n| h.fused.ledger().open_legs(&acct(n), 0);
	placed(&mut h, limit(acct(2), Side::Sell, 52, 5, 1));
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));
	for (price, qty, nonce) in [(48, 4, 2), (49, 6, 3)] {
		assert_eq!(
			reject_reason(&h.amend(amend(acct(1), 1, price, qty, nonce))),
			None
		);
		assert_eq!(resting(&h, id), Some((price, qty)));
		assert_eq!((legs(&h, 1), legs(&h, 2)), (1, 1));
	}
	assert_eq!(reject_reason(&h.amend(amend(acct(1), 1, 52, 3, 4))), None);
	assert_eq!(resting(&h, id), None);
	assert_eq!((legs(&h, 1), legs(&h, 2)), (0, 1));
	assert_eq!(h.balance(acct(1), QUOTE).locked, 0);
	// With no leg left the ledger answers what the matcher would.
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, 52, 1, 5))),
		Some(RejectReason::UnknownOrder)
	);
}

/// `u64::MAX` ticks of this size do not fit `u128`.
const HUGE_TICK: u128 = (1 << 64) + 2;

/// Market 0 with this tick size and price band, and three accounts that hold both assets.
fn huge(tick_size: u128, band_bps: u16) -> Harness {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
	h.apply(Input::FeeAccountSet { account: FEES });
	h.apply(market_created(
		0,
		MarketConfig {
			tick_size,
			band_up_bps: band_bps,
			band_down_bps: band_bps,
			..config()
		},
	));
	for n in 1..=3 {
		h.deposit(acct(n), QUOTE, 1 << 120);
		h.deposit(acct(n), BASE, 1 << 120);
	}
	h
}

/// A sell locks only base, so a price whose quote does not fit is no reason to refuse it.
#[test]
fn a_quote_lock_that_does_not_fit_matters_only_to_a_buy() {
	let mut h = huge(HUGE_TICK, 0);
	let sell = placed(&mut h, limit(acct(1), Side::Sell, 50, 1, 1));
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, u64::MAX, 1, 2))),
		None
	);
	assert_eq!(resting(&h, sell), Some((u64::MAX, 1)));
	assert_eq!(h.balance(acct(1), QUOTE).available, 1 << 120);

	let buy = placed(&mut h, limit(acct(2), Side::Buy, 40, 1, 1));
	let before = h.balance(acct(2), QUOTE);
	assert_eq!(
		reject_reason(&h.amend(amend(acct(2), 1, u64::MAX, 1, 2))),
		Some(RejectReason::Overflow)
	);
	assert_eq!(resting(&h, buy), Some((40, 1)));
	assert_eq!(h.balance(acct(2), QUOTE), before);
}

/// Orders, cancels, and amends at every scale. Few enough nonces that amends and cancels often
/// name an open order.
fn any_input() -> impl Strategy<Value = Input> {
	let price = prop::sample::select(vec![1, 2, 49, 51, u64::MAX / 2, u64::MAX - 1, u64::MAX]);
	let lots = prop::sample::select(vec![1, 3, 1_000, u64::MAX]);
	let tif = prop::sample::select(vec![
		TimeInForce::Gtc,
		TimeInForce::Ioc,
		TimeInForce::Fok,
		TimeInForce::PostOnly,
	]);
	let side = prop::sample::select(vec![Side::Buy, Side::Sell]);
	let names = (1u8..=3, 1u64..=60, 1u64..=60);
	(names, side, any::<bool>(), tif, price, lots, 0..10).prop_map(
		|((account, nonce, order_nonce), side, at_market, tif, price_ticks, qty_lots, choice)| {
			let account = acct(account);
			match choice {
				0 => Input::CancelOrder(CancelOrder {
					account,
					market: 0,
					target: CancelTarget::Nonce(order_nonce),
					signer: Signer::Account,
				}),
				1 => Input::CancelAll(CancelAll {
					account,
					market: None,
					nonce,
					signer: Signer::Account,
				}),
				2..=4 => Input::Amend(amend(account, order_nonce, price_ticks, qty_lots, nonce)),
				_ if at_market => Input::PlaceOrder(PlaceOrder {
					tif,
					..market(account, side, qty_lots, nonce)
				}),
				_ => Input::PlaceOrder(PlaceOrder {
					tif,
					..limit(account, side, price_ticks, qty_lots, nonce)
				}),
			}
		},
	)
}

proptest! {
	/// Whatever users send, `apply` never returns an `Err`, and no money appears or is lost.
	#[test]
	fn no_amend_stops_the_exchange(
		tick_size in prop::sample::select(vec![1, 1 << 40, HUGE_TICK, 1 << 100, u128::MAX]),
		band_bps in prop::sample::select(vec![0, 9_999]),
		inputs in prop::collection::vec(any_input(), 1..60),
	) {
		let mut h = huge(tick_size, band_bps);
		for input in inputs {
			let applied = h.try_apply(input.clone());
			prop_assert!(applied.is_ok(), "{input:?}: {applied:?}");
		}
		for asset in [BASE, QUOTE] {
			let of_asset = h.fused.balances().filter(|(_, held, _, _)| *held == asset);
			let total: u128 = of_asset.map(|(_, _, available, held)| available + held).sum();
			prop_assert_eq!(total, 3 << 120);
		}
	}
}
