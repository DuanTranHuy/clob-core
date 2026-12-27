//! `Message::Cancel` and `Message::CancelAll`, and cancelling orders and stops on the matcher's
//! own initiative. The ledger already checked the signer and the nonce.

use super::{step::Step, Matcher, MatcherError, Order, Stop};
use crate::{
	lock::lock_of, AccountId, CancelAll, CancelOrder, CancelReason, CancelTarget, OrderId, Output,
};
use clob_primitives::MarketId;
use std::collections::BTreeMap;

/// The account and the market of the resting order or stop `id`. The indexes of an account hold
/// both kinds.
fn owner_and_market(
	orders: &BTreeMap<OrderId, Order>,
	stops: &BTreeMap<OrderId, Stop>,
	id: OrderId,
) -> Option<(AccountId, MarketId)> {
	if let Some(order) = orders.get(&id) {
		return Some((order.account, order.market));
	}
	stops.get(&id).map(|stop| (stop.account, stop.market))
}

impl Matcher {
	/// The open order or stop that `cancel` names by its id or by the nonce it was placed with.
	/// `None` if it is not open, not the account's, or not in the market: a
	/// [`Message::Cancel`](crate::Message::Cancel) would answer `CancelRejected`. Reads
	/// neither the signer nor a clock.
	pub fn cancel_target(&self, cancel: &CancelOrder) -> Option<OrderId> {
		let id = match cancel.target {
			CancelTarget::Id(id) => id,
			CancelTarget::Nonce(nonce) => self.rows.get(&cancel.account)?.nonces.get(nonce)?,
		};
		let place = owner_and_market(&self.orders, &self.stops, id)?;
		(place == (cancel.account, cancel.market)).then_some(id)
	}
}

impl Step<'_> {
	/// Cancels the targeted order or stop if it is open, owned by the account, and in the
	/// market. Anything else is a `CancelRejected` that reveals nothing about other accounts.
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

	/// [`Matcher::cancel_target`] while a record applies.
	fn cancel_target(&self, cancel: &CancelOrder) -> Option<OrderId> {
		let id = match cancel.target {
			CancelTarget::Id(id) => id,
			CancelTarget::Nonce(nonce) => self.open_id(&cancel.account, nonce)?,
		};
		let place = owner_and_market(self.orders, self.stops, id)?;
		(place == (cancel.account, cancel.market)).then_some(id)
	}

	/// Cancels every open order and stop of the account in scope, in ascending id, then
	/// summarises; `count` covers both. It is one record and one step: nothing of another
	/// account's lands between two of its cancels, so no order it covers can trade first and
	/// none placed after it is touched. Each cancel costs a handful of map operations, wherever
	/// the order rests or the stop waits, so the step is linear in what the account has open,
	/// which `max_open_orders` bounds per market (`matcher/tests/cancel_all_timing.rs` measures it).
	///
	/// An empty scope is a `CancelledAll` with `count = 0`. Allowed in every mode, like
	/// `cancel`.
	pub(super) fn cancel_all(&mut self, cancel: &CancelAll) -> Result<Vec<Output>, MatcherError> {
		// The ids are fixed before the first cancel: what is open when the record applies is
		// what goes, all of it in this one record.
		let mut ids = self.open_ids(&cancel.account);
		let mut unknown = None;
		ids.retain(|id| match owner_and_market(self.orders, self.stops, *id) {
			Some((_, market)) => cancel.market.is_none_or(|scope| scope == market),
			None => {
				unknown.get_or_insert(*id);
				false
			}
		});
		if let Some(id) = unknown {
			return Err(MatcherError::BookCorrupt(id));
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
		if self.orders.contains_key(&id) {
			self.cancel_order(id, reason)
		} else {
			self.cancel_stop(id, reason)
		}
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
		self.pool
			.unlock(&mut self.held, &order.account, asset, amount)?;
		Ok(Output::OrderCancelled {
			order_id: id,
			account: order.account,
			market: order.market,
			remaining_lots: order.remaining_lots,
			reason,
		})
	}
}
