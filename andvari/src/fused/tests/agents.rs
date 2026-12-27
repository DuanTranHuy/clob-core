//! Orders and cancels that an agent key signed.

use super::*;
use crate::{
	ledger::nonces::{MAX_AGENT_NONCE_LEAD_MS, MAX_WALLET_NONCE_LEAD_MS},
	nonce::NONCE_WINDOW,
	ApproveAgent, RevokeAgent,
};
use clob_engine_core::{AgentId, Amend, CancelOrder, CancelTarget};

const DAY_MS: u64 = 86_400_000;

fn agent(n: u8) -> AgentId {
	[n; 32]
}

fn by(n: u8) -> Signer {
	Signer::Agent(agent(n))
}

/// Approves agent `n` for `account`, valid for `ttl` ms from the next record.
fn approve(h: &Harness, account: AccountId, n: u8, ttl: u64, nonce: u64) -> Input {
	Input::ApproveAgent(ApproveAgent {
		account,
		key_type: 1,
		agent_id: agent(n),
		expiry: h.now + ttl,
		nonce,
		agent_key: [n; 65],
	})
}

fn revoke(account: AccountId, n: u8, nonce: u64, signer: Signer) -> Input {
	Input::RevokeAgent(RevokeAgent {
		account,
		agent_id: agent(n),
		nonce,
		signer,
	})
}

fn cancel_all(nonce: u64, signer: Signer) -> Input {
	Input::CancelAll(CancelAll {
		account: acct(1),
		market: None,
		nonce,
		signer,
	})
}

/// One lot at 50 ticks for account 1.
fn buy(nonce: u64, signer: Signer) -> PlaceOrder {
	PlaceOrder {
		signer,
		..limit(acct(1), Side::Buy, 50, 1, nonce)
	}
}

fn funded() -> Harness {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000_000);
	h.deposit(acct(2), QUOTE, 1_000_000);
	h
}

/// `funded`, with agent `n` approved for account 1 under nonce 1.
fn with_agent(n: u8, ttl: u64) -> Harness {
	let mut h = funded();
	let grant = approve(&h, acct(1), n, ttl, 1);
	h.apply(grant);
	h
}

fn accepted(outputs: &[Output]) -> bool {
	matches!(outputs[0], Output::OrderAccepted { .. })
}

#[test]
fn approve_then_agent_order_places() {
	let mut h = with_agent(7, DAY_MS);
	let id = h.next_seq();
	let outputs = h.place(buy(2, by(7)));
	assert!(
		matches!(outputs[0], Output::OrderAccepted { order_id, .. } if order_id == id),
		"{outputs:?}"
	);
}

#[test]
fn agent_order_without_grant_rejects_unknown_agent() {
	let mut h = funded();
	let outputs = h.place(buy(1, by(7)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::UnknownAgent));
	// The signer check runs first, so the nonce is not spent.
	assert!(accepted(&h.place(buy(1, Signer::Account))));
}

#[test]
fn agent_order_after_expiry_rejects_agent_expired() {
	// Valid for 2 ms: the approval record is at `now`, the next at `now + 1`.
	let mut h = with_agent(7, 2);
	assert!(accepted(&h.place(buy(2, by(7)))));
	// This record's timestamp equals the expiry.
	let outputs = h.place(buy(3, by(7)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::AgentExpired));
	h.now += 10;
	let outputs = h.place(buy(4, by(7)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::AgentExpired));
}

#[test]
fn agent_for_other_account_rejects_unknown_agent() {
	let mut h = with_agent(7, DAY_MS);
	let outputs = h.place(PlaceOrder {
		account: acct(2),
		..buy(1, by(7))
	});
	assert_eq!(reject_reason(&outputs), Some(RejectReason::UnknownAgent));
}

#[test]
fn a_revoked_agent_cannot_place() {
	let mut h = with_agent(7, DAY_MS);
	h.apply(revoke(acct(1), 7, 2, by(7)));
	let outputs = h.place(buy(3, by(7)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::UnknownAgent));
}

#[test]
fn an_order_may_not_reuse_the_nonce_of_a_grant_change() {
	let mut h = with_agent(7, DAY_MS);
	h.apply(revoke(acct(1), 7, 2, Signer::Account));
	// A rejected approval spends its nonce too.
	let no_time = approve(&h, acct(1), 9, 0, 3);
	h.apply(no_time);
	for nonce in [1, 2, 3] {
		let outputs = h.place(buy(nonce, Signer::Account));
		assert_eq!(reject_reason(&outputs), Some(RejectReason::NonceReused));
	}
}

#[test]
fn agent_cancel_and_cancel_all_need_grant() {
	let mut h = funded();
	let cancel = |id, signer| {
		Input::CancelOrder(CancelOrder {
			account: acct(1),
			market: 0,
			target: CancelTarget::Id(id),
			signer,
		})
	};
	let refused = |target, reason| {
		[Output::CancelRejected {
			account: acct(1),
			target,
			reason: Some(reason),
		}]
	};
	let id = h.next_seq();
	h.place(buy(1, Signer::Account));
	assert_eq!(
		h.apply(cancel(id, by(7))),
		refused(CancelTarget::Id(id), RejectReason::UnknownAgent)
	);
	assert_eq!(
		h.apply(cancel_all(5, by(7))),
		refused(CancelTarget::Nonce(5), RejectReason::UnknownAgent)
	);
	assert_eq!(h.open_ids(), [id]);
	// Expired grant.
	let grant = approve(&h, acct(1), 8, 1, 2);
	h.apply(grant);
	assert_eq!(
		h.apply(cancel(id, by(8))),
		refused(CancelTarget::Id(id), RejectReason::AgentExpired)
	);
	// A live grant cancels; the rejected cancel-all did not spend nonce 5.
	let grant = approve(&h, acct(1), 7, DAY_MS, 3);
	h.apply(grant);
	assert!(matches!(
		h.apply(cancel_all(5, by(7)))[..],
		[
			Output::OrderCancelled { .. },
			Output::CancelledAll { count: 1, .. }
		]
	));
	let id = h.next_seq();
	h.place(buy(6, Signer::Account));
	assert!(matches!(
		h.apply(cancel(id, by(7)))[..],
		[Output::OrderCancelled { .. }]
	));
}

#[test]
fn replay_determinism_with_agents() {
	let mut a = funded();
	let mut b = funded();
	let start = a.clone();
	let inputs = [
		approve(&start, acct(1), 1, DAY_MS, 1),
		approve(&start, acct(2), 2, 2 * DAY_MS, 1),
		approve(&start, acct(2), 3, 3 * DAY_MS, 2),
		Input::PlaceOrder(buy(2, by(1))),
		revoke(acct(2), 3, 3, by(3)),
		approve(&start, acct(2), 4, 0, 4),
		Input::PlaceOrder(PlaceOrder {
			account: acct(2),
			..buy(5, by(2))
		}),
	];
	for input in inputs {
		assert_eq!(a.apply(input.clone()), b.apply(input));
	}
	assert_eq!(a.open_ids().len(), 2);
	assert_eq!(a.fused.state_hash(), b.fused.state_hash());
	// The grants are part of the hash: revoking one changes it.
	b.apply(revoke(acct(1), 1, 50, Signer::Account));
	a.apply(revoke(acct(1), 9, 50, Signer::Account));
	assert_ne!(a.fused.state_hash(), b.fused.state_hash());
}

/// Orders, stops, amends, and cancel-alls; `ledger/tests/nonces.rs` covers the grant changes.
#[test]
fn a_nonce_too_far_ahead_is_refused_and_not_used_up() {
	let reason = |outputs: &[Output]| match outputs {
		[Output::OrderRejected { reason, .. } | Output::AmendRejected { reason, .. }] => {
			Some(*reason)
		}
		[Output::CancelRejected { reason, .. }] => *reason,
		_ => None,
	};
	let mut h = with_agent(7, DAY_MS);
	h.place(limit(acct(1), Side::Buy, 50, 3, 2));
	for (signer, lead) in [
		(Signer::Account, MAX_WALLET_NONCE_LEAD_MS),
		(by(7), MAX_AGENT_NONCE_LEAD_MS),
	] {
		let inputs = |nonce| {
			[
				Input::PlaceOrder(buy(nonce, signer)),
				Input::PlaceStop(PlaceStop {
					account: acct(1),
					market: 0,
					side: Side::Buy,
					kind: StopKind::Limit,
					trigger_ticks: 52,
					price_ticks: 52,
					qty_lots: 1,
					nonce,
					expiry: u64::MAX,
					signer,
				}),
				Input::Amend(Amend {
					account: acct(1),
					market: 0,
					order_nonce: 2,
					price_ticks: 50,
					qty_lots: 2,
					nonce,
					expiry: u64::MAX,
					signer,
				}),
				cancel_all(nonce, signer),
			]
		};
		let furthest = h.now + lead;
		for input in inputs(furthest) {
			let outputs = h.clone().apply(input.clone());
			assert_eq!(reason(&outputs), None, "{input:?}: {outputs:?}");
		}
		for input in inputs(furthest + 1) {
			let mut after = h.clone();
			let outputs = after.apply(input.clone());
			assert_eq!(
				reason(&outputs),
				Some(RejectReason::NonceTooFar),
				"{input:?}: {outputs:?}"
			);
			// Refused by its signer, so it changes nothing but the seq and the time.
			let mut idle = h.clone();
			idle.apply(revoke(acct(1), 7, 9, by(8)));
			assert_eq!(idle.fused, after.fused, "{input:?} changed something");
		}
	}
}

/// The agent uses up every nonce as far ahead as it can reach, which is all a stolen key can do
/// to the window.
#[test]
fn an_agent_cannot_lock_its_owner_out() {
	let mut h = with_agent(7, DAY_MS);
	for _ in 0..NONCE_WINDOW {
		let furthest = h.now + MAX_AGENT_NONCE_LEAD_MS;
		assert!(matches!(
			h.apply(cancel_all(furthest, by(7)))[..],
			[Output::CancelledAll { .. }]
		));
	}
	// The clock's own nonce is now below the window.
	let outputs = h.place(buy(h.now, Signer::Account));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::NonceReused));
	// One the agent cannot reach is not, so the owner can take the key away at once.
	let out_of_reach = h.now + 2 * MAX_AGENT_NONCE_LEAD_MS;
	assert_eq!(
		h.apply(revoke(acct(1), 7, out_of_reach, Signer::Account)),
		[Output::AgentRevoked {
			account: acct(1),
			agent_id: agent(7),
		}]
	);
	// And the clock's nonces work again once they pass what the agent used.
	h.now += MAX_AGENT_NONCE_LEAD_MS;
	let outputs = h.place(buy(h.now, Signer::Account));
	assert!(accepted(&outputs), "{outputs:?}");
}
