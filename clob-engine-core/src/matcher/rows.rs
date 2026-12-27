//! What the matcher keeps of each account, in one ordered map: all of an account is one row, so
//! one walk by its address finds everything. While a record applies, [`Held`] has the row of the
//! account it is about, and is the only way to any row.

use super::{
	balances::{Balance, StoredBalances},
	few::Few,
	index::Index,
};
use crate::{AccountId, OrderId};
use clob_primitives::{AssetKind, MarketId};
use scale_codec::{Compact, Encode, Output};
use std::collections::{btree_map::Entry, BTreeMap, BTreeSet};

/// What [`Rows::encode_ids`] writes: every resting order and stop as `(account, id)`.
pub(super) type StoredIds = BTreeSet<(AccountId, OrderId)>;

/// What [`Rows::encode_nonces`] writes: the same by `(account, nonce)`.
pub(super) type StoredNonces = BTreeMap<(AccountId, u64), OrderId>;

/// What the matcher keeps of one account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Row {
	/// Its balances. Zeros are not stored.
	pub(super) balances: Few<AssetKind, Balance>,
	/// How many cap slots it holds in each market: `ids` grouped by market. Zeros are not stored.
	/// Derived, so it is left out of the encoding.
	pub(super) slots: Few<MarketId, u32>,
	/// Its resting orders and stops. The two share one id sequence.
	pub(super) ids: Index<()>,
	/// The same by the nonce they were placed with.
	pub(super) nonces: Index<OrderId>,
}

impl Row {
	/// Whether it says no more than having no row.
	fn is_empty(&self) -> bool {
		self.balances.is_empty()
			&& self.slots.is_empty()
			&& self.ids.is_empty()
			&& self.nonces.is_empty()
	}

	fn sizes(&self) -> Sizes {
		Sizes {
			balances: self.balances.iter().len(),
			ids: self.ids.len(),
			nonces: self.nonces.len(),
		}
	}
}

/// How many entries of each encoded collection there are. Each encoding starts with its count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sizes {
	balances: usize,
	ids: usize,
	nonces: usize,
}

/// Neither can saturate: every entry counted is in memory, and only what was added is taken off.
impl Sizes {
	fn plus(self, other: Sizes) -> Sizes {
		Sizes {
			balances: self.balances.saturating_add(other.balances),
			ids: self.ids.saturating_add(other.ids),
			nonces: self.nonces.saturating_add(other.nonces),
		}
	}

	fn minus(self, other: Sizes) -> Sizes {
		Sizes {
			balances: self.balances.saturating_sub(other.balances),
			ids: self.ids.saturating_sub(other.ids),
			nonces: self.nonces.saturating_sub(other.nonces),
		}
	}
}

/// Every account that has something, by address. Empty rows are not stored, so equal states
/// have equal rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Rows {
	rows: BTreeMap<AccountId, Row>,
	/// What the rows hold together.
	sizes: Sizes,
}

impl Rows {
	/// Takes over what was stored. The caller has checked that no balance is zero. The open counts
	/// are not among it: the caller adds them.
	pub(super) fn from_stored(
		balances: StoredBalances,
		ids: StoredIds,
		nonces: StoredNonces,
	) -> Rows {
		let mut rows = Rows::default();
		for ((account, asset), balance) in balances {
			rows.change(&account, |row| row.balances.set(asset, balance));
		}
		for (account, id) in ids {
			rows.change(&account, |row| row.ids.set(id, ()));
		}
		for ((account, nonce), id) in nonces {
			rows.change(&account, |row| row.nonces.set(nonce, id));
		}
		rows
	}

	/// The row of `account`, if it has anything.
	pub(super) fn get(&self, account: &AccountId) -> Option<&Row> {
		self.rows.get(account)
	}

	/// Changes the row of `account`, which is an empty one if none is stored, in one walk of the
	/// map. A row that is empty after it is not kept. What `how` did stays also if it answers
	/// with an error, so it checks before it changes anything.
	pub(super) fn change<T>(&mut self, account: &AccountId, how: impl FnOnce(&mut Row) -> T) -> T {
		match self.rows.entry(*account) {
			Entry::Occupied(mut place) => {
				let row = place.get_mut();
				let others = self.sizes.minus(row.sizes());
				let answer = how(row);
				self.sizes = others.plus(row.sizes());
				if row.is_empty() {
					place.remove();
				}
				answer
			}
			Entry::Vacant(place) => {
				let mut row = Row::default();
				let answer = how(&mut row);
				if !row.is_empty() {
					self.sizes = self.sizes.plus(row.sizes());
					place.insert(row);
				}
				answer
			}
		}
	}

	/// Forgets every account.
	pub(super) fn clear(&mut self) {
		*self = Rows::default();
	}

	/// Moves the row of `account` out, if it has one, and stops counting it. An empty row keeps
	/// its place, so that the map is not rebuilt around it twice. [`Rows::put`] ends it.
	fn take(&mut self, account: &AccountId) -> Option<Row> {
		let row = std::mem::take(self.rows.get_mut(account)?);
		self.sizes = self.sizes.minus(row.sizes());
		Some(row)
	}

	/// Puts a row back after [`Rows::take`] and counts it again. `placed` says whether there was
	/// one to take. An empty row is not kept.
	fn put(&mut self, account: AccountId, row: Row, placed: bool) {
		if !row.is_empty() {
			self.sizes = self.sizes.plus(row.sizes());
			self.rows.insert(account, row);
		} else if placed {
			self.rows.remove(&account);
		}
	}

	/// Every non-zero balance, sorted by `(account, asset)`.
	pub(super) fn balances(&self) -> impl Iterator<Item = ((AccountId, AssetKind), Balance)> + '_ {
		self.rows.iter().flat_map(|(account, row)| {
			let balances = row.balances.iter();
			balances.map(|(asset, balance)| ((*account, asset), *balance))
		})
	}

	/// Every non-zero locked balance, sorted by `(account, asset)`.
	pub(super) fn locks(&self) -> impl Iterator<Item = (AccountId, AssetKind, u128)> + '_ {
		self.balances()
			.filter(|(_, balance)| balance.locked > 0)
			.map(|((account, asset), balance)| (account, asset, balance.locked))
	}

	/// Every resting order and stop, sorted by `(account, id)`.
	pub(super) fn ids(&self) -> impl Iterator<Item = (AccountId, OrderId)> + '_ {
		self.rows
			.iter()
			.flat_map(|(account, row)| row.ids.iter().map(|(id, ())| (*account, id)))
	}

	/// Every resting order and stop by its nonce, sorted by `(account, nonce)`.
	pub(super) fn nonces(&self) -> impl Iterator<Item = ((AccountId, u64), OrderId)> + '_ {
		self.rows.iter().flat_map(|(account, row)| {
			let nonces = row.nonces.iter();
			nonces.map(|(nonce, id)| ((*account, nonce), id))
		})
	}

	/// How many bytes to make room for to encode all of it, by the rule that the codec has for
	/// maps and sets.
	pub(super) fn size_hint(&self) -> usize {
		let room = |entry: usize, entries: usize| {
			entry
				.saturating_mul(entries)
				.saturating_add(size_of::<u32>())
		};
		room(
			size_of::<((AccountId, AssetKind), Balance)>(),
			self.sizes.balances,
		)
		.saturating_add(room(size_of::<(AccountId, OrderId)>(), self.sizes.ids))
		.saturating_add(room(
			size_of::<((AccountId, u64), OrderId)>(),
			self.sizes.nonces,
		))
	}

	/// Encodes the balances as [`StoredBalances`].
	pub(super) fn encode_balances<O: Output + ?Sized>(&self, dest: &mut O) {
		encode_entries(self.sizes.balances, self.balances(), dest);
	}

	/// Encodes the resting orders and stops as [`StoredIds`].
	pub(super) fn encode_ids<O: Output + ?Sized>(&self, dest: &mut O) {
		encode_entries(self.sizes.ids, self.ids(), dest);
	}

	/// Encodes the resting orders and stops by nonce as [`StoredNonces`].
	pub(super) fn encode_nonces<O: Output + ?Sized>(&self, dest: &mut O) {
		encode_entries(self.sizes.nonces, self.nonces(), dest);
	}

	/// Every open count that is not 0, by `(account, market)`.
	#[cfg(test)]
	pub(super) fn open_counts(&self) -> BTreeMap<(AccountId, MarketId), u32> {
		let counts = self.rows.iter().flat_map(|(account, row)| {
			let slots = row.slots.iter();
			slots.map(|(market, count)| ((*account, market), *count))
		});
		counts.collect()
	}

	/// Panics if an empty row or a zero is stored, or if the entries are miscounted.
	#[cfg(test)]
	pub(super) fn assert_tidy(&self) {
		assert!(!self.rows.values().any(Row::is_empty), "an empty row");
		assert!(!self.balances().any(|(_, b)| b.is_zero()), "a zero");
		assert!(self.open_counts().values().all(|n| *n > 0), "a zero count");
		let sizes = self.rows.values().map(Row::sizes);
		assert_eq!(self.sizes, sizes.fold(Sizes::default(), Sizes::plus));
	}
}

/// Encodes a map or a set of these `entries`, which are `count` and sorted.
fn encode_entries<E: Encode, O: Output + ?Sized>(
	count: usize,
	entries: impl Iterator<Item = E>,
	dest: &mut O,
) {
	// A map has no more entries than fit `u32`, or it could not be read back. These bytes are the
	// same up to there.
	Compact(count as u64).encode_to(dest);
	let mut written = 0usize;
	for entry in entries {
		entry.encode_to(dest);
		written = written.wrapping_add(1);
	}
	debug_assert_eq!(written, count, "the entries are miscounted");
}

/// The rows while a record applies, with the row of the account that acts moved out of the map: the
/// many steps that touch it do not walk to it again. Another account is one walk per step.
///
/// It borrows the rows mutably and gives out neither them nor any part of a row, so while it lives
/// no code can come to the place that the held row left. Dropping it puts the row back, however
/// the record ends.
#[derive(Debug)]
pub(super) struct Held<'a> {
	rows: &'a mut Rows,
	account: AccountId,
	/// The row of `account`.
	row: Row,
	/// Whether the map has a place for it.
	placed: bool,
}

impl<'a> Held<'a> {
	/// Moves the row of `account` out of `rows`.
	pub(super) fn new(rows: &'a mut Rows, account: AccountId) -> Held<'a> {
		let row = rows.take(&account);
		Held {
			rows,
			account,
			placed: row.is_some(),
			row: row.unwrap_or_default(),
		}
	}

	/// Reads the row of `account`, which is an empty one if it has nothing.
	pub(super) fn read<T>(&self, account: &AccountId, how: impl FnOnce(&Row) -> T) -> T {
		if *account == self.account {
			return how(&self.row);
		}
		match self.rows.get(account) {
			Some(row) => how(row),
			None => how(&Row::default()),
		}
	}

	/// Changes the row of `account`. What `how` did stays also if it answers with an error, so it
	/// checks before it changes anything.
	pub(super) fn change<T>(&mut self, account: &AccountId, how: impl FnOnce(&mut Row) -> T) -> T {
		if *account == self.account {
			how(&mut self.row)
		} else {
			self.rows.change(account, how)
		}
	}
}

impl Drop for Held<'_> {
	fn drop(&mut self) {
		let row = std::mem::take(&mut self.row);
		self.rows.put(self.account, row, self.placed);
	}
}
