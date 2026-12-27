//! `Message::ReleaseFor`: cancelling an account's orders and stops to free funds for a
//! withdrawal.

use super::{Matcher, MatcherError};
use crate::{lock::locked_asset, AccountId, CancelReason, OrderId, Output};
use clob_primitives::AssetKind;

impl Matcher {
	/// Cancels the orders and stops of `account` that lock `asset`, newest first, until they
	/// freed `need` or none is left. Works in every mode, like a cancel.
	pub(super) fn release_for(
		&mut self,
		account: &AccountId,
		asset: AssetKind,
		need: u128,
	) -> Result<Vec<Output>, MatcherError> {
		let mut outputs = Vec::new();
		for id in self.orders_locking(account, asset)? {
			// The last sweep left nothing available, so this is what the cancels freed.
			if self.pool.available(account, asset)? >= need {
				break;
			}
			outputs.push(self.cancel_open(id, CancelReason::Withdraw)?);
		}
		Ok(outputs)
	}

	/// The open orders and stops of `account` that lock `asset`, newest first.
	fn orders_locking(
		&self,
		account: &AccountId,
		asset: AssetKind,
	) -> Result<Vec<OrderId>, MatcherError> {
		let mut ids = Vec::new();
		for (_, id) in self
			.by_account
			.range((*account, OrderId::MIN)..=(*account, OrderId::MAX))
			.rev()
		{
			if self.asset_locked_by(*id)? == asset {
				ids.push(*id);
			}
		}
		Ok(ids)
	}

	/// The asset that the resting order or stop `id` locks.
	fn asset_locked_by(&self, id: OrderId) -> Result<AssetKind, MatcherError> {
		let order = self.orders.get(&id).map(|order| (order.market, order.side));
		let stop = || self.stops.get(&id).map(|stop| (stop.market, stop.side));
		let (market, side) = order.or_else(stop).ok_or(MatcherError::BookCorrupt(id))?;
		let market = self
			.markets
			.get(&market)
			.ok_or(MatcherError::UnknownMarket(market))?;
		Ok(locked_asset(&market.config, side))
	}
}
