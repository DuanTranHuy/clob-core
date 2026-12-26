//! Inputs that only happen while the pallet is frozen.

use super::{Ledger, LedgerError};
use crate::Available;
use clob_engine_core::{AccountId, EngineMode, Output};
use clob_primitives::{AssetKind, Epoch};

impl Ledger {
	/// The pallet paid out the account's whole `Ledger` balance of `asset`, whatever the free
	/// balance here says. What orders and stops hold stays with the matcher; it cannot trade, but
	/// a cancel, which works in every mode, makes it free again, and a withdraw request may then
	/// be answered with money the chain no longer has. That is safe on two conditions, which the
	/// pallet keeps: it settles nothing while frozen, so no such answer is ever paid, and it
	/// leaves `Frozen` only through `Unfrozen`, which drops those balances and payouts.
	pub(super) fn emergency_withdrawn(
		&mut self,
		who: &AccountId,
		asset: AssetKind,
	) -> Result<(), LedgerError> {
		if self.mode != EngineMode::Frozen {
			return Err(LedgerError::NotFrozen);
		}
		self.available.set(who, asset, 0);
		Ok(())
	}

	/// Starts a new epoch: takes every free balance from the on-chain `Ledger` and drops the
	/// open payouts, the requests that wait, the open legs, and the watermarks of the matcher
	/// groups, which drop their orders themselves. Markets, nonce windows (replay protection
	/// outlives epochs), agent grants, the treasury, and the fee account stay.
	pub(super) fn unfrozen(
		&mut self,
		epoch: Epoch,
		ledger: &[(AccountId, AssetKind, u128)],
	) -> Result<Output, LedgerError> {
		if self.mode != EngineMode::Frozen {
			return Err(LedgerError::NotFrozen);
		}
		let expected = self.epoch.checked_add(1).ok_or(LedgerError::Overflow)?;
		if epoch != expected {
			return Err(LedgerError::WrongEpoch {
				expected,
				got: epoch,
			});
		}
		let sorted = ledger
			.windows(2)
			.all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1));
		if !sorted {
			return Err(LedgerError::InvalidLedger);
		}
		self.available = Available::from_entries(ledger);
		self.payouts.clear();
		self.waiting.clear();
		self.open_legs.clear();
		self.applied.clear();
		self.epoch = epoch;
		self.mode = EngineMode::Active;
		Ok(Output::EpochReset { epoch })
	}
}
