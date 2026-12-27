use super::*;
use crate::{
	ledger::agents::{MAX_AGENTS, MAX_AGENT_TTL_MS},
	AgentGrant, ApproveAgent, RevokeAgent,
};
use clob_engine_core::{AgentId, AgentKey, Output, RejectReason, Signer};

pub(super) const DAY_MS: u64 = 86_400_000;

pub(super) fn agent(n: u8) -> AgentId {
	[n; 32]
}

/// A stand-in for agent `n`'s key; the ledger never hashes it.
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

fn funded() -> Harness {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000_000);
	h.deposit(acct(2), QUOTE, 1_000_000);
	h
}

fn live_agents(h: &Harness, account: AccountId) -> Vec<(AgentId, AgentGrant)> {
	h.ledger
		.agents_of(&account)
		.map(|(id, grant)| (*id, *grant))
		.collect()
}

fn live_ids(h: &Harness, account: AccountId) -> Vec<AgentId> {
	live_agents(h, account)
		.into_iter()
		.map(|(id, _)| id)
		.collect()
}

fn outputs(h: &mut Harness, input: Input) -> Vec<Output> {
	let step = h.apply(input);
	assert_eq!(step.messages, [], "grants send nothing to a matcher");
	step.outputs
}

fn rejected(agent_id: AgentId, nonce: u64, reason: RejectReason) -> Vec<Output> {
	vec![Output::AgentRejected {
		account: acct(1),
		agent_id,
		nonce,
		reason,
	}]
}

fn revoked(agent_id: AgentId) -> Vec<Output> {
	vec![Output::AgentRevoked {
		account: acct(1),
		agent_id,
	}]
}

#[test]
fn approve_grants_the_key() {
	let mut h = funded();
	assert_eq!(h.ledger.agent_accounts().count(), 0);
	let input = approve(&h, acct(1), agent(7), DAY_MS, 1);
	let expiry = h.now + DAY_MS;
	assert_eq!(
		outputs(&mut h, input),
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
	assert_eq!(h.ledger.agent_accounts().collect::<Vec<_>>(), [&acct(1)]);
	assert_eq!(h.ledger.agents_of(&acct(2)).count(), 0);
}

#[test]
fn approve_expiry_bounds() {
	let mut h = funded();
	let invalid = |agent_id, nonce| rejected(agent_id, nonce, RejectReason::InvalidAgentExpiry);
	// Expiry at the record's timestamp is already past.
	let input = approve(&h, acct(1), agent(1), 0, 1);
	assert_eq!(outputs(&mut h, input), invalid(agent(1), 1));
	let past = Input::ApproveAgent(ApproveAgent {
		account: acct(1),
		key_type: 1,
		agent_id: agent(2),
		expiry: h.now - 1,
		nonce: 2,
		agent_key: key(2),
	});
	assert_eq!(outputs(&mut h, past), invalid(agent(2), 2));
	// One ms over 30 days.
	let input = approve(&h, acct(1), agent(3), MAX_AGENT_TTL_MS + 1, 3);
	assert_eq!(outputs(&mut h, input), invalid(agent(3), 3));
	// Exactly 30 days.
	assert_eq!(MAX_AGENT_TTL_MS, 30 * DAY_MS);
	let input = approve(&h, acct(1), agent(4), MAX_AGENT_TTL_MS, 4);
	assert!(matches!(
		outputs(&mut h, input)[..],
		[Output::AgentApproved { .. }]
	));
	assert_eq!(h.ledger.agents_of(&acct(1)).count(), 1);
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
		outputs(&mut h, input),
		rejected(agent(5), 5, RejectReason::TooManyAgents)
	);
	// Re-approving a held key does not need a free slot.
	let input = approve(&h, acct(1), agent(2), DAY_MS, 6);
	assert!(matches!(
		outputs(&mut h, input)[..],
		[Output::AgentApproved { .. }]
	));
	// Once agent 1 expires, its slot is free.
	h.now += 10;
	let input = approve(&h, acct(1), agent(5), DAY_MS, 7);
	assert!(matches!(
		outputs(&mut h, input)[..],
		[Output::AgentApproved { .. }]
	));
	assert_eq!(
		live_ids(&h, acct(1)),
		vec![agent(2), agent(3), agent(4), agent(5)]
	);
	// Other accounts have their own slots.
	let input = approve(&h, acct(2), agent(1), DAY_MS, 1);
	assert!(matches!(
		outputs(&mut h, input)[..],
		[Output::AgentApproved { .. }]
	));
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
fn only_the_account_or_the_agent_itself_revokes() {
	let mut h = funded();
	for n in 1..=3u8 {
		let input = approve(&h, acct(1), agent(n), DAY_MS, u64::from(n));
		h.apply(input);
	}
	let by = |n| Signer::Agent(agent(n));
	let input = revoke(acct(1), agent(1), 10, Signer::Account);
	assert_eq!(outputs(&mut h, input), revoked(agent(1)));
	// Agent 2 may not revoke agent 3, and the refusal spends no nonce.
	let input = revoke(acct(1), agent(3), 11, by(2));
	assert_eq!(
		outputs(&mut h, input),
		rejected(agent(3), 11, RejectReason::UnknownAgent)
	);
	// A revoked agent cannot revoke anything, its own key included.
	let input = revoke(acct(1), agent(1), 11, by(1));
	assert_eq!(
		outputs(&mut h, input),
		rejected(agent(1), 11, RejectReason::UnknownAgent)
	);
	let input = revoke(acct(1), agent(2), 11, by(2));
	assert_eq!(outputs(&mut h, input), revoked(agent(2)));
	assert_eq!(live_ids(&h, acct(1)), vec![agent(3)]);
}

#[test]
fn a_grant_is_live_only_before_its_expiry() {
	let mut h = funded();
	// Valid for 2 ms: the approval record is at `now`, the next at `now + 1`.
	let input = approve(&h, acct(1), agent(7), 2, 1);
	h.apply(input);
	let expiry = h.now + 1;
	let signer = Signer::Agent(agent(7));
	let check = |account, now| h.ledger.check_signer(&account, &signer, now);
	assert_eq!(check(acct(1), expiry - 1), Ok(()));
	assert_eq!(check(acct(1), expiry), Err(RejectReason::AgentExpired));
	assert_eq!(check(acct(2), expiry - 1), Err(RejectReason::UnknownAgent));
	assert_eq!(
		h.ledger.check_signer(&acct(2), &Signer::Account, expiry),
		Ok(())
	);
	// An expired agent cannot even revoke itself.
	h.now = expiry;
	let input = revoke(acct(1), agent(7), 2, signer);
	assert_eq!(
		outputs(&mut h, input),
		rejected(agent(7), 2, RejectReason::AgentExpired)
	);
	assert_eq!(h.ledger.agents_of(&acct(1)).count(), 1);
}

#[test]
fn revoke_unknown_is_ok() {
	let mut h = funded();
	let input = revoke(acct(1), agent(9), 1, Signer::Account);
	assert_eq!(outputs(&mut h, input), revoked(agent(9)));
	assert_eq!(h.ledger.agents_of(&acct(1)).count(), 0);
	// Revoking the last grant leaves no trace in the state.
	let before = h.ledger.state_hash();
	let mut h2 = funded();
	let input = approve(&h2, acct(1), agent(9), DAY_MS, 1);
	h2.apply(input);
	assert_ne!(h2.ledger.state_hash(), before);
	h2.apply(revoke(acct(1), agent(9), 2, Signer::Account));
	assert_eq!(h2.ledger.agent_accounts().count(), 0);
	let mut h3 = funded();
	h3.apply(revoke(acct(1), agent(9), 1, Signer::Account));
	h3.apply(revoke(acct(1), agent(9), 2, Signer::Account));
	assert_eq!(h2.ledger.state_hash(), h3.ledger.state_hash());
	assert_ne!(before, h2.ledger.state_hash());
}

#[test]
fn approve_and_revoke_consume_nonce() {
	let mut h = funded();
	let input = approve(&h, acct(1), agent(7), DAY_MS, 1);
	h.apply(input);
	let input = approve(&h, acct(1), agent(8), DAY_MS, 1);
	assert_eq!(
		outputs(&mut h, input),
		rejected(agent(8), 1, RejectReason::NonceReused)
	);
	h.apply(revoke(acct(1), agent(7), 2, Signer::Account));
	let input = approve(&h, acct(1), agent(7), DAY_MS, 3);
	h.apply(input);
	let input = revoke(acct(1), agent(7), 2, Signer::Account);
	assert_eq!(
		outputs(&mut h, input),
		rejected(agent(7), 2, RejectReason::NonceReused)
	);
	assert_eq!(h.ledger.agents_of(&acct(1)).count(), 1);
	// A rejected approval still spends its nonce.
	let input = approve(&h, acct(1), agent(9), 0, 4);
	h.apply(input);
	let input = approve(&h, acct(1), agent(9), DAY_MS, 4);
	assert_eq!(
		outputs(&mut h, input),
		rejected(agent(9), 4, RejectReason::NonceReused)
	);
}

#[test]
fn grants_and_nonces_are_part_of_the_state_hash() {
	let state = |agent_id, nonce| {
		let mut h = funded();
		let input = approve(&h, acct(1), agent_id, DAY_MS, nonce);
		h.apply(input);
		h.ledger.state_hash()
	};
	assert_eq!(state(agent(1), 1), state(agent(1), 1));
	assert_ne!(state(agent(1), 1), state(agent(2), 1));
	assert_ne!(state(agent(1), 1), state(agent(1), 2));
}
