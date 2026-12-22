//! Per-account, per-asset balances as the engine sees them: the settled `Ledger` plus every
//! acknowledged but unsettled change. `locked` backs resting orders; `available` is the rest.

use crate::AccountId;
use clob_primitives::AssetKind;
use scale_codec::{Decode, Encode};
use std::collections::{btree_map::Entry, BTreeMap};

/// One account's balance of one asset, in the asset's smallest units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub struct Balance {
	/// Free to trade or withdraw.
	pub available: u128,
	/// Held by resting orders and pending stops.
	pub locked: u128,
}

impl Balance {
	/// `available + locked`. `None` on overflow.
	pub fn total(&self) -> Option<u128> {
		self.available.checked_add(self.locked)
	}

	fn is_zero(&self) -> bool {
		self.available == 0 && self.locked == 0
	}
}

/// A balance change the state cannot take. Inside `Engine::apply` it is a `CoreError`.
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
pub struct Balances {
	entries: BTreeMap<(AccountId, AssetKind), Balance>,
}

impl Balances {
	/// The balance of `account` in `asset`; zero if none is stored.
	pub fn get(&self, account: &AccountId, asset: AssetKind) -> Balance {
		self.entries
			.get(&(*account, asset))
			.copied()
			.unwrap_or_default()
	}

	/// Whether `account` holds a non-zero balance of any asset.
	pub(crate) fn holds_any(&self, account: &AccountId) -> bool {
		// `Native` sorts first, so an account's first entry is at or after it.
		self.entries
			.range((*account, AssetKind::Native)..)
			.next()
			.is_some_and(|((owner, _), _)| owner == account)
	}

	/// Every non-zero balance, sorted by `(account, asset)`.
	pub fn iter(&self) -> impl Iterator<Item = (&(AccountId, AssetKind), &Balance)> {
		self.entries.iter()
	}

	/// Sum of `available + locked` over all accounts for `asset`. `None` on overflow.
	pub fn total_of(&self, asset: AssetKind) -> Option<u128> {
		self.entries
			.iter()
			.filter(|((_, a), _)| *a == asset)
			.try_fold(0u128, |sum, (_, balance)| sum.checked_add(balance.total()?))
	}

	/// Adds `amount` to `available`.
	pub(crate) fn credit(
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
	pub(crate) fn debit(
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
	pub(crate) fn lock(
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
	pub(crate) fn unlock(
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
	pub(crate) fn spend_locked(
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

	/// Replaces every balance with `available = amount` from a settled ledger.
	pub(crate) fn reset_from(entries: &[(AccountId, AssetKind, u128)]) -> Self {
		let entries = entries
			.iter()
			.filter(|(_, _, amount)| *amount > 0)
			.map(|(account, asset, amount)| {
				(
					(*account, *asset),
					Balance {
						available: *amount,
						locked: 0,
					},
				)
			})
			.collect();
		Self { entries }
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

	#[test]
	fn totals_per_asset() {
		let mut b = Balances::default();
		b.credit(&acct(1), Native, 10).unwrap();
		b.credit(&acct(2), Native, 5).unwrap();
		b.lock(&acct(2), Native, 5).unwrap();
		b.credit(&acct(2), Asset(1), 7).unwrap();
		assert_eq!(b.total_of(Native), Some(15));
		assert_eq!(b.total_of(Asset(1)), Some(7));
		assert_eq!(b.total_of(Asset(2)), Some(0));
	}

	#[test]
	fn reset_from_ledger_drops_zeros() {
		let b = Balances::reset_from(&[(acct(1), Native, 3), (acct(2), Native, 0)]);
		assert_eq!(
			b.get(&acct(1), Native),
			Balance {
				available: 3,
				locked: 0
			}
		);
		assert_eq!(b.iter().count(), 1);
	}
}
