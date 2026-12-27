//! Per-account, per-asset balances inside the matcher: what backs open orders and stops.

use super::rows::Row;
use crate::AccountId;
use clob_primitives::AssetKind;
use scale_codec::{Decode, Encode};
use std::collections::BTreeMap;

/// One account's balance of one asset, in the asset's smallest units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub(super) struct Balance {
	/// Not locked. 0 unless a record failed halfway: until the sweep, what is not locked waits
	/// in the [`Pool`](super::pool::Pool).
	pub(super) available: u128,
	/// Held by open orders and stops.
	pub(super) locked: u128,
}

impl Balance {
	pub(super) fn is_zero(&self) -> bool {
		self.available == 0 && self.locked == 0
	}
}

/// A balance change the state cannot take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BalanceError {
	/// A debit or lock exceeds the available balance.
	#[error("available balance too low")]
	InsufficientAvailable,
	/// An unlock or spend exceeds the locked balance.
	#[error("locked balance too low")]
	InsufficientLocked,
	/// A credit does not fit `u128`.
	#[error("balance overflow")]
	Overflow,
}

/// How the balances of all accounts are stored: every balance that is not zero, by `(account, asset)`.
pub(super) type StoredBalances = BTreeMap<(AccountId, AssetKind), Balance>;

impl Row {
	/// What the account has locked in `asset`.
	pub(super) fn locked(&self, asset: AssetKind) -> u128 {
		self.balances.get(asset).map_or(0, |balance| balance.locked)
	}

	/// Adds `amount` to `locked`. On an error nothing changes.
	pub(super) fn lock(&mut self, asset: AssetKind, amount: u128) -> Result<(), BalanceError> {
		self.add(asset, amount, |balance| &mut balance.locked)
	}

	/// Removes `amount` from `locked`. On an error nothing changes.
	pub(super) fn release(&mut self, asset: AssetKind, amount: u128) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		let balance = self
			.balances
			.get_mut(asset)
			.ok_or(BalanceError::InsufficientLocked)?;
		balance.locked = balance
			.locked
			.checked_sub(amount)
			.ok_or(BalanceError::InsufficientLocked)?;
		if balance.is_zero() {
			self.balances.remove(asset);
		}
		Ok(())
	}

	/// Adds `amount` to `available`. On an error nothing changes.
	pub(super) fn keep_available(
		&mut self,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		self.add(asset, amount, |balance| &mut balance.available)
	}

	/// Adds `amount` to one `part` of a balance. On an error nothing changes.
	fn add(
		&mut self,
		asset: AssetKind,
		amount: u128,
		part: impl Fn(&mut Balance) -> &mut u128,
	) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		if let Some(balance) = self.balances.get_mut(asset) {
			let part = part(balance);
			*part = part.checked_add(amount).ok_or(BalanceError::Overflow)?;
		} else {
			let mut balance = Balance::default();
			*part(&mut balance) = amount;
			self.balances.set(asset, balance);
		}
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use AssetKind::*;

	#[test]
	fn locks_add_up_per_asset() {
		let mut row = Row::default();
		row.lock(Native, 60).unwrap();
		row.lock(Native, 40).unwrap();
		row.lock(Asset(7), 5).unwrap();
		row.release(Native, 30).unwrap();
		assert_eq!(row.locked(Native), 70);
		assert_eq!(row.locked(Asset(7)), 5);
		assert_eq!(row.locked(Asset(8)), 0);
	}

	#[test]
	fn an_error_changes_nothing() {
		let mut row = Row::default();
		row.lock(Native, 10).unwrap();
		row.keep_available(Asset(7), 6).unwrap();
		let before = row.clone();
		for (asset, amount) in [(Native, 11), (Asset(7), 1), (Asset(8), 1)] {
			assert_eq!(
				row.release(asset, amount),
				Err(BalanceError::InsufficientLocked)
			);
		}
		assert_eq!(row.lock(Native, u128::MAX), Err(BalanceError::Overflow));
		assert_eq!(
			row.keep_available(Asset(7), u128::MAX),
			Err(BalanceError::Overflow)
		);
		assert_eq!(row, before);
	}

	#[test]
	fn zero_balances_are_not_stored() {
		let mut row = Row::default();
		row.lock(Asset(7), 5).unwrap();
		row.release(Asset(7), 5).unwrap();
		row.lock(Native, 0).unwrap();
		row.release(Native, 0).unwrap();
		row.keep_available(Native, 0).unwrap();
		assert_eq!(row, Row::default());
	}
}
