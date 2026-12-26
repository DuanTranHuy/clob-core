//! `Returns`: what the matchers send back, applied once per matcher record.

use super::{Ledger, LedgerError, Step};
use crate::Returns;
use clob_engine_core::{BalanceError, GroupId, Return};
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
	/// takes no seq, so call it directly only for returns that belong to the record just applied,
	/// as `Fused` does. An error leaves the ledger as it was.
	pub(crate) fn receive(&mut self, returns: &Returns) -> Result<Step, LedgerError> {
		let applied = self.applied(returns.from);
		if returns.first <= applied {
			return Err(LedgerError::StaleReturns {
				from: returns.from,
				applied,
				first: returns.first,
			});
		}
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
			if open == 0 {
				self.open_legs.remove(&key);
			} else {
				self.open_legs.insert(key, open);
			}
		}
		self.applied.insert(returns.from, returns.last);
		self.released(&returns.released)
	}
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
