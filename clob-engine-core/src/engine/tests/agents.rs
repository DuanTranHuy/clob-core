use super::*;
use crate::{
	decode_snapshot, encode_snapshot, AgentGrant, AgentId, AgentKey, ApproveAgent, RevokeAgent,
	Signer,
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

fn live_agents(h: &Harness, account: AccountId) -> Vec<(AgentId, AgentGrant)> {
	h.engine
		.agents_of(&account)
		.map(|(id, grant)| (*id, *grant))
		.collect()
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
