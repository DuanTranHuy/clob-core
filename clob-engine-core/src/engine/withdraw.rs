//! Withdraw requests and their outcome on chain.

use super::{CoreError, Engine, Payout};
use crate::{AccountId, CancelReason, Output};
use clob_primitives::{AssetKind, WithdrawId};

impl Engine {
	/// Answers a request. If `available` is short, cancels the account's orders and stops
	/// that lock the asset, newest first, until it covers `amount`. Pays `min(amount, available)`,
	/// which is zero only if nothing can be freed, and debits it now so it cannot be traded
	/// while the batch settles.
	pub(super) fn withdraw_requested(
		&mut self,
		id: WithdrawId,
		who: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<Vec<Output>, CoreError> {
		if self.payouts.contains_key(&id) {
			return Err(CoreError::DuplicateWithdrawal(id));
		}
		let mut out = Vec::new();
		for order_id in self.orders_locking(who, asset)? {
			if self.balances.get(who, asset).available >= amount {
				break;
			}
			out.push(self.cancel_open(order_id, CancelReason::Withdraw)?);
		}
		let paid = amount.min(self.balances.get(who, asset).available);
		if paid > 0 {
			self.balances.debit(who, asset, paid)?;
			self.payouts.insert(
				id,
				Payout {
					who: *who,
					asset,
					amount: paid,
				},
			);
		}
		out.push(Output::WithdrawAnswered {
			id,
			account: *who,
			asset,
			requested: amount,
			paid,
		});
		Ok(out)
	}

	/// The payout happened; forget it.
	pub(super) fn withdrawn(&mut self, id: WithdrawId) -> Result<(), CoreError> {
		self.payouts
			.remove(&id)
			.map(|_| ())
			.ok_or(CoreError::UnknownWithdrawal(id))
	}

	/// The pallet credited the `Ledger` back; do the same.
	pub(super) fn withdraw_failed(&mut self, id: WithdrawId) -> Result<(), CoreError> {
		let payout = self
			.payouts
			.remove(&id)
			.ok_or(CoreError::UnknownWithdrawal(id))?;
		self.balances
			.credit(&payout.who, payout.asset, payout.amount)?;
		Ok(())
	}
}
