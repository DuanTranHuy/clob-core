//! The money of the matcher: what open orders lock, and the fees that wait to be paid.

use super::balances::{Balances, StoredBalances};
use crate::{AccountId, BalanceError, Funds, Return};
use clob_primitives::AssetKind;
use scale_codec::Encode;
use std::collections::{btree_map::Entry, BTreeMap};

/// The fields of a [`Pool`] that are stored, as they are encoded and not checked.
pub(super) type StoredPool = (StoredBalances, BTreeMap<(AccountId, AssetKind), u128>);

/// Money comes in with [`Pool::attach`] and goes out with [`Pool::sweep`]; everything between
/// the two only moves it. Between records nothing is `available`: it is locked or accrued. Only a
/// record that failed halfway leaves some, see [`Pool::keep_free`].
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
	/// What is `available`, in parts: a key may come more than once. Money that only passes
	/// through a record never gets a place in `balances`. A buffer, not state: empty between
	/// records, and it only keeps its capacity.
	#[codec(skip)]
	free: Vec<((AccountId, AssetKind), u128)>,
}

/// Up to this many parts, the sweep makes room for one credit each. Counting the keys would cost
/// every record more than the few slots it saves.
const FEW_PARTS: usize = 8;

impl Pool {
	/// Takes in the funds of a message as `available`. On an error nothing changes.
	pub(super) fn attach(&mut self, account: &AccountId, funds: Funds) -> Result<(), BalanceError> {
		if funds.amount == 0 {
			return Ok(());
		}
		// Never leaves a new zero behind: only a total that is stored can overflow.
		let total = self.totals.entry(funds.asset).or_insert(0);
		*total = total
			.checked_add(funds.amount)
			.ok_or(BalanceError::Overflow)?;
		// Cannot fail: what is available is a part of the total, which had room.
		self.credit(account, funds.asset, funds.amount)
	}

	/// `attach` for funds in two different assets: both, or on an error neither.
	pub(super) fn attach_both(
		&mut self,
		account: &AccountId,
		first: Funds,
		second: Funds,
	) -> Result<(), BalanceError> {
		// The second cannot use up the room of the first, which is in another asset.
		let held = self.totals.get(&first.asset).copied().unwrap_or(0);
		held.checked_add(first.amount)
			.ok_or(BalanceError::Overflow)?;
		self.attach(account, second)?;
		self.attach(account, first)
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
		let place = (*account, asset);
		match self.free.last_mut() {
			Some((last, part)) if *last == place => {
				*part = part.checked_add(amount).ok_or(BalanceError::Overflow)?;
			}
			_ => self.free.push((place, amount)),
		}
		Ok(())
	}

	/// Moves what a record that failed had left available into the balances, so that no money is
	/// missing from the state and a snapshot of it is refused. It fails only if one key has more
	/// than fits `u128`, which only a bug can cause.
	#[cold]
	pub(super) fn keep_free(&mut self) -> Result<(), BalanceError> {
		for ((account, asset), amount) in std::mem::take(&mut self.free) {
			self.balances.keep_available(&account, asset, amount)?;
		}
		Ok(())
	}

	/// Moves `amount` from `available` to `locked`. On an error nothing changes.
	pub(super) fn lock(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		if self.available(account, asset)? < amount {
			return Err(BalanceError::InsufficientAvailable);
		}
		self.balances.lock(account, asset, amount)?;
		let mut left = amount;
		for (place, part) in &mut self.free {
			if *place == (*account, asset) {
				let taken = left.min(*part);
				*part -= taken;
				left -= taken;
			}
		}
		Ok(())
	}

	/// Moves `amount` from `locked` back to `available`.
	pub(super) fn unlock(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		self.balances.release(account, asset, amount)?;
		self.credit(account, asset, amount)
	}

	/// Removes `amount` from `locked`, to pay for a fill.
	pub(super) fn spend_locked(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), BalanceError> {
		self.balances.release(account, asset, amount)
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

	/// What `account` has available in `asset`: funds of the current record. It looks at every
	/// part, so do not call it once per fill. Fails if the parts do not fit `u128` together,
	/// which only a bug can cause, since they are within the total of the asset.
	pub(super) fn available(
		&self,
		account: &AccountId,
		asset: AssetKind,
	) -> Result<u128, BalanceError> {
		self.free
			.iter()
			.filter(|(place, _)| *place == (*account, asset))
			.try_fold(0u128, |sum, (_, part)| sum.checked_add(*part))
			.ok_or(BalanceError::Overflow)
	}

	/// What `account` has locked in `asset`.
	pub(super) fn locked(&self, account: &AccountId, asset: AssetKind) -> u128 {
		self.balances.locked(account, asset)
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
			.map(|((account, asset), balance)| (account, asset, balance.locked))
	}

	/// Every fee that waits, by `(fee account, asset)`.
	pub(super) fn accruals(&self) -> &BTreeMap<(AccountId, AssetKind), u128> {
		&self.accrued
	}

	/// Sends away everything available, as one credit per `(account, asset)` in that order, at
	/// the end of `returns`. The first one makes room for all of them and `later` more. An error
	/// shows a bug, and leaves available what was not sent.
	pub(super) fn sweep(
		&mut self,
		returns: &mut Vec<Return>,
		later: usize,
	) -> Result<(), BalanceError> {
		let mut free = std::mem::take(&mut self.free);
		free.sort_unstable_by_key(|(place, _)| *place);
		let by_key = || free.chunk_by(|(a, _), (b, _)| a == b);
		// A long match leaves many parts of few keys.
		let credits = if free.len() > FEW_PARTS {
			by_key().count()
		} else {
			free.len()
		};
		let room = credits.saturating_add(later);
		let mut sent = 0;
		let swept = by_key().try_for_each(|parts| {
			self.send(parts, room, returns)?;
			sent += parts.len();
			Ok(())
		});
		free.drain(..sent);
		self.free = free;
		swept
	}

	/// Sends the `parts` of one key as one credit.
	fn send(
		&mut self,
		parts: &[((AccountId, AssetKind), u128)],
		room: usize,
		returns: &mut Vec<Return>,
	) -> Result<(), BalanceError> {
		let [((account, asset), _), ..] = *parts else {
			return Ok(());
		};
		let amount = parts
			.iter()
			.try_fold(0u128, |sum, (_, part)| sum.checked_add(*part))
			.ok_or(BalanceError::Overflow)?;
		if amount == 0 {
			return Ok(());
		}
		self.lower_total(asset, amount)?;
		if returns.is_empty() {
			returns.reserve(room);
		}
		returns.push(Return::Credit {
			account,
			asset,
			amount,
		});
		Ok(())
	}

	/// Takes what left the pool, which is more than 0, off its total. Fails if the total is below
	/// that part of it, which only a bug can cause. Zero totals are not stored, so pools with
	/// equal money are equal.
	fn lower_total(&mut self, asset: AssetKind, amount: u128) -> Result<(), BalanceError> {
		let Entry::Occupied(mut total) = self.totals.entry(asset) else {
			return Err(BalanceError::InsufficientAvailable);
		};
		let left = total
			.get()
			.checked_sub(amount)
			.ok_or(BalanceError::InsufficientAvailable)?;
		if left == 0 {
			total.remove();
		} else {
			total.insert(left);
		}
		Ok(())
	}

	/// Panics if the buffer of the sweep still holds anything.
	#[cfg(test)]
	pub(super) fn assert_nothing_free(&self) {
		assert!(self.free.is_empty());
	}

	/// Panics unless nothing is available and the totals are what a recount gives.
	#[cfg(test)]
	pub(super) fn assert_swept(&self) {
		self.assert_nothing_free();
		for ((account, asset), balance) in self.balances.iter() {
			assert_eq!(balance.available, 0, "{account:?} has free {asset:?}");
		}
		assert!(self.accrued.values().all(|amount| *amount > 0));
		self.assert_counted();
	}

	/// Panics unless the totals are what a recount of the stored parts gives and nothing stored is
	/// empty.
	#[cfg(test)]
	pub(super) fn assert_counted(&self) {
		self.balances.assert_tidy();
		let mut counted: BTreeMap<AssetKind, u128> = BTreeMap::new();
		for ((_, asset), balance) in self.balances.iter() {
			*counted.entry(asset).or_insert(0) += balance.available + balance.locked;
		}
		for ((_, asset), amount) in &self.accrued {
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
		if balances.values().any(|balance| balance.available > 0) {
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
			balances: Balances::from_stored(balances),
			accrued,
			totals,
			free: Vec::new(),
		})
	}
}

#[cfg(test)]
mod tests {
	use super::{super::balances::Balance, *};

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

	/// Parts that cannot be one amount are an error, never a smaller amount.
	#[test]
	fn available_does_not_hide_an_overflow() {
		let (account, asset) = (AccountId([1; 20]), AssetKind::Native);
		let mut pool = Pool {
			free: vec![((account, asset), u128::MAX), ((account, asset), 1)],
			..Pool::default()
		};
		let overflow = BalanceError::Overflow;
		assert_eq!(pool.available(&account, asset), Err(overflow));
		assert_eq!(pool.lock(&account, asset, 5), Err(overflow));
		assert_eq!(pool.locked(&account, asset), 0);
		assert_eq!(pool.sweep(&mut Vec::new(), 0), Err(overflow));
		assert_eq!(pool.free.len(), 2, "both parts are still there");
	}

	/// The parts of a long match are many, the credits few.
	#[test]
	fn the_sweep_makes_room_per_key() {
		let mut pool = Pool::default();
		for n in 0..200 {
			let funds = Funds {
				asset: AssetKind::Native,
				amount: 1,
			};
			pool.attach(&AccountId([n % 2; 20]), funds).unwrap();
		}
		assert_eq!(pool.free.len(), 200);
		let mut returns = Vec::new();
		pool.sweep(&mut returns, 3).unwrap();
		assert_eq!(returns.len(), 2);
		assert!(returns.capacity() < 10, "{}", returns.capacity());
	}

	/// What the sweep could not send is still in the state, and what it sent is not.
	#[test]
	fn a_failed_sweep_loses_nothing() {
		let (sent, stuck) = (AssetKind::Native, AssetKind::Asset(1));
		let account = AccountId([1; 20]);
		let mut pool = Pool::default();
		for (asset, amount) in [(stuck, 5), (sent, 3)] {
			pool.attach(&account, Funds { asset, amount }).unwrap();
		}
		pool.totals.insert(stuck, 4);
		let mut returns = Vec::new();
		assert!(pool.sweep(&mut returns, 0).is_err());
		assert_eq!(returns.len(), 1);
		pool.keep_free().unwrap();
		pool.assert_nothing_free();
		let left: Vec<_> = pool.balances.iter().collect();
		let balance = Balance {
			available: 5,
			locked: 0,
		};
		assert_eq!(left, [((account, stuck), balance)]);
	}

	/// The parts of one key add up, for a lock and for the sweep, whatever lies between them.
	#[test]
	fn parts_of_one_key_are_one_balance() {
		let (a, b) = (AccountId([1; 20]), AccountId([2; 20]));
		let (native, other) = (AssetKind::Native, AssetKind::Asset(1));
		let mut pool = Pool::default();
		for (account, asset, amount) in [
			(b, native, 3),
			(a, other, 7),
			(b, native, 4),
			(a, native, 1),
		] {
			pool.attach(&account, Funds { asset, amount }).unwrap();
		}
		assert_eq!(pool.available(&b, native), Ok(7));
		let before = pool.clone();
		assert_eq!(
			pool.lock(&b, native, 8),
			Err(BalanceError::InsufficientAvailable)
		);
		assert_eq!(pool, before, "an error changes nothing");
		pool.lock(&b, native, 5).unwrap();
		pool.lock(&a, native, 1).unwrap();
		assert_eq!(
			(pool.available(&b, native), pool.locked(&b, native)),
			(Ok(2), 5)
		);
		pool.unlock(&b, native, 1).unwrap();
		let mut returns = Vec::new();
		pool.sweep(&mut returns, 0).unwrap();
		let credit = |account, asset, amount| Return::Credit {
			account,
			asset,
			amount,
		};
		assert_eq!(returns, [credit(a, other, 7), credit(b, native, 3)]);
		pool.assert_swept();
	}
}
