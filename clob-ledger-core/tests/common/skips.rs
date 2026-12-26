//! What an emergency withdrawal lets differ from 0.2.1.

use clob_engine_core::AccountId;
use clob_ledger_core::{Input, Record};
use clob_primitives::WithdrawId;
use std::collections::BTreeSet;

/// The accounts that took an emergency withdrawal in this freeze, and the withdraw requests they
/// sent after it. 0.2.1 cancels what locks the asset at once and the split leaves it to the next
/// epoch, so until then these accounts have other orders and money there, and such a request may
/// be paid by one side only. Everything else must match, and from the next `Unfrozen` on these
/// must match again.
#[derive(Default)]
pub struct Skips {
	accounts: BTreeSet<AccountId>,
	requests: BTreeSet<WithdrawId>,
}

impl Skips {
	/// Takes note of a record that was applied.
	pub fn note(&mut self, record: &Record) {
		match record.input {
			Input::EmergencyWithdrawn { who, .. } => {
				self.accounts.insert(who);
			}
			Input::WithdrawRequested { id, who, .. } if self.accounts.contains(&who) => {
				self.requests.insert(id);
			}
			Input::Unfrozen { .. } => *self = Skips::default(),
			_ => {}
		}
	}

	pub fn is_empty(&self) -> bool {
		self.accounts.is_empty()
	}

	pub fn account(&self, account: &AccountId) -> bool {
		self.accounts.contains(account)
	}

	pub fn request(&self, id: WithdrawId) -> bool {
		self.requests.contains(&id)
	}

	/// The `Debug` text of `outputs` without those about a skipped account. Both sides write the
	/// same text, and no output of a frozen exchange names two accounts.
	pub fn text<O: std::fmt::Debug>(&self, outputs: &[O]) -> String {
		let names: Vec<_> = self.accounts.iter().map(|a| format!("{a:?}")).collect();
		let kept: Vec<_> = outputs
			.iter()
			.map(|output| format!("{output:?}"))
			.filter(|text| !names.iter().any(|name| text.contains(name)))
			.collect();
		format!("[{}]", kept.join(", "))
	}
}
