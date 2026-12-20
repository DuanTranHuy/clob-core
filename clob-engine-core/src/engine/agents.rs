//! Agent keys: `ApproveAgent`, `RevokeAgent`, and the grant check for agent-signed inputs.
//! The gateway verifies signatures; the core only decides whether a grant is live at the
//! record's timestamp.

use super::{CoreError, Engine};
use crate::{
	AccountId, AgentId, AgentKey, ApproveAgent, Output, RejectReason, RevokeAgent, Signer,
	Timestamp,
};
use scale_codec::{Decode, Encode};

/// Most live grants one account may hold.
pub(crate) const MAX_AGENTS: usize = 4;
/// Longest an approval may last: 30 days, in milliseconds.
pub(crate) const MAX_AGENT_TTL_MS: u64 = 2_592_000_000;

/// An account's approval of one agent key, live while `timestamp < expiry`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentGrant {
	/// The key's type, as approved: 1 is P-256.
	pub key_type: u8,
	/// Unix milliseconds; the grant is live before it.
	pub expiry: Timestamp,
	/// The approved key, as signed in `ApproveAgent`.
	pub key: AgentKey,
}

fn agent_rejected(
	account: AccountId,
	agent_id: AgentId,
	nonce: u64,
	reason: RejectReason,
) -> Vec<Output> {
	vec![Output::AgentRejected {
		account,
		agent_id,
		nonce,
		reason,
	}]
}

impl Engine {
	/// Every grant `account` holds, live or expired, by agent id.
	pub fn agents_of(&self, account: &AccountId) -> impl Iterator<Item = (&AgentId, &AgentGrant)> {
		self.agents
			.get(account)
			.into_iter()
			.flat_map(|grants| grants.iter())
	}

	/// Every account that holds at least one grant, live or expired, in order.
	pub fn agent_accounts(&self) -> impl Iterator<Item = &AccountId> {
		self.agents.keys()
	}

	/// Whether `signer` may act for `account` at `now`. The wallet always may; an agent needs
	/// a grant from this account that has not expired.
	pub(super) fn check_signer(
		&self,
		account: &AccountId,
		signer: &Signer,
		now: Timestamp,
	) -> Result<(), RejectReason> {
		match signer {
			Signer::Account => Ok(()),
			Signer::Agent(agent_id) => {
				let grant = self
					.agents
					.get(account)
					.and_then(|grants| grants.get(agent_id))
					.ok_or(RejectReason::UnknownAgent)?;
				if now >= grant.expiry {
					return Err(RejectReason::AgentExpired);
				}
				Ok(())
			}
		}
	}

	/// Spends the nonce, then grants (or re-grants with a new expiry) the agent. Expired
	/// grants are pruned first, so they never hold a slot.
	pub(super) fn approve_agent(
		&mut self,
		now: Timestamp,
		approve: &ApproveAgent,
	) -> Result<Vec<Output>, CoreError> {
		let reject = |reason| {
			Ok(agent_rejected(
				approve.account,
				approve.agent_id,
				approve.nonce,
				reason,
			))
		};
		let window = self.nonces.entry(approve.account).or_default();
		if !window.is_fresh(approve.nonce) {
			return reject(RejectReason::NonceReused);
		}
		window.record(approve.nonce);
		if approve.expiry <= now || approve.expiry > now.saturating_add(MAX_AGENT_TTL_MS) {
			return reject(RejectReason::InvalidAgentExpiry);
		}
		self.prune_agents(&approve.account, now);
		let grants = self.agents.entry(approve.account).or_default();
		if !grants.contains_key(&approve.agent_id) && grants.len() >= MAX_AGENTS {
			// The map holds `MAX_AGENTS` grants, so `entry` left no empty map behind.
			return reject(RejectReason::TooManyAgents);
		}
		grants.insert(
			approve.agent_id,
			AgentGrant {
				key_type: approve.key_type,
				expiry: approve.expiry,
				key: approve.agent_key,
			},
		);
		Ok(vec![Output::AgentApproved {
			account: approve.account,
			agent_id: approve.agent_id,
			expiry: approve.expiry,
		}])
	}

	/// Checks the signer (an agent may revoke only its own key), spends the nonce, and drops
	/// the grant. Revoking a key without a grant still answers `AgentRevoked`.
	pub(super) fn revoke_agent(
		&mut self,
		now: Timestamp,
		revoke: &RevokeAgent,
	) -> Result<Vec<Output>, CoreError> {
		let reject = |reason| {
			Ok(agent_rejected(
				revoke.account,
				revoke.agent_id,
				revoke.nonce,
				reason,
			))
		};
		if let Err(reason) = self.check_signer(&revoke.account, &revoke.signer, now) {
			return reject(reason);
		}
		if matches!(revoke.signer, Signer::Agent(signer) if signer != revoke.agent_id) {
			return reject(RejectReason::UnknownAgent);
		}
		let window = self.nonces.entry(revoke.account).or_default();
		if !window.is_fresh(revoke.nonce) {
			return reject(RejectReason::NonceReused);
		}
		window.record(revoke.nonce);
		if let Some(grants) = self.agents.get_mut(&revoke.account) {
			grants.remove(&revoke.agent_id);
			if grants.is_empty() {
				self.agents.remove(&revoke.account);
			}
		}
		Ok(vec![Output::AgentRevoked {
			account: revoke.account,
			agent_id: revoke.agent_id,
		}])
	}

	/// Drops `account`'s expired grants, and its entry once none is left, so the state (and
	/// its hash) never holds an empty map.
	fn prune_agents(&mut self, account: &AccountId, now: Timestamp) {
		if let Some(grants) = self.agents.get_mut(account) {
			grants.retain(|_, grant| now < grant.expiry);
			if grants.is_empty() {
				self.agents.remove(account);
			}
		}
	}
}
