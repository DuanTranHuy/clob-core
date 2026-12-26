//! Per-account, per-asset balances inside the matcher. `locked` backs open orders and stops;
//! `available` is what the current record may still spend or send back.

use crate::AccountId;
use clob_primitives::AssetKind;
use scale_codec::{Decode, Encode};
use std::collections::{btree_map::Entry, BTreeMap};

/// One account's balance of one asset, in the asset's smallest units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub(super) struct Balance {
	/// Not locked.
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
	/// The balance of `account` in `asset`; zero if none is stored.
	pub(super) fn get(&self, account: &AccountId, asset: AssetKind) -> Balance {
		self.entries
			.get(&(*account, asset))
			.copied()
			.unwrap_or_default()
	}

	/// Every non-zero balance, sorted by `(account, asset)`.
	pub(super) fn iter(&self) -> impl Iterator<Item = (&(AccountId, AssetKind), &Balance)> {
		self.entries.iter()
	}

	/// Adds `amount` to `available`.
	pub(super) fn credit(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		self.update(account, asset, |b| {
			Ok(Balance {
				available: b
					.available
					.checked_add(amount)
					.ok_or(BalanceError::Overflow)?,
				..b
			})
		})
	}

	/// Removes `amount` from `available`.
	pub(super) fn debit(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		self.update(account, asset, |b| {
			Ok(Balance {
				available: b
					.available
					.checked_sub(amount)
					.ok_or(BalanceError::InsufficientAvailable)?,
				..b
			})
		})
	}

	/// Moves `amount` from `available` to `locked`.
	pub(super) fn lock(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		self.update(account, asset, |b| {
			Ok(Balance {
				available: b
					.available
					.checked_sub(amount)
					.ok_or(BalanceError::InsufficientAvailable)?,
				locked: b.locked.checked_add(amount).ok_or(BalanceError::Overflow)?,
			})
		})
	}

	/// Moves `amount` from `locked` back to `available`.
	pub(super) fn unlock(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		self.update(account, asset, |b| {
			Ok(Balance {
				available: b
					.available
					.checked_add(amount)
					.ok_or(BalanceError::Overflow)?,
				locked: b
					.locked
					.checked_sub(amount)
					.ok_or(BalanceError::InsufficientLocked)?,
			})
		})
	}

	/// Removes `amount` from `locked` (a resting order paid it out in a fill).
	pub(super) fn spend_locked(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		self.update(account, asset, |b| {
			Ok(Balance {
				locked: b
					.locked
					.checked_sub(amount)
					.ok_or(BalanceError::InsufficientLocked)?,
				..b
			})
		})
	}

	/// Applies `f` to one balance with a single walk of the map. A zero `amount` changes
	/// nothing and can fail nothing, so the callers return before they get here.
	fn update(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		f: impl FnOnce(Balance) -> Result<Balance, BalanceError>,
	) -> Result<(), BalanceError> {
		match self.entries.entry((*account, asset)) {
			Entry::Occupied(mut slot) => {
				let next = f(*slot.get())?;
				if next.is_zero() {
					slot.remove();
				} else {
					*slot.get_mut() = next;
				}
			}
			Entry::Vacant(slot) => {
				let next = f(Balance::default())?;
				if !next.is_zero() {
					slot.insert(next);
				}
			}
		}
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
	fn credit_lock_unlock_spend_debit() {
		let mut b = Balances::default();
		b.credit(&acct(1), Native, 100).unwrap();
		b.lock(&acct(1), Native, 60).unwrap();
		assert_eq!(
			b.get(&acct(1), Native),
			Balance {
				available: 40,
				locked: 60
			}
		);
		b.unlock(&acct(1), Native, 10).unwrap();
		b.spend_locked(&acct(1), Native, 50).unwrap();
		b.debit(&acct(1), Native, 50).unwrap();
		assert_eq!(b.get(&acct(1), Native), Balance::default());
	}

	#[test]
	fn rejects_overdrafts_without_changing_state() {
		let mut b = Balances::default();
		b.credit(&acct(1), Native, 10).unwrap();
		let before = b.clone();
		assert_eq!(
			b.debit(&acct(1), Native, 11),
			Err(BalanceError::InsufficientAvailable)
		);
		assert_eq!(
			b.lock(&acct(1), Native, 11),
			Err(BalanceError::InsufficientAvailable)
		);
		assert_eq!(
			b.unlock(&acct(1), Native, 1),
			Err(BalanceError::InsufficientLocked)
		);
		assert_eq!(
			b.spend_locked(&acct(1), Native, 1),
			Err(BalanceError::InsufficientLocked)
		);
		assert_eq!(
			b.credit(&acct(1), Native, u128::MAX),
			Err(BalanceError::Overflow)
		);
		assert_eq!(b, before);
	}

	#[test]
	fn zero_balances_are_not_stored() {
		let mut b = Balances::default();
		b.credit(&acct(1), Asset(7), 5).unwrap();
		b.debit(&acct(1), Asset(7), 5).unwrap();
		b.credit(&acct(2), Native, 0).unwrap();
		assert_eq!(b, Balances::default());
		assert_eq!(b.iter().count(), 0);
	}
}
