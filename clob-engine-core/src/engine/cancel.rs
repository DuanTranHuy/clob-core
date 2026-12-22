//! `CancelOrder`, and cancelling orders and stops on the core's own initiative.

use super::{orders::lock_of, stops::locked_asset, CoreError, Engine};
use crate::{
	AccountId, CancelAll, CancelOrder, CancelReason, CancelTarget, OrderId, Output, RejectReason,
	Timestamp,
};
use clob_primitives::AssetKind;

impl Engine {
	/// Cancels the targeted order or stop if it is open, owned by the account, and in the
	/// market. Anything else is a `CancelRejected` that reveals nothing about other accounts. An
	/// agent signer without a live grant is a `CancelRejected` with its reason.
	pub(super) fn cancel(
		&mut self,
		now: Timestamp,
		cancel: &CancelOrder,
	) -> Result<Vec<Output>, CoreError> {
		match self.cancel_target(now, cancel) {
			Ok(id) => Ok(vec![self.cancel_open(id, CancelReason::User)?]),
			Err(reason) => Ok(vec![Output::CancelRejected {
				account: cancel.account,
				target: cancel.target,
				reason,
			}]),
		}
	}

	/// The `CancelRejected` a `CancelOrder` record stamped `now` would answer, or `None` when
	/// it would cancel. A rejected cancel changes nothing in the engine, so a sequencer may
	/// answer it from here and write no record: a signed cancel has no nonce or expiry of its
	/// own, and a copy sent again for ever must not grow the journal. A record that holds one
	/// (an older journal's, or one whose cancel passed this check before the state moved)
	/// still applies as it always did.
	pub fn cancel_rejection(&self, now: Timestamp, cancel: &CancelOrder) -> Option<Output> {
		let reason = self.cancel_target(now, cancel).err()?;
		Some(Output::CancelRejected {
			account: cancel.account,
			target: cancel.target,
			reason,
		})
	}

	/// The open order or stop a `CancelOrder` names, or why it is rejected: an agent signer
	/// without a live grant (its reason), or a target that is not open, not the account's, or
	/// not in the market (`None`).
	fn cancel_target(
		&self,
		now: Timestamp,
		cancel: &CancelOrder,
	) -> Result<OrderId, Option<RejectReason>> {
		self.check_signer(&cancel.account, &cancel.signer, now)
			.map_err(Some)?;
		let id = match cancel.target {
			CancelTarget::Id(id) => Some(id),
			CancelTarget::Nonce(nonce) => self.by_nonce.get(&(cancel.account, nonce)).copied(),
		};
		let owner_and_market = |id: &OrderId| match (self.orders.get(id), self.stops.get(id)) {
			(Some(order), _) => Some((order.account, order.market)),
			(None, Some(stop)) => Some((stop.account, stop.market)),
			(None, None) => None,
		};
		id.filter(|id| owner_and_market(id) == Some((cancel.account, cancel.market)))
			.ok_or(None)
	}

	/// The `CancelRejected` a `CancelAll` record stamped `now` would answer, or `None` when it
	/// would spend its nonce and cancel. Like `cancel_rejection`: a rejected cancel-all changes
	/// nothing, so it needs no record.
	pub fn cancel_all_rejection(&self, now: Timestamp, cancel: &CancelAll) -> Option<Output> {
		let checked = self
			.check_signer(&cancel.account, &cancel.signer, now)
			.and_then(|()| self.check_nonce(&cancel.account, &cancel.signer, cancel.nonce, now));
		let reason = match checked {
			Ok(()) => return None,
			Err(RejectReason::NonceReused) => None,
			Err(reason) => Some(reason),
		};
		Some(Output::CancelRejected {
			account: cancel.account,
			target: CancelTarget::Nonce(cancel.nonce),
			reason,
		})
	}

	/// Cancels every open order and stop of the account in scope, in ascending id, then
	/// summarises; `count` covers both. It is one record and one step: nothing of another
	/// account's lands between two of its cancels, so no order it covers can trade first and
	/// none placed after it is touched. Each cancel costs a handful of map operations,
	/// wherever the order rests and wherever a stop waits in the triggered queue, so the
	/// step is linear in what the account has open, which `max_open_orders` bounds per
	/// market (`tests/cancel_all_timing.rs` measures it).
	///
	/// The nonce is spent in the account's window like an order's, but it is
	/// never an order nonce, so `by_nonce` is untouched. A nonce that is used, too old, or too
	/// far ahead changes nothing and answers `CancelRejected` carrying it. An empty scope is a
	/// `CancelledAll` with `count = 0`. Allowed in every mode, like `CancelOrder`. An agent
	/// signer without a live grant is refused first, with its reason, and spends nothing.
	pub(super) fn cancel_all(
		&mut self,
		now: Timestamp,
		cancel: &CancelAll,
	) -> Result<Vec<Output>, CoreError> {
		if let Some(rejected) = self.cancel_all_rejection(now, cancel) {
			return Ok(vec![rejected]);
		}
		self.nonces
			.entry(cancel.account)
			.or_default()
			.record(cancel.nonce);
		// The ids are fixed before the first cancel: what is open when the record applies is
		// what goes, all of it in this one record.
		let owned = self
			.by_account
			.range((cancel.account, OrderId::MIN)..=(cancel.account, OrderId::MAX))
			.map(|(_, id)| *id);
		let ids: Vec<OrderId> = match cancel.market {
			None => owned.collect(),
			Some(market) => {
				let mut ids = Vec::new();
				for id in owned {
					if self.open_market_side(id)?.0 == market {
						ids.push(id);
					}
				}
				ids
			}
		};
		let mut outputs = Vec::with_capacity(ids.len() + 1);
		for id in &ids {
			outputs.push(self.cancel_open(*id, CancelReason::User)?);
		}
		outputs.push(Output::CancelledAll {
			account: cancel.account,
			market: cancel.market,
			count: u32::try_from(ids.len()).map_err(|_| CoreError::Overflow)?,
		});
		Ok(outputs)
	}

	/// Takes an open order off the book and unlocks what it still locked.
	pub(super) fn cancel_order(
		&mut self,
		id: OrderId,
		reason: CancelReason,
	) -> Result<Output, CoreError> {
		let order = self.remove_order(id)?;
		let config = self
			.markets
			.get(&order.market)
			.ok_or(CoreError::UnknownMarket(order.market))?
			.config;
		let (asset, amount) = lock_of(&config, order.side, order.price_ticks, order.remaining_lots)
			.ok_or(CoreError::Overflow)?;
		self.balances.unlock(&order.account, asset, amount)?;
		Ok(Output::OrderCancelled {
			order_id: id,
			account: order.account,
			market: order.market,
			remaining_lots: order.remaining_lots,
			reason,
		})
	}

	/// `account`'s open orders and stops that lock `asset`, newest first.
	pub(super) fn orders_locking(
		&self,
		account: &AccountId,
		asset: AssetKind,
	) -> Result<Vec<OrderId>, CoreError> {
		let mut ids = Vec::new();
		for (_, id) in self
			.by_account
			.range((*account, OrderId::MIN)..=(*account, OrderId::MAX))
			.rev()
		{
			let (market, side) = self.open_market_side(*id)?;
			let config = self
				.markets
				.get(&market)
				.ok_or(CoreError::UnknownMarket(market))?
				.config;
			if locked_asset(&config, side) == asset {
				ids.push(*id);
			}
		}
		Ok(ids)
	}
}
