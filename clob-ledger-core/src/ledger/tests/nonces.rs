//! How far ahead of the clock a nonce may be.

use super::{
	agents::{agent, approve, revoke, DAY_MS},
	*,
};
use crate::ledger::nonces::{MAX_AGENT_NONCE_LEAD_MS, MAX_WALLET_NONCE_LEAD_MS};
use clob_engine_core::{Output, RejectReason, Signer};

fn reason(step: &Step) -> Option<RejectReason> {
	match step.outputs[..] {
		[Output::AgentRejected { reason, .. }] => Some(reason),
		_ => None,
	}
}

#[test]
fn a_grant_change_too_far_ahead_is_refused_and_not_used_up() {
	let mut h = Harness::listed();
	let grant = approve(&h, acct(1), agent(7), DAY_MS, 1);
	h.apply(grant);
	for (signer, lead) in [
		(Signer::Account, MAX_WALLET_NONCE_LEAD_MS),
		(Signer::Agent(agent(7)), MAX_AGENT_NONCE_LEAD_MS),
	] {
		let at = |h: &Harness, nonce| {
			let mut inputs = vec![revoke(acct(1), agent(7), nonce, signer)];
			if signer == Signer::Account {
				inputs.push(approve(h, acct(1), agent(8), DAY_MS, nonce));
			}
			inputs
		};
		let furthest = h.now + lead;
		for input in at(&h, furthest) {
			let mut after = Harness {
				ledger: h.ledger.clone(),
				..h
			};
			assert_eq!(reason(&after.apply(input.clone())), None, "{input:?}");
		}
		for input in at(&h, furthest + 1) {
			let mut after = Harness {
				ledger: h.ledger.clone(),
				..h
			};
			let step = after.apply(input.clone());
			assert_eq!(
				reason(&step),
				Some(RejectReason::NonceTooFar),
				"{input:?}: {step:?}"
			);
			let counted = Ledger {
				last_seq: after.ledger.last_seq,
				last_timestamp: after.ledger.last_timestamp,
				..h.ledger.clone()
			};
			assert_eq!(counted, after.ledger, "{input:?} changed something");
		}
	}
}

#[test]
fn a_refused_nonce_does_not_make_an_account_known() {
	let mut h = Harness::listed();
	let input = approve(&h, acct(9), agent(7), DAY_MS, u64::MAX);
	assert_eq!(reason(&h.apply(input)), Some(RejectReason::NonceTooFar));
	assert!(!h.ledger.has_account(&acct(9)));
}
