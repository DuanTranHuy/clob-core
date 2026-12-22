//! How far ahead of the clock a nonce may be, and what that stops an agent key from doing.

use super::{
	agents::{agent, approve, revoke},
	*,
};
use crate::{
	engine::nonces::{MAX_AGENT_NONCE_LEAD_MS, MAX_WALLET_NONCE_LEAD_MS},
	nonce::NONCE_WINDOW,
	Amend, CancelAll, RejectReason, StopKind,
};

const DAY_MS: u64 = 86_400_000;
const AGENT: Signer = Signer::Agent([7; 32]);

/// Account 1 with money, a grant for agent 7, and an order resting under nonce 2.
fn with_agent() -> Harness {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000_000);
	let grant = approve(&h, acct(1), agent(7), DAY_MS, 1);
	h.apply(grant);
	h.place(limit(acct(1), Side::Buy, 50, 3, 2));
	h
}

fn cancel_all(signer: Signer, nonce: u64) -> Input {
	Input::CancelAll(CancelAll {
		account: acct(1),
		market: None,
		nonce,
		signer,
	})
}

/// One of every input that uses up a nonce, as `signer` may sign it for account 1.
fn every_input(h: &Harness, signer: Signer, nonce: u64) -> Vec<Input> {
	let account = acct(1);
	let mut inputs = vec![
		Input::PlaceOrder(PlaceOrder {
			signer,
			..limit(account, Side::Buy, 50, 1, nonce)
		}),
		Input::PlaceStop(PlaceStop {
			account,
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
			account,
			market: 0,
			order_nonce: 2,
			price_ticks: 50,
			qty_lots: 2,
			nonce,
			expiry: u64::MAX,
			signer,
		}),
		cancel_all(signer, nonce),
		revoke(account, agent(7), nonce, signer),
	];
	if signer == Signer::Account {
		inputs.push(approve(h, account, agent(8), DAY_MS, nonce));
	}
	inputs
}

fn reason(outputs: &[Output]) -> Option<RejectReason> {
	match outputs {
		[Output::OrderRejected { reason, .. }
		| Output::AmendRejected { reason, .. }
		| Output::AgentRejected { reason, .. }] => Some(*reason),
		[Output::CancelRejected { reason, .. }] => *reason,
		_ => None,
	}
}

#[test]
fn a_nonce_too_far_ahead_is_refused_and_not_used_up() {
	for (signer, lead) in [
		(Signer::Account, MAX_WALLET_NONCE_LEAD_MS),
		(AGENT, MAX_AGENT_NONCE_LEAD_MS),
	] {
		let h = with_agent();
		let furthest = h.now + lead;
		for input in every_input(&h, signer, furthest) {
			let outputs = h.clone().apply(input.clone());
			assert_eq!(reason(&outputs), None, "{input:?}: {outputs:?}");
		}
		for input in every_input(&h, signer, furthest + 1) {
			let mut after = h.clone();
			let outputs = after.apply(input.clone());
			assert_eq!(
				reason(&outputs),
				Some(RejectReason::NonceTooFar),
				"{input:?}: {outputs:?}"
			);
			let counted = Engine {
				last_seq: after.engine.last_seq,
				last_timestamp: after.engine.last_timestamp,
				..h.engine.clone()
			};
			assert_eq!(counted, after.engine, "{input:?} changed something");
		}
	}
}

#[test]
fn a_refused_nonce_does_not_make_an_account_known() {
	let mut h = Harness::listed();
	let outputs = h.place(limit(acct(9), Side::Buy, 50, 1, u64::MAX));
	assert_eq!(reason(&outputs), Some(RejectReason::NonceTooFar));
	assert!(!h.engine.has_account(&acct(9)));
}

/// The agent uses up every nonce as far ahead as it can reach, which is all a stolen key can do
/// to the window.
#[test]
fn an_agent_cannot_lock_its_owner_out() {
	let mut h = with_agent();
	for _ in 0..NONCE_WINDOW {
		let furthest = h.now + MAX_AGENT_NONCE_LEAD_MS;
		assert_eq!(reason(&h.apply(cancel_all(AGENT, furthest))), None);
	}
	// The clock's own nonce is now below the window.
	let outputs = h.place(limit(acct(1), Side::Buy, 50, 1, h.now));
	assert_eq!(reason(&outputs), Some(RejectReason::NonceReused));
	// One the agent cannot reach is not, so the owner can take the key away at once.
	let out_of_reach = h.now + 2 * MAX_AGENT_NONCE_LEAD_MS;
	assert_eq!(
		h.apply(revoke(acct(1), agent(7), out_of_reach, Signer::Account)),
		[Output::AgentRevoked {
			account: acct(1),
			agent_id: agent(7),
		}]
	);
	// And the clock's nonces work again once they pass what the agent used.
	h.now += MAX_AGENT_NONCE_LEAD_MS;
	let outputs = h.place(limit(acct(1), Side::Buy, 50, 1, h.now));
	assert!(
		matches!(outputs[0], Output::OrderAccepted { .. }),
		"{outputs:?}"
	);
}
