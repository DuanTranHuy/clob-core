//! Per-account, per-asset balances inside the matcher: what backs open orders and stops.

use crate::AccountId;
use clob_primitives::AssetKind;
use scale_codec::{Decode, Encode};
use std::collections::{btree_map::Entry, BTreeMap};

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
	fn is_zero(&self) -> bool {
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

/// All balances, keyed by `(account, asset)`. Zero balances are not stored, so equal
/// balances always encode (and hash) the same.
#[derive(Clone, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub(super) struct Balances {
	entries: BTreeMap<(AccountId, AssetKind), Balance>,
}

impl Balances {
	/// What `account` has locked in `asset`.
	pub(super) fn locked(&self, account: &AccountId, asset: AssetKind) -> u128 {
		self.entries
			.get(&(*account, asset))
			.map_or(0, |balance| balance.locked)
	}

	/// Every non-zero balance, sorted by `(account, asset)`.
	pub(super) fn iter(&self) -> impl Iterator<Item = (&(AccountId, AssetKind), &Balance)> {
		self.entries.iter()
	}

	/// Adds `amount` to `locked`. On an error nothing changes.
	pub(super) fn lock(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		let balance = self.entries.entry((*account, asset)).or_default();
		// Never leaves a new zero behind: only a balance that is stored can overflow.
		balance.locked = balance
			.locked
			.checked_add(amount)
			.ok_or(BalanceError::Overflow)?;
		Ok(())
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
		let Entry::Occupied(mut slot) = self.entries.entry((*account, asset)) else {
			return Err(BalanceError::InsufficientLocked);
		};
		let balance = slot.get_mut();
		balance.locked = balance
			.locked
			.checked_sub(amount)
			.ok_or(BalanceError::InsufficientLocked)?;
		if balance.is_zero() {
			slot.remove();
		}
		Ok(())
	}

	/// Adds `amount` to `available`. On an error nothing changes.
	pub(super) fn keep_available(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		let balance = self.entries.entry((*account, asset)).or_default();
		balance.available = balance
			.available
			.checked_add(amount)
			.ok_or(BalanceError::Overflow)?;
		Ok(())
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
