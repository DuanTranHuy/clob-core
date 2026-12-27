//! What the matcher keeps of each account, in one ordered map: all of an account is one row, so
//! one walk by its address finds everything.

use super::{balances::Balance, few::Few};
use crate::AccountId;
use clob_primitives::AssetKind;
use scale_codec::{Compact, Encode, Output};
use std::collections::{btree_map::Entry, BTreeMap};

/// What the matcher keeps of one account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Row {
	/// Its balances. Zeros are not stored.
	pub(super) balances: Few<AssetKind, Balance>,
}

impl Row {
	/// Whether it says no more than having no row.
	fn is_empty(&self) -> bool {
		self.balances.is_empty()
	}
}

/// Every account that has something, by address. Empty rows are not stored, so equal states
/// have equal rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Rows {
	rows: BTreeMap<AccountId, Row>,
	/// How many balances the rows hold together. The encoding starts with it.
	balances: usize,
}

impl Rows {
	/// The row of `account`, if it has anything.
	pub(super) fn get(&self, account: &AccountId) -> Option<&Row> {
		self.rows.get(account)
	}

	/// Every row, by ascending address.
	pub(super) fn iter(&self) -> impl Iterator<Item = (&AccountId, &Row)> {
		self.rows.iter()
	}

	/// Changes the row of `account`, which is an empty one if none is stored, in one walk of the
	/// map. A row that is empty after it is not kept. What `how` did stays also if it answers
	/// with an error, so it checks before it changes anything.
	pub(super) fn change<T>(&mut self, account: &AccountId, how: impl FnOnce(&mut Row) -> T) -> T {
		match self.rows.entry(*account) {
			Entry::Occupied(mut place) => {
				let answer = counted(&mut self.balances, place.get_mut(), how);
				if place.get().is_empty() {
					place.remove();
				}
				answer
			}
			Entry::Vacant(place) => {
				let mut row = Row::default();
				let answer = counted(&mut self.balances, &mut row, how);
				if !row.is_empty() {
					place.insert(row);
				}
				answer
			}
		}
	}

	/// How many bytes to make room for, by the rule that the codec has for a map.
	pub(super) fn balances_size_hint(&self) -> usize {
		size_of::<((AccountId, AssetKind), Balance)>()
			.saturating_mul(self.balances)
			.saturating_add(size_of::<u32>())
	}

	/// Encodes the balances as a map from `(account, asset)` to [`Balance`].
	pub(super) fn encode_balances<O: Output + ?Sized>(&self, dest: &mut O) {
		// A map has no more entries than fit `u32`, or it could not be read back. These bytes are
		// the same up to there.
		Compact(self.balances as u64).encode_to(dest);
		for (account, row) in &self.rows {
			for (asset, balance) in row.balances.iter() {
				((account, asset), balance).encode_to(dest);
			}
		}
	}

	/// Panics if an empty row or a zero is stored, or if the balances are miscounted.
	#[cfg(test)]
	pub(super) fn assert_tidy(&self) {
		assert!(!self.rows.values().any(Row::is_empty), "an empty row");
		let mut balances = self.rows.values().flat_map(|row| row.balances.iter());
		assert!(!balances.any(|(_, balance)| balance.is_zero()), "a zero");
		let counted: usize = self.rows.values().map(|r| r.balances.iter().len()).sum();
		assert_eq!(self.balances, counted);
	}
}

/// Changes `row` and keeps `balances`, the count of all rows, right.
fn counted<T>(balances: &mut usize, row: &mut Row, how: impl FnOnce(&mut Row) -> T) -> T {
	let before = row.balances.iter().len();
	let answer = how(row);
	// Neither can saturate: the count includes `before`, and every balance counted is in memory.
	*balances = balances
		.saturating_sub(before)
		.saturating_add(row.balances.iter().len());
	answer
}
