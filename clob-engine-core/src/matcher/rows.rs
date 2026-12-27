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
use std::{
	collections::{btree_map::Entry, BTreeMap, BTreeSet},
	iter,
};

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
	/// Each row is an allocation of its own, so that moving it out of the map and making room for
	/// others beside it are cheap. `None` is the place of a row that [`Rows::take`] moved out.
	rows: BTreeMap<AccountId, Option<Box<Row>>>,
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
		// All three are sorted by account, so they are read side by side, and the rows come out in
		// their order.
		let mut balances = balances.into_iter().peekable();
		let mut ids = ids.into_iter().peekable();
		let mut nonces = nonces.into_iter().peekable();
		let mut sizes = Sizes::default();
		let rows = iter::from_fn(|| {
			let next = [
				balances.peek().map(|((account, _), _)| *account),
				ids.peek().map(|(account, _)| *account),
				nonces.peek().map(|((account, _), _)| *account),
			];
			let next = next.into_iter().flatten().min()?;
			let mut row = Box::<Row>::default();
			while let Some(((_, asset), balance)) =
				balances.next_if(|((account, _), _)| *account == next)
			{
				row.balances.set(asset, balance);
			}
			while let Some((_, id)) = ids.next_if(|(account, _)| *account == next) {
				row.ids.set(id, ());
			}
			while let Some(((_, nonce), id)) = nonces.next_if(|((account, _), _)| *account == next)
			{
				row.nonces.set(nonce, id);
			}
			sizes = sizes.plus(row.sizes());
			Some((next, Some(row)))
		});
		let rows = rows.collect();
		Rows { rows, sizes }
	}

	/// The row of `account`, if it has anything.
	pub(super) fn get(&self, account: &AccountId) -> Option<&Row> {
		self.rows.get(account)?.as_deref()
	}

	/// Changes the row of `account`, which is an empty one if none is stored, in one walk of the
	/// map. A row that is empty after it is not kept. What `how` did stays also if it answers
	/// with an error, so it checks before it changes anything.
	pub(super) fn change<T>(&mut self, account: &AccountId, how: impl FnOnce(&mut Row) -> T) -> T {
		match self.rows.entry(*account) {
			Entry::Occupied(mut place) => {
				let row = place.get_mut().get_or_insert_default();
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
					place.insert(Some(Box::new(row)));
				}
				answer
			}
		}
	}

	/// Forgets every account.
	pub(super) fn clear(&mut self) {
		*self = Rows::default();
	}

	/// Moves the row of `account` out, if it has one, and stops counting it. It keeps its place, so
	/// that the map is not rebuilt around it twice. [`Rows::put`] ends it.
	fn take(&mut self, account: &AccountId) -> Option<Box<Row>> {
		let row = self.rows.get_mut(account)?.take()?;
		self.sizes = self.sizes.minus(row.sizes());
		Some(row)
	}

	/// Puts a row back after [`Rows::take`] and counts it again. `placed` says whether there was
	/// one to take. An empty row is not kept.
	fn put(&mut self, account: AccountId, row: Option<Box<Row>>, placed: bool) {
		if let Some(row) = row.filter(|row| !row.is_empty()) {
			self.sizes = self.sizes.plus(row.sizes());
			self.rows.insert(account, Some(row));
		} else if placed {
			self.rows.remove(&account);
		}
	}

	/// Every row, by account.
	fn all(&self) -> impl Iterator<Item = (&AccountId, &Row)> + '_ {
		let rows = self.rows.iter();
		rows.filter_map(|(account, row)| Some((account, row.as_deref()?)))
	}

	/// Every non-zero balance, sorted by `(account, asset)`.
	pub(super) fn balances(&self) -> impl Iterator<Item = ((AccountId, AssetKind), Balance)> + '_ {
		self.all().flat_map(|(account, row)| {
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
		self.all()
			.flat_map(|(account, row)| row.ids.iter().map(|(id, ())| (*account, id)))
	}

	/// Every resting order and stop by its nonce, sorted by `(account, nonce)`.
	pub(super) fn nonces(&self) -> impl Iterator<Item = ((AccountId, u64), OrderId)> + '_ {
		self.all().flat_map(|(account, row)| {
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
		encode_part(
			self.sizes.balances,
			self.all(),
			|row| row.balances.iter(),
			dest,
		);
	}

	/// Encodes the resting orders and stops as [`StoredIds`].
	pub(super) fn encode_ids<O: Output + ?Sized>(&self, dest: &mut O) {
		encode_part(
			self.sizes.ids,
			self.all(),
			|row| row.ids.iter().map(|(id, ())| id),
			dest,
		);
	}

	/// Encodes the resting orders and stops by nonce as [`StoredNonces`].
	pub(super) fn encode_nonces<O: Output + ?Sized>(&self, dest: &mut O) {
		encode_part(self.sizes.nonces, self.all(), |row| row.nonces.iter(), dest);
	}

	/// Every open count that is not 0, by `(account, market)`.
	#[cfg(test)]
	pub(super) fn open_counts(&self) -> BTreeMap<(AccountId, MarketId), u32> {
		let counts = self.all().flat_map(|(account, row)| {
			let slots = row.slots.iter();
			slots.map(|(market, count)| ((*account, market), *count))
		});
		counts.collect()
	}

	/// Panics if an empty row or a zero is stored, or if the entries are miscounted.
	#[cfg(test)]
	pub(super) fn assert_tidy(&self) {
		assert!(self.rows.values().all(Option::is_some), "a row is out");
		assert!(!self.all().any(|(_, row)| row.is_empty()), "an empty row");
		assert!(!self.balances().any(|(_, b)| b.is_zero()), "a zero");
		assert!(self.open_counts().values().all(|n| *n > 0), "a zero count");
		let sizes = self.all().map(|(_, row)| row.sizes());
		assert_eq!(self.sizes, sizes.fold(Sizes::default(), Sizes::plus));
	}
}

/// Encodes a map or a set of the entries that `part` gives of each of `rows`, with the account in
/// front of each. The rows are sorted by account, and there are `count` entries.
fn encode_part<'a, E: Encode, P: Iterator<Item = E>, O: Output + ?Sized>(
	count: usize,
	rows: impl Iterator<Item = (&'a AccountId, &'a Row)>,
	part: impl Fn(&'a Row) -> P,
	dest: &mut O,
) {
	// A map has no more entries than fit `u32`, or it could not be read back. These bytes are the
	// same up to there.
	Compact(count as u64).encode_to(dest);
	// To walk over every account and find nothing would still take its time.
	if count == 0 {
		debug_assert_eq!(rows.flat_map(|(_, row)| part(row)).count(), 0);
		return;
	}
	let mut written = 0usize;
	for (account, row) in rows {
		for entry in part(row) {
			(account, entry).encode_to(dest);
			written = written.wrapping_add(1);
		}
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
	/// The row of `account`; `None` while it has nothing.
	row: Option<Box<Row>>,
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
			row,
		}
	}

	/// Reads the row of `account`, which is an empty one if it has nothing.
	pub(super) fn read<T>(&self, account: &AccountId, how: impl FnOnce(&Row) -> T) -> T {
		let row = if *account == self.account {
			self.row.as_deref()
		} else {
			self.rows.get(account)
		};
		match row {
			Some(row) => how(row),
			None => how(&Row::default()),
		}
	}

	/// Changes the row of `account`. What `how` did stays also if it answers with an error, so it
	/// checks before it changes anything.
	pub(super) fn change<T>(&mut self, account: &AccountId, how: impl FnOnce(&mut Row) -> T) -> T {
		if *account == self.account {
			how(self.row.get_or_insert_default())
		} else {
			self.rows.change(account, how)
		}
	}
}

impl Drop for Held<'_> {
	fn drop(&mut self) {
		let row = self.row.take();
		self.rows.put(self.account, row, self.placed);
	}
}
