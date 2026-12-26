//! The money of the matcher: what open orders lock, and the fees that wait to be paid.

use super::balances::Balances;
use crate::{AccountId, BalanceError, Funds, Return};
use clob_primitives::AssetKind;
use scale_codec::Encode;
use std::collections::BTreeMap;

/// The fields of a [`Pool`] that are stored.
pub(super) type StoredPool = (Balances, BTreeMap<(AccountId, AssetKind), u128>);

/// Money comes in with [`Pool::attach`] and goes out with [`Pool::sweep`]; everything between
/// the two only moves it. Between records nothing is `available`: it is locked or accrued.
#[derive(Clone, Debug, Default, PartialEq, Eq, Encode)]
pub(super) struct Pool {
	balances: Balances,
	/// Fees by `(fee account, asset)`. Zero accruals are not stored.
	accrued: BTreeMap<(AccountId, AssetKind), u128>,
	/// Everything the pool holds of each asset: available, locked, and accrued. No part can
	/// overflow while the whole fits, so [`Pool::attach`] checks this one sum and nothing can
	/// overflow in the middle of a match. Derived, so it is left out of the encoding.
	#[codec(skip)]
	totals: BTreeMap<AssetKind, u128>,
	/// Where the current record may have left something available, in no order and with
	/// repeats. A buffer, not state: empty between records, and it only keeps its capacity.
	#[codec(skip)]
	touched: Vec<(AccountId, AssetKind)>,
}

impl Pool {
	/// Takes in the funds of a message as `available`. On an error nothing changes.
	pub(super) fn attach(&mut self, account: &AccountId, funds: Funds) -> Result<(), BalanceError> {
		if funds.amount == 0 {
			return Ok(());
		}
		let total = self.total_with(funds)?;
		self.credit(account, funds.asset, funds.amount)?;
		self.totals.insert(funds.asset, total);
		Ok(())
	}

	/// `attach` for funds in two different assets: both, or on an error neither.
	pub(super) fn attach_both(
		&mut self,
		account: &AccountId,
		first: Funds,
		second: Funds,
	) -> Result<(), BalanceError> {
		// The second cannot use up the room of the first, which is in another asset.
		self.total_with(first)?;
		self.attach(account, second)?;
		self.attach(account, first)
	}

	/// What the pool would hold of the asset with `funds` on top.
	fn total_with(&self, funds: Funds) -> Result<u128, BalanceError> {
		let held = self.totals.get(&funds.asset).copied().unwrap_or(0);
		held.checked_add(funds.amount).ok_or(BalanceError::Overflow)
	}

	/// Adds `amount` to `available`.
	pub(super) fn credit(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		self.balances.credit(account, asset, amount)?;
		self.touch(account, asset);
		Ok(())
	}

	/// Notes a place for the sweep to look at.
	fn touch(&mut self, account: &AccountId, asset: AssetKind) {
		let place = (*account, asset);
		if self.touched.last() != Some(&place) {
			self.touched.push(place);
		}
	}

	/// Forgets what a record that failed had touched.
	pub(super) fn clear_touched(&mut self) {
		self.touched.clear();
	}

	/// Removes `amount` from `available`.
	pub(super) fn debit(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		self.balances.debit(account, asset, amount)
	}

	/// Moves `amount` from `available` to `locked`.
	pub(super) fn lock(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		self.balances.lock(account, asset, amount)
	}

	/// Moves `amount` from `locked` back to `available`.
	pub(super) fn unlock(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		self.balances.unlock(account, asset, amount)?;
		self.touch(account, asset);
		Ok(())
	}

	/// Removes `amount` from `locked`, to pay for a fill.
	pub(super) fn spend_locked(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		self.balances.spend_locked(account, asset, amount)
	}

	/// Adds a fee to what waits for `fee_account`. A sweep leaves it alone.
	pub(super) fn accrue(
		&mut self,
		fee_account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		let accrued = self.accrued.entry((*fee_account, asset)).or_insert(0);
		*accrued = accrued.checked_add(amount).ok_or(BalanceError::Overflow)?;
		Ok(())
	}

	/// Makes every accrued fee available to its fee account, for the next sweep to send away.
	pub(super) fn release_accrued(&mut self) -> Result<(), BalanceError> {
		for ((fee_account, asset), amount) in std::mem::take(&mut self.accrued) {
			self.credit(&fee_account, asset, amount)?;
		}
		Ok(())
	}

	/// What `account` has available in `asset`: funds of the current record.
	pub(super) fn available(&self, account: &AccountId, asset: AssetKind) -> u128 {
		self.balances.get(account, asset).available
	}

	/// What `account` has locked in `asset`.
	pub(super) fn locked(&self, account: &AccountId, asset: AssetKind) -> u128 {
		self.balances.get(account, asset).locked
	}

	/// The fees that wait for `fee_account` in `asset`.
	pub(super) fn accrued(&self, fee_account: &AccountId, asset: AssetKind) -> u128 {
		self.accrued
			.get(&(*fee_account, asset))
			.copied()
			.unwrap_or(0)
	}

	/// Every non-zero locked balance, sorted by `(account, asset)`.
	pub(super) fn locks(&self) -> impl Iterator<Item = (AccountId, AssetKind, u128)> + '_ {
		self.balances
			.iter()
			.filter(|(_, balance)| balance.locked > 0)
			.map(|((account, asset), balance)| (*account, *asset, balance.locked))
	}

	/// Every fee that waits, by `(fee account, asset)`.
	pub(super) fn accruals(&self) -> &BTreeMap<(AccountId, AssetKind), u128> {
		&self.accrued
	}

	/// Sends away everything available, as one credit per `(account, asset)` in that order, at
	/// the end of `returns`. The first one makes room for all of them and `later` more. It takes
	/// exactly what is there, so an error shows a bug.
	pub(super) fn sweep(
		&mut self,
		returns: &mut Vec<Return>,
		later: usize,
	) -> Result<(), BalanceError> {
		let mut touched = std::mem::take(&mut self.touched);
		touched.sort_unstable();
		touched.dedup();
		let room = touched.len().saturating_add(later);
		for (account, asset) in touched.drain(..) {
			let amount = self.available(&account, asset);
			if amount == 0 {
				continue;
			}
			self.debit(&account, asset, amount)?;
			self.lower_total(asset, amount)?;
			if returns.is_empty() {
				returns.reserve(room);
			}
			returns.push(Return::Credit {
				account,
				asset,
				amount,
			});
		}
		self.touched = touched;
		Ok(())
	}

	/// Takes what left the pool off its total. Fails if the total is below that part of it,
	/// which only a bug can cause. Zero totals are not stored, so pools with equal money are
	/// equal.
	fn lower_total(&mut self, asset: AssetKind, amount: u128) -> Result<(), BalanceError> {
		let left = self
			.totals
			.get(&asset)
			.copied()
			.unwrap_or(0)
			.checked_sub(amount)
			.ok_or(BalanceError::InsufficientAvailable)?;
		if left == 0 {
			self.totals.remove(&asset);
		} else {
			self.totals.insert(asset, left);
		}
		Ok(())
	}

	/// Panics if the buffer of the sweep still holds anything.
	#[cfg(test)]
	pub(super) fn assert_nothing_touched(&self) {
		assert!(self.touched.is_empty());
	}

	/// Panics unless nothing is available and the totals are what a recount gives.
	#[cfg(test)]
	pub(super) fn assert_swept(&self) {
		self.assert_nothing_touched();
		let mut counted: BTreeMap<AssetKind, u128> = BTreeMap::new();
		for ((account, asset), balance) in self.balances.iter() {
			assert_eq!(balance.available, 0, "{account:?} has free {asset:?}");
			*counted.entry(*asset).or_insert(0) += balance.locked;
		}
		for ((_, asset), amount) in &self.accrued {
			assert!(*amount > 0, "a zero accrual is stored");
			*counted.entry(*asset).or_insert(0) += amount;
		}
		assert_eq!(self.totals, counted);
	}

	/// Everything held of each asset, locked and accrued.
	#[cfg(test)]
	pub(super) fn totals(&self) -> &BTreeMap<AssetKind, u128> {
		&self.totals
	}
}

impl Pool {
	/// Adds the totals up again. Refuses a pool that holds anything available, a zero, or more of
	/// an asset than fits `u128`: no record leaves one.
	pub(super) fn from_stored((balances, accrued): StoredPool) -> Result<Pool, &'static str> {
		if balances.iter().any(|(_, balance)| balance.available > 0) {
			return Err("the pool holds funds that nothing locks");
		}
		let locked = balances.iter().map(|((_, asset), b)| (*asset, b.locked));
		let waiting = accrued.iter().map(|((_, asset), amount)| (*asset, *amount));
		let mut totals = BTreeMap::new();
		for (asset, amount) in locked.chain(waiting) {
			if amount == 0 {
				return Err("the pool stores a zero");
			}
			let total: &mut u128 = totals.entry(asset).or_insert(0);
			*total = total
				.checked_add(amount)
				.ok_or("the pool holds more than u128 of an asset")?;
		}
		Ok(Pool {
			balances,
			accrued,
			totals,
			touched: Vec::new(),
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Only a bug can bring a total below its parts. The sweep must say so, not hide it.
	#[test]
	fn sweep_reports_a_total_below_its_parts() {
		let (account, asset) = (AccountId([1; 20]), AssetKind::Native);
		let mut pool = Pool::default();
		pool.attach(&account, Funds { asset, amount: 5 }).unwrap();
		pool.totals.insert(asset, 4);
		let swept = pool.sweep(&mut Vec::new(), 0);
		assert_eq!(swept, Err(BalanceError::InsufficientAvailable));
	}
}
