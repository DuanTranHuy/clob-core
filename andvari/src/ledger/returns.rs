//! `Returns`: what the matchers send back, applied once per matcher record.

use super::{Ledger, LedgerError, Step};
use crate::{rows::Row, Returns};
use clob_engine_core::{AccountId, BalanceError, GroupId, Return};
use clob_primitives::Seq;
use std::collections::BTreeMap;

impl Ledger {
	/// The seq of the last record of matcher group `from` whose returns are applied; 0 before
	/// the first.
	pub fn applied(&self, from: GroupId) -> Seq {
		self.applied.get(&from).copied().unwrap_or_default()
	}

	/// Adds the credits to the free balances, takes the finished legs off the open ones, and
	/// moves the group's watermark to `returns.last`. Then the released withdraw request, if it
	/// still waits, is answered, or the next group is asked. `Input::Returns` does this too. It
	/// takes no seq, so call it directly only for returns that belong to the record just applied.
	/// An error leaves the ledger as it was.
	pub(crate) fn receive(&mut self, returns: &Returns) -> Result<Step, LedgerError> {
		self.check_newer(returns.from, returns.first)?;
		// Such a run could take the watermark back.
		if returns.last < returns.first {
			return Err(LedgerError::InvalidRun {
				first: returns.first,
				last: returns.last,
			});
		}
		returns.check_released()?;
		// A run may name a key more than once, so each entry is checked against the ones before
		// it, and nothing is written until all of them pass.
		let mut balances = BTreeMap::new();
		for (account, asset, amount) in &returns.credits {
			let balance = balances
				.entry((*account, *asset))
				.or_insert_with(|| self.available(account, *asset));
			*balance = balance.checked_add(*amount).ok_or(BalanceError::Overflow)?;
		}
		let mut legs = BTreeMap::new();
		for (account, market, closed) in &returns.closed {
			let open = legs
				.entry((*account, *market))
				.or_insert_with(|| self.open_legs(account, *market));
			*open = open
				.checked_sub(*closed)
				.ok_or(LedgerError::TooManyClosed {
					account: *account,
					market: *market,
					open: *open,
					closed: *closed,
				})?;
		}
		for ((account, asset), balance) in balances {
			self.rows
				.change(&account, |row| row.set_free(asset, balance));
		}
		for ((account, market), open) in legs {
			self.rows.change(&account, |row| row.set_legs(market, open));
		}
		self.applied.insert(returns.from, returns.last);
		Ok(self.released(&returns.released))
	}

	/// Does what [`Returns::from_run`] and `receive` do with what group `from` returned for its
	/// one record `seq`, and answers the same, errors included. `Fused` calls it for every
	/// record. A matcher names each key once and in order, so all entries of an account can be
	/// checked and written where they lie, in one walk to its row. If one does not fit, all before
	/// it are taken back and the long way finds the answer. Entries in any other order take the
	/// long way at once.
	pub(crate) fn receive_record(
		&mut self,
		from: GroupId,
		seq: Seq,
		returns: &[Return],
	) -> Result<Step, LedgerError> {
		if is_in_order(returns) {
			let Some(last) = returns.last() else {
				return Ok(Step::default());
			};
			self.check_newer(from, seq)?;
			if self.take_all(returns)? {
				self.applied.insert(from, seq);
				return Ok(match last {
					Return::Released { withdraw_id } => self.released(&[*withdraw_id]),
					_ => Step::default(),
				});
			}
		}
		let run = Returns::from_run(from, seq, seq, returns.iter().copied())?;
		run.map_or_else(|| Ok(Step::default()), |run| self.receive(&run))
	}

	/// Applies `returns`, which are in order, or says `false` and leaves everything as it was.
	///
	/// The credits and the closed legs are each sorted by account, so the two are read side by
	/// side, account by account. That is not the order in which they are checked for an error, so
	/// it does not say which one failed.
	fn take_all(&mut self, returns: &[Return]) -> Result<bool, LedgerError> {
		let is_credit = |item: &Return| matches!(item, Return::Credit { .. });
		let (credits, others) = returns.split_at(returns.partition_point(is_credit));
		let (mut credits_left, mut others_left) = (credits, others);
		let mut fits = true;
		while fits {
			let next = [credits_left.first(), others_left.first()];
			let Some(account) = next.into_iter().flatten().filter_map(account_of).min() else {
				break;
			};
			fits = self.rows.change(&account, |row| {
				take_of(&account, row, &mut credits_left)
					&& take_of(&account, row, &mut others_left)
			});
		}
		if !fits {
			let taken = |all: &[Return], left: &[Return]| all.len().saturating_sub(left.len());
			let credits = credits.iter().take(taken(credits, credits_left));
			let others = others.iter().take(taken(others, others_left));
			for item in credits.chain(others) {
				self.give_back(item)?;
			}
		}
		Ok(fits)
	}

	/// Refuses returns of `from` that start at `first` if that record is applied already.
	fn check_newer(&self, from: GroupId, first: Seq) -> Result<(), LedgerError> {
		let applied = self.applied(from);
		if first <= applied {
			return Err(LedgerError::StaleReturns {
				from,
				applied,
				first,
			});
		}
		Ok(())
	}

	/// Undoes `take`. It cannot fail after it, since both sums were there before. A balance, a
	/// count, or a row that was not stored is not stored again.
	fn give_back(&mut self, item: &Return) -> Result<(), LedgerError> {
		match item {
			Return::Credit {
				account,
				asset,
				amount,
			} => self
				.rows
				.change(account, |row| row.debit(*asset, *amount))?,
			Return::Closed {
				account,
				market,
				legs,
			} => self.rows.change(account, |row| {
				let open = row.legs(*market).checked_add(*legs);
				row.set_legs(*market, open.ok_or(LedgerError::Overflow)?);
				Ok::<_, LedgerError>(())
			})?,
			Return::Released { .. } => {}
		}
		Ok(())
	}
}

/// The account of a credit or a closed leg count.
fn account_of(item: &Return) -> Option<AccountId> {
	match item {
		Return::Credit { account, .. } | Return::Closed { account, .. } => Some(*account),
		Return::Released { .. } => None,
	}
}

/// Applies the entries at the front of `items` that are of `account` to its `row` and takes them
/// off `items`. Stops at one that does not fit and says `false`; that one changes nothing.
fn take_of(account: &AccountId, row: &mut Row, items: &mut &[Return]) -> bool {
	while let Some((item, rest)) = items.split_first() {
		if account_of(item) != Some(*account) {
			break;
		}
		if !take(row, item) {
			return false;
		}
		*items = rest;
	}
	true
}

/// Applies one credit or closed leg count to the row of its account. If it does not fit, nothing
/// changes and the answer is `false`.
fn take(row: &mut Row, item: &Return) -> bool {
	match item {
		Return::Credit { asset, amount, .. } => row.credit(*asset, *amount).is_ok(),
		Return::Closed { market, legs, .. } => match row.legs(*market).checked_sub(*legs) {
			Some(left) => {
				row.set_legs(*market, left);
				true
			}
			None => false,
		},
		Return::Released { .. } => true,
	}
}

/// Whether these are in the order a matcher returns them for one record: credits, then closed
/// legs, each with its keys strictly ascending, then at most one released request.
pub(super) fn is_in_order(returns: &[Return]) -> bool {
	returns.windows(2).all(|pair| match pair {
		[Return::Credit {
			account: a,
			asset: x,
			..
		}, Return::Credit {
			account: b,
			asset: y,
			..
		}] => (a, x) < (b, y),
		[Return::Closed {
			account: a,
			market: x,
			..
		}, Return::Closed {
			account: b,
			market: y,
			..
		}] => (a, x) < (b, y),
		[Return::Credit { .. }, _] | [Return::Closed { .. }, Return::Released { .. }] => true,
		_ => false,
	})
}

impl Returns {
	/// Packs what group `from` returned over its records `first` to `last`, each kind in the
	/// order given. `None` if they returned nothing, so there is nothing to journal.
	///
	/// The caller ends a run at the first record that returns a [`Return::Released`] and starts
	/// the next run after it. A run with a second one is an error, as the ledger would refuse it.
	pub fn from_run(
		from: GroupId,
		first: Seq,
		last: Seq,
		run: impl IntoIterator<Item = Return>,
	) -> Result<Option<Returns>, LedgerError> {
		let mut returns = Returns {
			from,
			first,
			last,
			credits: Vec::new(),
			closed: Vec::new(),
			released: Vec::new(),
		};
		for item in run {
			match item {
				Return::Credit {
					account,
					asset,
					amount,
				} => returns.credits.push((account, asset, amount)),
				Return::Closed {
					account,
					market,
					legs,
				} => returns.closed.push((account, market, legs)),
				Return::Released { withdraw_id } => returns.released.push(withdraw_id),
			}
		}
		returns.check_released()?;
		let is_empty =
			returns.credits.is_empty() && returns.closed.is_empty() && returns.released.is_empty();
		Ok((!is_empty).then_some(returns))
	}

	/// Refuses more than one released request: two could both ask the same group next, from one
	/// ledger record, and a group takes one message per record.
	fn check_released(&self) -> Result<(), LedgerError> {
		match self.released.len() {
			0 | 1 => Ok(()),
			released => Err(LedgerError::TooManyReleased {
				from: self.from,
				released,
			}),
		}
	}
}
