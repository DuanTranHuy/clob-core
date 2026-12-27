//! Per-account, per-asset balances inside the matcher: what backs open orders and stops.

use super::rows::Rows;
use crate::AccountId;
use clob_primitives::AssetKind;
use scale_codec::{Decode, Encode, Output};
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

/// What [`Balances`] encode to: every balance that is not zero, by `(account, asset)`.
pub(super) type StoredBalances = BTreeMap<(AccountId, AssetKind), Balance>;

/// All balances, by account and asset. Zero balances are not stored, so equal balances always
/// encode (and hash) the same.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Balances {
	rows: Rows,
}

/// The bytes of [`StoredBalances`].
impl Encode for Balances {
	fn size_hint(&self) -> usize {
		self.rows.balances_size_hint()
	}

	fn encode_to<O: Output + ?Sized>(&self, dest: &mut O) {
		self.rows.encode_balances(dest);
	}
}

impl Balances {
	/// Takes over balances that were stored. The caller has checked that none is zero.
	pub(super) fn from_stored(stored: StoredBalances) -> Balances {
		let mut rows = Rows::default();
		for ((account, asset), balance) in stored {
			rows.change(&account, |row| row.balances.set(asset, balance));
		}
		Balances { rows }
	}

	/// What `account` has locked in `asset`.
	pub(super) fn locked(&self, account: &AccountId, asset: AssetKind) -> u128 {
		self.rows
			.get(account)
			.and_then(|row| row.balances.get(asset))
			.map_or(0, |balance| balance.locked)
	}

	/// Every non-zero balance, sorted by `(account, asset)`.
	pub(super) fn iter(&self) -> impl Iterator<Item = ((AccountId, AssetKind), Balance)> + '_ {
		self.rows.iter().flat_map(|(account, row)| {
			let balances = row.balances.iter();
			balances.map(|(asset, balance)| ((*account, asset), *balance))
		})
	}

	/// Adds `amount` to `locked`. On an error nothing changes.
	pub(super) fn lock(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		self.add(account, asset, amount, |balance| &mut balance.locked)
	}

	/// Removes `amount` from `locked`. On an error nothing changes.
	pub(super) fn release(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		self.rows.change(account, |row| {
			let balance = row
				.balances
				.get_mut(asset)
				.ok_or(BalanceError::InsufficientLocked)?;
			balance.locked = balance
				.locked
				.checked_sub(amount)
				.ok_or(BalanceError::InsufficientLocked)?;
			if balance.is_zero() {
				row.balances.remove(asset);
			}
			Ok(())
		})
	}

	/// Adds `amount` to `available`. On an error nothing changes.
	pub(super) fn keep_available(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		self.add(account, asset, amount, |balance| &mut balance.available)
	}

	/// Adds `amount` to one `part` of a balance. On an error nothing changes.
	fn add(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
		part: impl Fn(&mut Balance) -> &mut u128,
	) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		self.rows.change(account, |row| {
			if let Some(balance) = row.balances.get_mut(asset) {
				let part = part(balance);
				*part = part.checked_add(amount).ok_or(BalanceError::Overflow)?;
			} else {
				let mut balance = Balance::default();
				*part(&mut balance) = amount;
				row.balances.set(asset, balance);
			}
			Ok(())
		})
	}

	#[cfg(test)]
	pub(super) fn rows(&self) -> &Rows {
		&self.rows
	}

	/// Panics if an empty row or a zero is stored.
	#[cfg(test)]
	pub(super) fn assert_tidy(&self) {
		self.rows.assert_tidy();
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use AssetKind::*;

	fn acct(n: u8) -> AccountId {
		AccountId([n; 20])
	}

	#[test]
	fn locks_add_up_per_account_and_asset() {
		let mut b = Balances::default();
		b.lock(&acct(1), Native, 60).unwrap();
		b.lock(&acct(1), Native, 40).unwrap();
		b.lock(&acct(1), Asset(7), 5).unwrap();
		b.release(&acct(1), Native, 30).unwrap();
		assert_eq!(b.locked(&acct(1), Native), 70);
		assert_eq!(b.locked(&acct(1), Asset(7)), 5);
		assert_eq!(b.locked(&acct(2), Native), 0);
	}

	#[test]
	fn an_error_changes_nothing() {
		let mut b = Balances::default();
		b.lock(&acct(1), Native, 10).unwrap();
		let before = b.clone();
		for (account, amount) in [(1, 11), (2, 1)] {
			assert_eq!(
				b.release(&acct(account), Native, amount),
				Err(BalanceError::InsufficientLocked)
			);
		}
		assert_eq!(
			b.lock(&acct(1), Native, u128::MAX),
			Err(BalanceError::Overflow)
		);
		assert_eq!(b, before);
	}

	#[test]
	fn zero_balances_are_not_stored() {
		let mut b = Balances::default();
		b.lock(&acct(1), Asset(7), 5).unwrap();
		b.release(&acct(1), Asset(7), 5).unwrap();
		b.lock(&acct(2), Native, 0).unwrap();
		b.release(&acct(2), Native, 0).unwrap();
		assert_eq!(b, Balances::default());
		assert_eq!(b.iter().count(), 0);
	}
}
