//! `Message::Cancel` and `Message::CancelAll`, and cancelling orders on the matcher's own
//! initiative. The ledger already checked the signer and the nonce.

use super::{Matcher, MatcherError};
use crate::{lock::lock_of, CancelAll, CancelOrder, CancelReason, CancelTarget, OrderId, Output};

impl Matcher {
	/// Cancels the targeted order if it is open, owned by the account, and in the market.
	/// Anything else is a `CancelRejected` that reveals nothing about other accounts.
	pub(super) fn cancel(&mut self, cancel: &CancelOrder) -> Result<Vec<Output>, MatcherError> {
		let output = match self.cancel_target(cancel) {
			Some(id) => self.cancel_open(id, CancelReason::User)?,
			None => Output::CancelRejected {
				account: cancel.account,
				target: cancel.target,
				reason: None,
			},
		};
		Ok(vec![output])
	}

	/// The open order that `cancel` names by its id or by the nonce it was placed with.
	/// `None` if it is not open, not the account's, or not in the market: a
	/// [`Message::Cancel`](crate::Message::Cancel) would answer `CancelRejected`. Reads
	/// neither the signer nor a clock.
	pub fn cancel_target(&self, cancel: &CancelOrder) -> Option<OrderId> {
		let id = match cancel.target {
			CancelTarget::Id(id) => id,
			CancelTarget::Nonce(nonce) => *self.by_nonce.get(&(cancel.account, nonce))?,
		};
		let order = self.orders.get(&id)?;
		(order.account == cancel.account && order.market == cancel.market).then_some(id)
	}

	/// Cancels every open order of the account in scope, in ascending id, then summarises. It
	/// is one record and one step: nothing of another account's lands between two of its
	/// cancels, so no order it covers can trade first and none placed after it is touched.
	/// Each cancel costs a handful of map operations, wherever the order rests, so the step is
	/// linear in what the account has open, which `max_open_orders` bounds per market
	/// (`tests/cancel_all_timing.rs` measures it).
	///
	/// An empty scope is a `CancelledAll` with `count = 0`. Allowed in every mode, like
	/// `cancel`.
	pub(super) fn cancel_all(&mut self, cancel: &CancelAll) -> Result<Vec<Output>, MatcherError> {
		// The ids are fixed before the first cancel: what is open when the record applies is
		// what goes, all of it in this one record.
		let mut ids = Vec::new();
		for (_, id) in self
			.by_account
			.range((cancel.account, OrderId::MIN)..=(cancel.account, OrderId::MAX))
		{
			let market = self
				.orders
				.get(id)
				.ok_or(MatcherError::BookCorrupt(*id))?
				.market;
			if cancel.market.is_none_or(|scope| scope == market) {
				ids.push(*id);
			}
		}
		let count = u32::try_from(ids.len()).map_err(|_| MatcherError::Overflow)?;
		let mut outputs = Vec::with_capacity(ids.len() + 1);
		for id in ids {
			outputs.push(self.cancel_open(id, CancelReason::User)?);
		}
		outputs.push(Output::CancelledAll {
			account: cancel.account,
			market: cancel.market,
			count,
		});
		Ok(outputs)
	}

	/// Cancels whatever is open under `id` and unlocks what it locked.
	pub(super) fn cancel_open(
		&mut self,
		id: OrderId,
		reason: CancelReason,
	) -> Result<Output, MatcherError> {
		self.cancel_order(id, reason)
	}

	/// Takes an open order off the book and unlocks what it still locked.
	fn cancel_order(&mut self, id: OrderId, reason: CancelReason) -> Result<Output, MatcherError> {
		let order = self.remove_order(id)?;
		let config = self
			.markets
			.get(&order.market)
			.ok_or(MatcherError::UnknownMarket(order.market))?
			.config;
		let (asset, amount) = lock_of(&config, order.side, order.price_ticks, order.remaining_lots)
			.ok_or(MatcherError::Overflow)?;
		self.pool.unlock(&order.account, asset, amount)?;
		Ok(Output::OrderCancelled {
			order_id: id,
			account: order.account,
			market: order.market,
			remaining_lots: order.remaining_lots,
			reason,
		})
	}
}
