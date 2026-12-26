//! Using up a nonce: every signed input but `CancelOrder` does it here, after its signer check.

use super::Ledger;
use clob_engine_core::{AccountId, RejectReason, Signer, Timestamp};

/// How far ahead of the record's timestamp a nonce the wallet signed may be: a day, in
/// milliseconds.
pub(crate) const MAX_WALLET_NONCE_LEAD_MS: u64 = 86_400_000;
/// The same for a nonce an agent signed: an hour. It is shorter so that the wallet always has
/// nonces above anything its agents can use up, and can revoke them.
pub(crate) const MAX_AGENT_NONCE_LEAD_MS: u64 = 3_600_000;

impl Ledger {
	/// Uses up `nonce`, or says why `signer` may not and changes nothing.
	pub(crate) fn use_nonce(
		&mut self,
		account: &AccountId,
		signer: &Signer,
		nonce: u64,
		now: Timestamp,
	) -> Result<(), RejectReason> {
		self.check_nonce(account, signer, nonce, now)?;
		self.spend_nonce(account, nonce);
		Ok(())
	}

	/// What `use_nonce` would answer.
	pub(crate) fn check_nonce(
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

	/// Uses up a nonce that `check_nonce` passed.
	pub(super) fn spend_nonce(&mut self, account: &AccountId, nonce: u64) {
		self.nonces.entry(*account).or_default().record(nonce);
	}

	/// Whether the ledger knows `account`: it has a free balance, or has spent a nonce. A
	/// gateway refuses signed inputs from any other account, since each such account would get
	/// a nonce window that is kept for ever, and keys are free to make. This covers
	/// `ApproveAgent` too, so a user deposits first and approves a key after that.
	///
	/// Money that orders hold is not seen here; placing them spent a nonce.
	pub fn has_account(&self, account: &AccountId) -> bool {
		self.nonces.contains_key(account) || self.available.holds_any(account)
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
