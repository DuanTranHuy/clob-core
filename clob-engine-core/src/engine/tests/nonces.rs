//! How far ahead of the clock a nonce may be.

use super::{
	agents::{agent, approve},
	*,
};
use crate::{
	engine::nonces::{MAX_AGENT_NONCE_LEAD_MS, MAX_WALLET_NONCE_LEAD_MS},
	Amend, RejectReason, StopKind,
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

/// An amend and a stop, as `signer` may sign them for account 1.
fn every_input(signer: Signer, nonce: u64) -> [Input; 2] {
	let account = acct(1);
	[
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
	]
}

fn reason(outputs: &[Output]) -> Option<RejectReason> {
	match outputs {
		[Output::OrderRejected { reason, .. } | Output::AmendRejected { reason, .. }] => {
			Some(*reason)
		}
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
		for input in every_input(signer, furthest) {
			let outputs = h.clone().apply(input.clone());
			assert_eq!(reason(&outputs), None, "{input:?}: {outputs:?}");
		}
		for input in every_input(signer, furthest + 1) {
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
