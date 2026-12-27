//! Free balances per account and asset: money no order holds and no withdrawal has taken.

use crate::rows::Rows;
use clob_engine_core::AccountId;
use clob_primitives::AssetKind;
use std::fmt;

/// Every free balance of a [`Ledger`](crate::Ledger), to read, in the asset's smallest units.
/// `==` compares the balances and nothing else of the two ledgers.
#[derive(Clone, Copy)]
pub struct Available<'a> {
	rows: &'a Rows,
}

impl<'a> Available<'a> {
	pub(crate) fn new(rows: &'a Rows) -> Available<'a> {
		Available { rows }
	}

	/// The free balance of `account` in `asset`; zero if none is stored.
	pub fn get(&self, account: &AccountId, asset: AssetKind) -> u128 {
		self.rows.get(account).map_or(0, |row| row.free(asset))
	}

	/// Every free balance as `(account, asset, amount)`, sorted by `(account, asset)`. Zeros are
	/// not among them.
	pub fn iter(&self) -> impl Iterator<Item = (AccountId, AssetKind, u128)> + 'a {
		self.rows
			.balances()
			.map(|((account, asset), amount)| (account, asset, amount))
	}
}

impl PartialEq for Available<'_> {
	fn eq(&self, other: &Self) -> bool {
		self.iter().eq(other.iter())
	}
}

impl Eq for Available<'_> {}

impl fmt::Debug for Available<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_list().entries(self.iter()).finish()
	}
}
