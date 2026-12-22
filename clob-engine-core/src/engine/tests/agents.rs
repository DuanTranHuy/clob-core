use super::*;
use crate::{
	decode_snapshot, encode_snapshot,
	engine::agents::{MAX_AGENTS, MAX_AGENT_TTL_MS},
	AgentGrant, AgentId, AgentKey, ApproveAgent, CancelAll, CancelOrder, CancelTarget,
	RejectReason, RevokeAgent, Signer,
};

const DAY_MS: u64 = 86_400_000;

pub(super) fn agent(n: u8) -> AgentId {
	[n; 32]
}

/// A stand-in for agent `n`'s key; the core never hashes it.
fn key(n: u8) -> AgentKey {
	[n; 65]
}

/// Approves `agent_id` for `account` with nonce `nonce`, valid for `ttl` ms from the record.
pub(super) fn approve(
	h: &Harness,
	account: AccountId,
	agent_id: AgentId,
	ttl: u64,
	nonce: u64,
) -> Input {
	Input::ApproveAgent(ApproveAgent {
		account,
		key_type: 1,
		agent_id,
		expiry: h.now + ttl,
		nonce,
		agent_key: key(agent_id[0]),
	})
}

pub(super) fn revoke(account: AccountId, agent_id: AgentId, nonce: u64, signer: Signer) -> Input {
	Input::RevokeAgent(RevokeAgent {
		account,
		agent_id,
		nonce,
		signer,
	})
}

fn by_agent(order: PlaceOrder, agent_id: AgentId) -> PlaceOrder {
	PlaceOrder {
		signer: Signer::Agent(agent_id),
		..order
	}
}

fn funded() -> Harness {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000_000);
	h.deposit(acct(2), QUOTE, 1_000_000);
	h
}

fn reject_reason(outputs: &[Output]) -> Option<RejectReason> {
	match outputs {
		[Output::OrderRejected { reason, .. }] => Some(*reason),
		_ => None,
	}
}

fn live_agents(h: &Harness, account: AccountId) -> Vec<(AgentId, AgentGrant)> {
	h.engine
		.agents_of(&account)
		.map(|(id, grant)| (*id, *grant))
		.collect()
}

#[test]
fn approve_then_agent_order_places() {
	let mut h = funded();
	let input = approve(&h, acct(1), agent(7), DAY_MS, 1);
	let expiry = h.now + DAY_MS;
	assert_eq!(
		h.apply(input),
		vec![Output::AgentApproved {
			account: acct(1),
			agent_id: agent(7),
			expiry
		}]
	);
	assert_eq!(
		live_agents(&h, acct(1)),
		vec![(
			agent(7),
			AgentGrant {
				key_type: 1,
				expiry,
				key: key(7),
			}
		)]
	);
	let id = h.next_seq();
	let outputs = h.place(by_agent(limit(acct(1), Side::Buy, 50, 1, 2), agent(7)));
	assert!(
		matches!(outputs[0], Output::OrderAccepted { order_id, .. } if order_id == id),
		"{outputs:?}"
	);
}

#[test]
fn agent_order_without_grant_rejects_unknown_agent() {
	let mut h = funded();
	let outputs = h.place(by_agent(limit(acct(1), Side::Buy, 50, 1, 1), agent(7)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::UnknownAgent));
	// The signer check runs first, so the nonce is not spent.
	assert!(matches!(
		h.place(limit(acct(1), Side::Buy, 50, 1, 1))[0],
		Output::OrderAccepted { .. }
	));
}

#[test]
fn agent_order_after_expiry_rejects_agent_expired() {
	let mut h = funded();
	// Valid for 2 ms: the approval record is at `now`, the next at `now + 1`.
	let input = approve(&h, acct(1), agent(7), 2, 1);
	h.apply(input);
	assert!(matches!(
		h.place(by_agent(limit(acct(1), Side::Buy, 50, 1, 2), agent(7)))[0],
		Output::OrderAccepted { .. }
	));
	// This record's timestamp equals the expiry.
	let outputs = h.place(by_agent(limit(acct(1), Side::Buy, 50, 1, 3), agent(7)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::AgentExpired));
	h.now += 10;
	let outputs = h.place(by_agent(limit(acct(1), Side::Buy, 50, 1, 4), agent(7)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::AgentExpired));
}

#[test]
fn agent_for_other_account_rejects_unknown_agent() {
	let mut h = funded();
	let input = approve(&h, acct(1), agent(7), DAY_MS, 1);
	h.apply(input);
	let outputs = h.place(by_agent(limit(acct(2), Side::Buy, 50, 1, 1), agent(7)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::UnknownAgent));
	assert_eq!(h.engine.agents_of(&acct(2)).count(), 0);
}

#[test]
fn approve_expiry_bounds() {
	let mut h = funded();
	let rejected = |nonce, agent_id| {
		vec![Output::AgentRejected {
			account: acct(1),
			agent_id,
			nonce,
			reason: RejectReason::InvalidAgentExpiry,
		}]
	};
	// Expiry at the record's timestamp is already past.
	let input = approve(&h, acct(1), agent(1), 0, 1);
	assert_eq!(h.apply(input), rejected(1, agent(1)));
	let past = Input::ApproveAgent(ApproveAgent {
		account: acct(1),
		key_type: 1,
		agent_id: agent(2),
		expiry: h.now - 1,
		nonce: 2,
		agent_key: key(2),
	});
	assert_eq!(h.apply(past), rejected(2, agent(2)));
	// One ms over 30 days.
	let input = approve(&h, acct(1), agent(3), MAX_AGENT_TTL_MS + 1, 3);
	assert_eq!(h.apply(input), rejected(3, agent(3)));
	// Exactly 30 days.
	assert_eq!(MAX_AGENT_TTL_MS, 30 * DAY_MS);
	let input = approve(&h, acct(1), agent(4), MAX_AGENT_TTL_MS, 4);
	assert!(matches!(h.apply(input)[..], [Output::AgentApproved { .. }]));
	assert_eq!(h.engine.agents_of(&acct(1)).count(), 1);
}

#[test]
fn fifth_agent_rejects_too_many_after_pruning_expired() {
	let mut h = funded();
	assert_eq!(MAX_AGENTS, 4);
	// Agent 1 lives 5 ms; agents 2-4 live a day.
	let input = approve(&h, acct(1), agent(1), 5, 1);
	h.apply(input);
	for n in 2..=4u8 {
		let input = approve(&h, acct(1), agent(n), DAY_MS, u64::from(n));
		h.apply(input);
	}
	let input = approve(&h, acct(1), agent(5), DAY_MS, 5);
	assert_eq!(
		h.apply(input),
		vec![Output::AgentRejected {
			account: acct(1),
			agent_id: agent(5),
			nonce: 5,
			reason: RejectReason::TooManyAgents,
		}]
	);
	// Re-approving a held key does not need a free slot.
	let input = approve(&h, acct(1), agent(2), DAY_MS, 6);
	assert!(matches!(h.apply(input)[..], [Output::AgentApproved { .. }]));
	// Once agent 1 expires, its slot is free.
	h.now += 10;
	let input = approve(&h, acct(1), agent(5), DAY_MS, 7);
	assert!(matches!(h.apply(input)[..], [Output::AgentApproved { .. }]));
	let ids: Vec<AgentId> = live_agents(&h, acct(1))
		.into_iter()
		.map(|(id, _)| id)
		.collect();
	assert_eq!(ids, vec![agent(2), agent(3), agent(4), agent(5)]);
	// Other accounts have their own slots.
	let input = approve(&h, acct(2), agent(1), DAY_MS, 1);
	assert!(matches!(h.apply(input)[..], [Output::AgentApproved { .. }]));
}

#[test]
fn reapprove_replaces_expiry() {
	let mut h = funded();
	let input = approve(&h, acct(1), agent(7), DAY_MS, 1);
	h.apply(input);
	let input = approve(&h, acct(1), agent(7), 2 * DAY_MS, 2);
	let expiry = h.now + 2 * DAY_MS;
	h.apply(input);
	assert_eq!(
		live_agents(&h, acct(1)),
		vec![(
			agent(7),
			AgentGrant {
				key_type: 1,
				expiry,
				key: key(7),
			}
		)]
	);
}

#[test]
fn revoke_by_account_and_by_agent_itself() {
	let mut h = funded();
	for n in 1..=3u8 {
		let input = approve(&h, acct(1), agent(n), DAY_MS, u64::from(n));
		h.apply(input);
	}
	// The account revokes agent 1.
	assert_eq!(
		h.apply(revoke(acct(1), agent(1), 10, Signer::Account)),
		vec![Output::AgentRevoked {
			account: acct(1),
			agent_id: agent(1)
		}]
	);
	// Agent 2 may not revoke agent 3.
	assert_eq!(
		h.apply(revoke(acct(1), agent(3), 11, Signer::Agent(agent(2)))),
		vec![Output::AgentRejected {
			account: acct(1),
			agent_id: agent(3),
			nonce: 11,
			reason: RejectReason::UnknownAgent,
		}]
	);
	// A revoked agent cannot revoke anything, its own key included.
	assert!(matches!(
		h.apply(revoke(acct(1), agent(1), 12, Signer::Agent(agent(1))))[..],
		[Output::AgentRejected {
			reason: RejectReason::UnknownAgent,
			..
		}]
	));
	// Agent 2 revokes itself.
	assert_eq!(
		h.apply(revoke(acct(1), agent(2), 13, Signer::Agent(agent(2)))),
		vec![Output::AgentRevoked {
			account: acct(1),
			agent_id: agent(2)
		}]
	);
	let ids: Vec<AgentId> = live_agents(&h, acct(1))
		.into_iter()
		.map(|(id, _)| id)
		.collect();
	assert_eq!(ids, vec![agent(3)]);
	let outputs = h.place(by_agent(limit(acct(1), Side::Buy, 50, 1, 20), agent(2)));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::UnknownAgent));
}

#[test]
fn revoke_unknown_is_ok() {
	let mut h = funded();
	assert_eq!(
		h.apply(revoke(acct(1), agent(9), 1, Signer::Account)),
		vec![Output::AgentRevoked {
			account: acct(1),
			agent_id: agent(9)
		}]
	);
	assert_eq!(h.engine.agents_of(&acct(1)).count(), 0);
	// Revoking the last grant leaves no trace in the state.
	let before = h.engine.state_hash();
	let mut h2 = funded();
	let input = approve(&h2, acct(1), agent(9), DAY_MS, 1);
	h2.apply(input);
	h2.apply(revoke(acct(1), agent(9), 2, Signer::Account));
	let mut h3 = funded();
	h3.apply(revoke(acct(1), agent(9), 1, Signer::Account));
	h3.apply(revoke(acct(1), agent(9), 2, Signer::Account));
	assert_eq!(h2.engine.state_hash(), h3.engine.state_hash());
	assert_ne!(before, h2.engine.state_hash());
}

#[test]
fn approve_and_revoke_consume_nonce() {
	let mut h = funded();
	let input = approve(&h, acct(1), agent(7), DAY_MS, 1);
	h.apply(input);
	let input = approve(&h, acct(1), agent(8), DAY_MS, 1);
	assert_eq!(
		h.apply(input),
		vec![Output::AgentRejected {
			account: acct(1),
			agent_id: agent(8),
			nonce: 1,
			reason: RejectReason::NonceReused,
		}]
	);
	h.apply(revoke(acct(1), agent(7), 2, Signer::Account));
	let input = approve(&h, acct(1), agent(7), DAY_MS, 3);
	h.apply(input);
	assert_eq!(
		h.apply(revoke(acct(1), agent(7), 2, Signer::Account)),
		vec![Output::AgentRejected {
			account: acct(1),
			agent_id: agent(7),
			nonce: 2,
			reason: RejectReason::NonceReused,
		}]
	);
	assert_eq!(h.engine.agents_of(&acct(1)).count(), 1);
	// An order may not reuse them either, and a rejected approval still spends its nonce.
	for nonce in [1, 2, 3] {
		let outputs = h.place(limit(acct(1), Side::Buy, 50, 1, nonce));
		assert_eq!(reject_reason(&outputs), Some(RejectReason::NonceReused));
	}
	let input = approve(&h, acct(1), agent(9), 0, 4);
	h.apply(input);
	let outputs = h.place(limit(acct(1), Side::Buy, 50, 1, 4));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::NonceReused));
}

#[test]
fn agent_cancel_and_cancel_all_need_grant() {
	let mut h = funded();
	let id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	let cancel = |signer| {
		Input::CancelOrder(CancelOrder {
			account: acct(1),
			market: 0,
			target: CancelTarget::Id(id),
			signer,
		})
	};
	let cancel_all = |nonce, signer| {
		Input::CancelAll(CancelAll {
			account: acct(1),
			market: None,
			nonce,
			signer,
		})
	};
	assert_eq!(
		h.apply(cancel(Signer::Agent(agent(7)))),
		vec![Output::CancelRejected {
			account: acct(1),
			target: CancelTarget::Id(id),
			reason: Some(RejectReason::UnknownAgent),
		}]
	);
	assert_eq!(
		h.apply(cancel_all(5, Signer::Agent(agent(7)))),
		vec![Output::CancelRejected {
			account: acct(1),
			target: CancelTarget::Nonce(5),
			reason: Some(RejectReason::UnknownAgent),
		}]
	);
	assert_eq!(h.engine.open_orders().count(), 1);
	// Expired grant.
	let input = approve(&h, acct(1), agent(8), 1, 2);
	h.apply(input);
	assert!(matches!(
		h.apply(cancel(Signer::Agent(agent(8))))[..],
		[Output::CancelRejected {
			reason: Some(RejectReason::AgentExpired),
			..
		}]
	));
	// A live grant cancels; the rejected cancel-all did not spend nonce 5.
	let input = approve(&h, acct(1), agent(7), DAY_MS, 3);
	h.apply(input);
	assert!(matches!(
		h.apply(cancel_all(5, Signer::Agent(agent(7))))[..],
		[
			Output::OrderCancelled { .. },
			Output::CancelledAll { count: 1, .. }
		]
	));
	let id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 50, 1, 6));
	assert!(matches!(
		h.apply(Input::CancelOrder(CancelOrder {
			account: acct(1),
			market: 0,
			target: CancelTarget::Id(id),
			signer: Signer::Agent(agent(7)),
		}))[..],
		[Output::OrderCancelled { .. }]
	));
}

/// Two accounts with grants, one revoked, one rejected approval, and agent orders.
fn agent_inputs(h: &Harness) -> Vec<Input> {
	let start = h.now;
	vec![
		Input::ApproveAgent(ApproveAgent {
			account: acct(1),
			key_type: 1,
			agent_id: agent(1),
			expiry: start + DAY_MS,
			nonce: 1,
			agent_key: key(1),
		}),
		Input::ApproveAgent(ApproveAgent {
			account: acct(2),
			key_type: 1,
			agent_id: agent(2),
			expiry: start + 2 * DAY_MS,
			nonce: 1,
			agent_key: key(2),
		}),
		Input::ApproveAgent(ApproveAgent {
			account: acct(2),
			key_type: 1,
			agent_id: agent(3),
			expiry: start + 3 * DAY_MS,
			nonce: 2,
			agent_key: key(3),
		}),
		Input::PlaceOrder(by_agent(limit(acct(1), Side::Buy, 50, 1, 2), agent(1))),
		revoke(acct(2), agent(3), 3, Signer::Agent(agent(3))),
		Input::ApproveAgent(ApproveAgent {
			account: acct(2),
			key_type: 1,
			agent_id: agent(4),
			expiry: start,
			nonce: 4,
			agent_key: key(4),
		}),
		Input::PlaceOrder(by_agent(limit(acct(2), Side::Buy, 49, 1, 5), agent(2))),
	]
}

#[test]
fn snapshot_roundtrip_keeps_agents() {
	let mut h = funded();
	for input in agent_inputs(&h) {
		h.apply(input);
	}
	assert_eq!(h.engine.agents_of(&acct(1)).count(), 1);
	assert_eq!(h.engine.agents_of(&acct(2)).count(), 1);
	let bytes = encode_snapshot(&h.engine);
	let snapshot = decode_snapshot(&bytes, h.engine.last_seq()).unwrap();
	let restored = snapshot.engine;
	assert_eq!(restored, h.engine);
	assert_eq!(restored.state_hash(), h.engine.state_hash());
	let grants: Vec<(AgentId, AgentGrant)> = restored
		.agents_of(&acct(2))
		.map(|(id, grant)| (*id, *grant))
		.collect();
	assert_eq!(grants, live_agents(&h, acct(2)));
}

#[test]
fn replay_determinism_with_agents() {
	let mut a = funded();
	let mut b = funded();
	let inputs = agent_inputs(&a);
	let mut outputs = (Vec::new(), Vec::new());
	for input in &inputs {
		outputs.0.extend(a.apply(input.clone()));
		outputs.1.extend(b.apply(input.clone()));
	}
	assert_eq!(outputs.0, outputs.1);
	assert_eq!(a.engine.state_hash(), b.engine.state_hash());
	// The grants are part of the hash: revoking one changes it.
	b.apply(revoke(acct(1), agent(1), 50, Signer::Account));
	a.apply(revoke(acct(1), agent(9), 50, Signer::Account));
	assert_ne!(a.engine.state_hash(), b.engine.state_hash());
}
