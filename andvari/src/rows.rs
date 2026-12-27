//! What the ledger keeps of each account, in one ordered map: all of an account is one row, so
//! one walk by its address finds everything. [`Rows::change`] is the only way to change a row.

use crate::{few::Few, nonce::NonceWindow};
use clob_engine_core::{AccountId, BalanceError};
use clob_primitives::{AssetKind, MarketId};
use scale_codec::{Compact, Encode, Output};
use std::{
	collections::{btree_map::Entry, BTreeMap},
	iter,
};

/// What [`Rows::encode_balances`] writes: every free balance by `(account, asset)`.
pub(crate) type StoredBalances = BTreeMap<(AccountId, AssetKind), u128>;

/// What [`Rows::encode_legs`] writes: every count of open legs by `(account, market)`.
pub(crate) type StoredLegs = BTreeMap<(AccountId, MarketId), u32>;

/// What the ledger keeps of one account.
///
/// The nonces of an account that has left stay for ever, so what it no longer has must not take
/// room beside them: the rest is apart, and there only while it says something.
#[derive(Clone, Debug, Default)]
pub(crate) struct Row {
	/// The nonces it has used; `None` before the first. It is never removed.
	pub(crate) window: Option<NonceWindow>,
	/// What it has. [`Rows::change`] frees an empty one when it is done with the row.
	active: Option<Box<Active>>,
}

/// What an account has that can come to nothing again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Active {
	/// Its free balances, in the asset's smallest units. Zeros are not stored.
	free: Few<AssetKind, u128>,
	/// The orders and stops sent to a matcher that it has not reported finished, per market.
	/// Zeros are not stored.
	legs: Few<MarketId, u32>,
}

impl Active {
	fn is_empty(&self) -> bool {
		self.free.is_empty() && self.legs.is_empty()
	}
}

/// An empty part is the same as none.
impl PartialEq for Row {
	fn eq(&self, other: &Row) -> bool {
		self.window == other.window && self.active() == other.active()
	}
}

impl Eq for Row {}

impl Row {
	fn active(&self) -> Option<&Active> {
		self.active.as_deref().filter(|active| !active.is_empty())
	}

	/// The free balance in `asset`; zero if none is stored.
	pub(crate) fn free(&self, asset: AssetKind) -> u128 {
		let active = self.active.as_ref();
		active
			.and_then(|active| active.free.get(asset).copied())
			.unwrap_or_default()
	}

	/// Every free balance, by asset.
	pub(crate) fn balances(&self) -> impl Iterator<Item = (AssetKind, u128)> + '_ {
		let active = self.active.iter();
		active.flat_map(|active| active.free.iter().map(|(asset, amount)| (asset, *amount)))
	}

	/// The open legs in `market`; zero if none are stored.
	pub(crate) fn legs(&self, market: MarketId) -> u32 {
		let active = self.active.as_ref();
		active
			.and_then(|active| active.legs.get(market).copied())
			.unwrap_or_default()
	}

	/// Every count of open legs, by market.
	pub(crate) fn all_legs(&self) -> impl Iterator<Item = (MarketId, u32)> + '_ {
		let active = self.active.iter();
		active.flat_map(|active| active.legs.iter().map(|(market, open)| (market, *open)))
	}

	/// What the free balance would be after a credit of `amount`.
	pub(crate) fn after_credit(
		&self,
		asset: AssetKind,
		amount: u128,
	) -> Result<u128, BalanceError> {
		self.free(asset)
			.checked_add(amount)
			.ok_or(BalanceError::Overflow)
	}

	/// Adds `amount` to the free balance. On an error nothing changes.
	pub(crate) fn credit(&mut self, asset: AssetKind, amount: u128) -> Result<(), BalanceError> {
		if amount == 0 {
			return Ok(());
		}
		let free = &mut self.active.get_or_insert_default().free;
		if let Some(balance) = free.get_mut(asset) {
			*balance = balance.checked_add(amount).ok_or(BalanceError::Overflow)?;
		} else {
			free.set(asset, amount);
		}
		Ok(())
	}

	/// Takes `amount` off the free balance. On an error nothing changes.
	pub(crate) fn debit(&mut self, asset: AssetKind, amount: u128) -> Result<(), BalanceError> {
		let after = self
			.free(asset)
			.checked_sub(amount)
			.ok_or(BalanceError::InsufficientAvailable)?;
		self.set_free(asset, after);
		Ok(())
	}

	/// Takes `amount` off the free balance, or all of it if that is less, and says how much.
	pub(crate) fn take_up_to(&mut self, asset: AssetKind, amount: u128) -> u128 {
		let free = self.free(asset);
		let taken = free.min(amount);
		self.set_free(asset, free - taken);
		taken
	}

	/// Replaces the free balance.
	pub(crate) fn set_free(&mut self, asset: AssetKind, balance: u128) {
		if balance > 0 {
			let active = self.active.get_or_insert_default();
			active.free.set(asset, balance);
		} else if let Some(active) = &mut self.active {
			active.free.remove(asset);
		}
	}

	/// Replaces the count of open legs.
	pub(crate) fn set_legs(&mut self, market: MarketId, open: u32) {
		if open > 0 {
			let active = self.active.get_or_insert_default();
			active.legs.set(market, open);
		} else if let Some(active) = &mut self.active {
			active.legs.remove(market);
		}
	}

	/// Stores a count of 0, which no record does.
	#[cfg(test)]
	pub(crate) fn store_no_legs(&mut self, market: MarketId) {
		let active = self.active.get_or_insert_default();
		active.legs.set(market, 0);
	}

	/// Frees what holds nothing.
	fn settle(&mut self) {
		if self.active.is_some() && self.active().is_none() {
			self.active = None;
		}
	}

	/// Whether it says no more than having no row.
	fn is_empty(&self) -> bool {
		self.window.is_none() && self.active().is_none()
	}

	fn sizes(&self) -> Sizes {
		let active = self.active.as_ref();
		Sizes {
			balances: active.map_or(0, |active| active.free.iter().len()),
			windows: usize::from(self.window.is_some()),
			legs: active.map_or(0, |active| active.legs.iter().len()),
		}
	}
}

/// How many entries of each encoded collection there are. Each encoding starts with its count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sizes {
	balances: usize,
	windows: usize,
	legs: usize,
}

/// Neither can saturate: every entry counted is in memory, and only what was added is taken off.
impl Sizes {
	fn plus(self, other: Sizes) -> Sizes {
		Sizes {
			balances: self.balances.saturating_add(other.balances),
			windows: self.windows.saturating_add(other.windows),
			legs: self.legs.saturating_add(other.legs),
		}
	}

	fn minus(self, other: Sizes) -> Sizes {
		Sizes {
			balances: self.balances.saturating_sub(other.balances),
			windows: self.windows.saturating_sub(other.windows),
			legs: self.legs.saturating_sub(other.legs),
		}
	}
}

/// Every account that has something, by address. Empty rows are not stored, so equal states
/// have equal rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rows {
	rows: BTreeMap<AccountId, Row>,
	/// What the rows hold together.
	sizes: Sizes,
}

impl Rows {
	/// Takes over what was stored. Refuses a zero balance, which is never written. A zero count of
	/// legs is kept as it is: the caller checks the counts, and does so later.
	pub(crate) fn from_stored(
		balances: StoredBalances,
		windows: BTreeMap<AccountId, NonceWindow>,
		legs: StoredLegs,
	) -> Result<Rows, &'static str> {
		if balances.values().any(|amount| *amount == 0) {
			return Err("a zero balance is stored");
		}
		// All three are sorted by account, so they are read side by side, and the rows come out in
		// their order.
		let mut balances = balances.into_iter().peekable();
		let mut windows = windows.into_iter().peekable();
		let mut legs = legs.into_iter().peekable();
		let mut sizes = Sizes::default();
		let rows = iter::from_fn(|| {
			let next = [
				balances.peek().map(|((account, _), _)| *account),
				windows.peek().map(|(account, _)| *account),
				legs.peek().map(|((account, _), _)| *account),
			];
			let next = next.into_iter().flatten().min()?;
			let mut row = Row::default();
			while let Some(((_, asset), amount)) =
				balances.next_if(|((account, _), _)| *account == next)
			{
				let active = row.active.get_or_insert_default();
				active.free.set(asset, amount);
			}
			row.window = windows
				.next_if(|(account, _)| *account == next)
				.map(|(_, window)| window);
			while let Some(((_, market), open)) = legs.next_if(|((account, _), _)| *account == next)
			{
				let active = row.active.get_or_insert_default();
				active.legs.set(market, open);
			}
			sizes = sizes.plus(row.sizes());
			Some((next, row))
		});
		let rows = rows.collect();
		Ok(Rows { rows, sizes })
	}

	/// The row of `account`, if it has anything.
	pub(crate) fn get(&self, account: &AccountId) -> Option<&Row> {
		self.rows.get(account)
	}

	/// Changes the row of `account`, which is an empty one if none is stored, in one walk of the
	/// map. A row that is empty after it is not kept. What `how` did stays also if it answers
	/// with an error, so it checks before it changes anything.
	///
	/// The rows are borrowed until it returns, so `how` cannot read any of them but the one it is
	/// given.
	pub(crate) fn change<T>(&mut self, account: &AccountId, how: impl FnOnce(&mut Row) -> T) -> T {
		match self.rows.entry(*account) {
			Entry::Occupied(mut place) => {
				let row = place.get_mut();
				let others = self.sizes.minus(row.sizes());
				let answer = how(row);
				row.settle();
				self.sizes = others.plus(row.sizes());
				if row.is_empty() {
					place.remove();
				}
				answer
			}
			Entry::Vacant(place) => {
				let mut row = Row::default();
				let answer = how(&mut row);
				row.settle();
				if !row.is_empty() {
					self.sizes = self.sizes.plus(row.sizes());
					place.insert(row);
				}
				answer
			}
		}
	}

	/// Keeps the nonce windows, drops everything else, and takes these free balances; no key may
	/// come twice.
	pub(crate) fn reset(&mut self, balances: &[(AccountId, AssetKind, u128)]) {
		self.rows.retain(|_, row| {
			let window = row.window.take();
			*row = Row {
				window,
				..Row::default()
			};
			!row.is_empty()
		});
		self.sizes = Sizes {
			windows: self.rows.len(),
			..Sizes::default()
		};
		for (account, asset, amount) in balances {
			self.change(account, |row| row.set_free(*asset, *amount));
		}
	}

	/// Every free balance, sorted by `(account, asset)`.
	pub(crate) fn balances(&self) -> impl Iterator<Item = ((AccountId, AssetKind), u128)> + '_ {
		self.rows.iter().flat_map(|(account, row)| {
			let balances = row.balances();
			balances.map(|(asset, amount)| ((*account, asset), amount))
		})
	}

	/// Every count of open legs, sorted by `(account, market)`.
	pub(crate) fn legs(&self) -> impl Iterator<Item = ((AccountId, MarketId), u32)> + '_ {
		self.rows.iter().flat_map(|(account, row)| {
			let legs = row.all_legs();
			legs.map(|(market, open)| ((*account, market), open))
		})
	}

	/// How many bytes to make room for to encode all of it, by the rule that the codec has for
	/// maps.
	pub(crate) fn size_hint(&self) -> usize {
		let room = |entry: usize, entries: usize| {
			entry
				.saturating_mul(entries)
				.saturating_add(size_of::<u32>())
		};
		let Sizes {
			balances,
			windows,
			legs,
		} = self.sizes;
		room(size_of::<((AccountId, AssetKind), u128)>(), balances)
			.saturating_add(room(size_of::<(AccountId, NonceWindow)>(), windows))
			.saturating_add(room(size_of::<((AccountId, MarketId), u32)>(), legs))
	}

	/// Encodes the free balances as [`StoredBalances`].
	pub(crate) fn encode_balances<O: Output + ?Sized>(&self, dest: &mut O) {
		encode_part(self.sizes.balances, self.rows.iter(), Row::balances, dest);
	}

	/// Encodes the nonce windows as one map by account.
	pub(crate) fn encode_windows<O: Output + ?Sized>(&self, dest: &mut O) {
		encode_part(
			self.sizes.windows,
			self.rows.iter(),
			|row| row.window.iter(),
			dest,
		);
	}

	/// Encodes the counts of open legs as [`StoredLegs`].
	pub(crate) fn encode_legs<O: Output + ?Sized>(&self, dest: &mut O) {
		encode_part(self.sizes.legs, self.rows.iter(), Row::all_legs, dest);
	}

	/// Panics if an empty row or a zero is stored, or if the entries are miscounted.
	#[cfg(test)]
	pub(crate) fn assert_tidy(&self) {
		assert!(!self.rows.values().any(Row::is_empty), "an empty row");
		let mut parts = self.rows.values().filter_map(|row| row.active.as_ref());
		assert!(!parts.any(|part| part.is_empty()), "an empty part");
		assert!(self.balances().all(|(_, amount)| amount > 0), "a zero");
		assert!(self.legs().all(|(_, open)| open > 0), "a zero count");
		let sizes = self.rows.values().map(Row::sizes);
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
