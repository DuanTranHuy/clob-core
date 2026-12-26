//! Amends through both halves: the signer, the nonce, the expiry, the mode, and what the free
//! balance can pay for. `clob-engine-core/src/matcher/tests/amend.rs` covers the matching.

use super::{
	huge_tick::{huge, HUGE_TICK},
	*,
};
use crate::ApproveAgent;
use clob_engine_core::{quote_units, AgentId, Amend, Fill, OrderId};

#[derive(Debug, PartialEq)]
struct Balance {
	available: u128,
	locked: u128,
}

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

	/// Free and held.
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

fn makers(outputs: &[Output]) -> Vec<(OrderId, u64)> {
	outputs
		.iter()
		.filter_map(|o| match o {
			Output::Fill(Fill {
				maker_order,
				qty_lots,
				..
			}) => Some((*maker_order, *qty_lots)),
			_ => None,
		})
		.collect()
}

#[test]
fn amended_book_survives_a_snapshot() {
	let mut h = funded();
	let first = placed(&mut h, limit(acct(1), Side::Sell, 50, 2, 1));
	let second = placed(&mut h, limit(acct(2), Side::Sell, 50, 2, 1));
	h.amend(amend(acct(1), 1, 50, 4, 2));

	let restored = super::snapshot::restored(&h.fused);
	assert_eq!(restored, h.fused);
	h.fused = restored;
	let taken = h.place(limit(acct(3), Side::Buy, 50, 3, 1));
	assert_eq!(makers(&taken), vec![(second, 2), (first, 1)]);
}
