//! Using up a nonce: every signed input but `CancelOrder` does it here, after its signer check.

use super::Engine;
use crate::{AccountId, RejectReason, Signer, Timestamp};

/// How far ahead of the record's timestamp a nonce the wallet signed may be: a day, in
/// milliseconds.
pub(crate) const MAX_WALLET_NONCE_LEAD_MS: u64 = 86_400_000;
/// The same for a nonce an agent signed: an hour. It is shorter so that the wallet always has
/// nonces above anything its agents can use up, and can revoke them.
pub(crate) const MAX_AGENT_NONCE_LEAD_MS: u64 = 3_600_000;

impl Engine {
	/// Uses up `nonce`, or says why `signer` may not and changes nothing.
	pub(super) fn use_nonce(
		&mut self,
		account: &AccountId,
		signer: &Signer,
		nonce: u64,
		now: Timestamp,
	) -> Result<(), RejectReason> {
		check_lead(signer, nonce, now)?;
		let window = self.nonces.entry(*account).or_default();
		if !window.is_fresh(nonce) {
			return Err(RejectReason::NonceReused);
		}
		window.record(nonce);
		Ok(())
	}

	/// What `use_nonce` would answer.
	pub(super) fn check_nonce(
		&self,
		account: &AccountId,
		signer: &Signer,
		nonce: u64,
		now: Timestamp,
	) -> Result<(), RejectReason> {
		check_lead(signer, nonce, now)?;
		let window = self.nonces.get(account);
		if window.is_some_and(|window| !window.is_fresh(nonce)) {
			return Err(RejectReason::NonceReused);
		}
		Ok(())
	}
}

/// A full window refuses every nonce below its lowest. Without this check a few hundred nonces
/// near `u64::MAX` would fill it for good, and the account could never sign anything again.
fn check_lead(signer: &Signer, nonce: u64, now: Timestamp) -> Result<(), RejectReason> {
	let lead = match signer {
		Signer::Account => MAX_WALLET_NONCE_LEAD_MS,
		Signer::Agent(_) => MAX_AGENT_NONCE_LEAD_MS,
	};
	if nonce > now.saturating_add(lead) {
		return Err(RejectReason::NonceTooFar);
	}
	Ok(())
}
