//! Inputs that only happen while the pallet is frozen.

use super::{CoreError, Engine};
use crate::{input::EngineMode, AccountId, Balances, CancelReason, Output};
use clob_primitives::{AssetKind, Epoch};

impl Engine {
	/// The pallet paid out the account's whole `Ledger` balance of `asset`. No batch can
	/// settle while frozen, so the settled `Ledger`, now zero, is the truth: cancel the
	/// account's orders and stops that lock the asset and zero its balance, whatever `amount`
	/// was.
	pub(super) fn emergency_withdrawn(
		&mut self,
		who: &AccountId,
		asset: AssetKind,
	) -> Result<Vec<Output>, CoreError> {
		if self.mode != EngineMode::Frozen {
			return Err(CoreError::NotFrozen);
		}
		let mut out = Vec::new();
		for id in self.orders_locking(who, asset)? {
			out.push(self.cancel_open(id, CancelReason::Emergency)?);
		}
		let available = self.balances.get(who, asset).available;
		self.balances.debit(who, asset, available)?;
		Ok(out)
	}

	/// Starts a new epoch: drops every open order, stop, book, and pending payout, and rebuilds
	/// balances from the on-chain `Ledger`. Markets, reference prices, nonce windows (replay
	/// protection outlives epochs), the treasury, and the fee account stay.
	pub(super) fn unfrozen(
		&mut self,
		epoch: Epoch,
		ledger: &[(AccountId, AssetKind, u128)],
	) -> Result<Vec<Output>, CoreError> {
		if self.mode != EngineMode::Frozen {
			return Err(CoreError::NotFrozen);
		}
		let expected = self.epoch.checked_add(1).ok_or(CoreError::Overflow)?;
		if epoch != expected {
			return Err(CoreError::WrongEpoch {
				expected,
				got: epoch,
			});
		}
		let sorted = ledger
			.windows(2)
			.all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1));
		if !sorted {
			return Err(CoreError::InvalidLedger);
		}
		self.orders.clear();
		self.clear_open_index();
		self.by_nonce.clear();
		self.stops.clear();
		self.stops_by_trigger.clear();
		self.triggered.clear();
		self.stops_by_market.clear();
		self.payouts.clear();
		for market in self.markets.values_mut() {
			market.book.clear();
		}
		self.balances = Balances::reset_from(ledger);
		self.epoch = epoch;
		self.mode = EngineMode::Active;
		Ok(vec![Output::EpochReset { epoch }])
	}
}
