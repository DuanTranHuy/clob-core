//! Free balances per account and asset: money no order holds and no withdrawal has taken.

use clob_engine_core::{AccountId, BalanceError};
use clob_primitives::AssetKind;
use scale_codec::Encode;
use std::collections::{
	btree_map::{Entry, OccupiedEntry},
	BTreeMap,
};

/// Every free balance, keyed by `(account, asset)`, in the asset's smallest units. Zero
/// balances are not stored, so equal balances always encode (and hash) the same.
#[derive(Clone, Debug, Default, PartialEq, Eq, Encode)]
pub struct Available {
	entries: BTreeMap<(AccountId, AssetKind), u128>,
}

impl Available {
	/// The free balance of `account` in `asset`; zero if none is stored.
	pub fn get(&self, account: &AccountId, asset: AssetKind) -> u128 {
		self.entries
			.get(&(*account, asset))
			.copied()
			.unwrap_or_default()
	}

	/// Every free balance as `(account, asset, amount)`, sorted by `(account, asset)`.
	pub fn iter(&self) -> impl Iterator<Item = (AccountId, AssetKind, u128)> + '_ {
		self.entries
			.iter()
			.map(|((account, asset), amount)| (*account, *asset, *amount))
	}

	/// These balances; no key may come twice.
	pub(crate) fn from_entries(entries: &[(AccountId, AssetKind, u128)]) -> Available {
		let entries = entries
			.iter()
			.filter(|(_, _, amount)| *amount > 0)
			.map(|(account, asset, amount)| ((*account, *asset), *amount))
			.collect();
		Available { entries }
	}

	/// Whether `account` has a free balance in any asset.
	pub(crate) fn holds_any(&self, account: &AccountId) -> bool {
		// `Native` sorts first, so an account's first entry is at or after it.
		self.entries
			.range((*account, AssetKind::Native)..)
			.next()
			.is_some_and(|((owner, _), _)| owner == account)
	}

	/// What the balance would be after a credit of `amount`.
	pub(crate) fn after_credit(
		&self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<u128, BalanceError> {
		self.get(account, asset)
			.checked_add(amount)
			.ok_or(BalanceError::Overflow)
	}

	/// Adds `amount`. On an error nothing changes.
	pub(crate) fn credit(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		match self.entries.entry((*account, asset)) {
			Entry::Occupied(mut entry) => {
				let balance = entry.get_mut();
				*balance = balance.checked_add(amount).ok_or(BalanceError::Overflow)?;
			}
			Entry::Vacant(entry) => {
				if amount > 0 {
					entry.insert(amount);
				}
			}
		}
		Ok(())
	}

	/// Takes `amount` off. On an error nothing changes.
	pub(crate) fn debit(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		self.free(account, asset).debit(amount)
	}

	/// One balance, found once, to look at and then debit.
	pub(crate) fn free(&mut self, account: &AccountId, asset: AssetKind) -> Free<'_> {
		let entry = match self.entries.entry((*account, asset)) {
			Entry::Occupied(entry) => Some(entry),
			Entry::Vacant(_) => None,
		};
		Free { entry }
	}

	/// Replaces the balance.
	pub(crate) fn set(&mut self, account: &AccountId, asset: AssetKind, balance: u128) {
		if balance == 0 {
			self.entries.remove(&(*account, asset));
		} else {
			self.entries.insert((*account, asset), balance);
		}
	}
}

/// One free balance of [`Available`]. Dropping it changes nothing.
pub(crate) struct Free<'a> {
	/// `None` if the balance is zero, which is not stored.
	entry: Option<OccupiedEntry<'a, (AccountId, AssetKind), u128>>,
}

impl Free<'_> {
	/// How much is free.
	pub(crate) fn amount(&self) -> u128 {
		self.entry.as_ref().map_or(0, |entry| *entry.get())
	}

	/// Takes `amount` off. On an error nothing changes.
	pub(crate) fn debit(self, amount: u128) -> Result<(), BalanceError> {
		let after = self
			.amount()
			.checked_sub(amount)
			.ok_or(BalanceError::InsufficientAvailable)?;
		if let Some(mut entry) = self.entry {
			if after == 0 {
				entry.remove();
			} else {
				entry.insert(after);
			}
		}
		Ok(())
	}
}

/// The fields of [`Available`] that are stored.
pub(crate) type StoredAvailable = BTreeMap<(AccountId, AssetKind), u128>;

impl Available {
	/// Refuses a stored zero, which `Encode` never writes.
	pub(crate) fn from_stored(entries: StoredAvailable) -> Result<Available, &'static str> {
		if entries.values().any(|amount| *amount == 0) {
			return Err("a zero balance is stored");
		}
		Ok(Available { entries })
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use scale_codec::Decode;

	const ALICE: AccountId = AccountId([1; 20]);
	const BOB: AccountId = AccountId([2; 20]);

	#[test]
	fn credits_add_up_per_account_and_asset() {
		let mut available = Available::default();
		available.credit(&ALICE, AssetKind::Native, 70).unwrap();
		available.credit(&ALICE, AssetKind::Native, 30).unwrap();
		available.credit(&ALICE, AssetKind::Asset(1), 5).unwrap();
		assert_eq!(available.get(&ALICE, AssetKind::Native), 100);
		assert_eq!(available.get(&ALICE, AssetKind::Asset(1)), 5);
		assert_eq!(available.get(&BOB, AssetKind::Native), 0);
	}

	#[test]
	fn available_stores_no_zero() {
		let mut a = Available::default();
		a.credit(&ALICE, AssetKind::Native, 0).unwrap();
		assert_eq!(a.encode(), Available::default().encode());
		a.credit(&ALICE, AssetKind::Native, 5).unwrap();
		a.credit(&BOB, AssetKind::Native, 0).unwrap();
		let mut b = Available::default();
		b.credit(&ALICE, AssetKind::Native, 2).unwrap();
		b.credit(&ALICE, AssetKind::Native, 3).unwrap();
		assert_eq!(a, b);
		let entries = [(ALICE, AssetKind::Native, 5), (BOB, AssetKind::Native, 0)];
		assert_eq!(a, Available::from_entries(&entries));
		assert_eq!(a.encode(), b.encode());
		let stored = StoredAvailable::decode(&mut &a.encode()[..]).unwrap();
		assert_eq!(Available::from_stored(stored), Ok(a));
		let zero = BTreeMap::from([((ALICE, AssetKind::Native), 0u128)]);
		assert!(Available::from_stored(zero).is_err());
	}

	#[test]
	fn a_debit_takes_no_more_than_there_is() {
		let mut available = Available::default();
		available.credit(&ALICE, AssetKind::Native, 5).unwrap();
		let before = available.clone();
		assert_eq!(
			available.debit(&ALICE, AssetKind::Native, 6),
			Err(BalanceError::InsufficientAvailable)
		);
		assert_eq!(available, before);
		available.debit(&ALICE, AssetKind::Native, 2).unwrap();
		assert_eq!(available.get(&ALICE, AssetKind::Native), 3);
		available.debit(&ALICE, AssetKind::Native, 3).unwrap();
		assert_eq!(available, Available::default(), "no zero is stored");
	}

	#[test]
	fn an_overflowing_credit_changes_nothing() {
		let mut available = Available::default();
		available
			.credit(&ALICE, AssetKind::Native, u128::MAX)
			.unwrap();
		let before = available.clone();
		assert_eq!(
			available.credit(&ALICE, AssetKind::Native, 1),
			Err(BalanceError::Overflow)
		);
		assert_eq!(available, before);
	}
}
