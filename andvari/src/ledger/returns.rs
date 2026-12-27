//! `Returns`: what the matchers send back, applied once per matcher record.

use super::{Ledger, LedgerError, Step};
use crate::Returns;
use clob_engine_core::{AccountId, BalanceError, GroupId, Return};
use clob_primitives::{MarketId, Seq};
use std::collections::{btree_map::Entry, BTreeMap};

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
				.or_insert_with(|| self.available.get(account, *asset));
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
			self.available.set(&account, asset, balance);
		}
		for (key, open) in legs {
			self.set_open_legs(key, open);
		}
		self.applied.insert(returns.from, returns.last);
		self.released(&returns.released)
	}

	/// Does what [`Returns::from_run`] and `receive` do with what group `from` returned for its
	/// one record `seq`, and answers the same, errors included. `Fused` calls it for every
	/// record. A matcher names each key once, so no entry depends on another. Each is checked and
	/// written where it lies, and if one fails, the ones before it are taken back. Entries in any
	/// other order take the long way.
	pub(crate) fn receive_record(
		&mut self,
		from: GroupId,
		seq: Seq,
		returns: &[Return],
	) -> Result<Step, LedgerError> {
		if !is_in_order(returns) {
			let run = Returns::from_run(from, seq, seq, returns.iter().copied())?;
			return run.map_or_else(|| Ok(Step::default()), |run| self.receive(&run));
		}
		let Some(last) = returns.last() else {
			return Ok(Step::default());
		};
		self.check_newer(from, seq)?;
		for (at, item) in returns.iter().enumerate() {
			if let Err(error) = self.take(item) {
				let (taken, _) = returns.split_at(at);
				for item in taken {
					self.give_back(item)?;
				}
				return Err(error);
			}
		}
		self.applied.insert(from, seq);
		match last {
			Return::Released { withdraw_id } => self.released(&[*withdraw_id]),
			_ => Ok(Step::default()),
		}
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

	/// Applies one credit or closed leg count. On an error nothing changes.
	fn take(&mut self, item: &Return) -> Result<(), LedgerError> {
		match item {
			Return::Credit {
				account,
				asset,
				amount,
			} => self.available.credit(account, *asset, *amount)?,
			Return::Closed {
				account,
				market,
				legs,
			} => self.close_legs(account, *market, *legs)?,
			Return::Released { .. } => {}
		}
		Ok(())
	}

	/// Undoes `take`. It cannot fail right after it, since both sums were there before. A balance
	/// or a count that was not stored is not stored again.
	fn give_back(&mut self, item: &Return) -> Result<(), LedgerError> {
		match item {
			Return::Credit {
				account,
				asset,
				amount,
			} => self.available.debit(account, *asset, *amount)?,
			Return::Closed {
				account,
				market,
				legs,
			} => {
				let open = self.open_legs(account, *market).checked_add(*legs);
				self.set_open_legs((*account, *market), open.ok_or(LedgerError::Overflow)?);
			}
			Return::Released { .. } => {}
		}
		Ok(())
	}

	/// Takes `closed` legs off the open ones. On an error nothing changes.
	fn close_legs(
		&mut self,
		account: &AccountId,
		market: MarketId,
		closed: u32,
	) -> Result<(), LedgerError> {
		let too_many = |open| LedgerError::TooManyClosed {
			account: *account,
			market,
			open,
			closed,
		};
		match self.open_legs.entry((*account, market)) {
			Entry::Occupied(mut entry) => {
				let open = *entry.get();
				let left = open.checked_sub(closed).ok_or_else(|| too_many(open))?;
				if left == 0 {
					entry.remove();
				} else {
					entry.insert(left);
				}
				Ok(())
			}
			Entry::Vacant(_) if closed == 0 => Ok(()),
			Entry::Vacant(_) => Err(too_many(0)),
		}
	}

	/// Replaces the count of open legs. A zero is not stored.
	fn set_open_legs(&mut self, key: (AccountId, MarketId), open: u32) {
		if open == 0 {
			self.open_legs.remove(&key);
		} else {
			self.open_legs.insert(key, open);
		}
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
