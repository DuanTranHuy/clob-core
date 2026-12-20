//! `Amend`: changes the price or quantity of a resting order. A smaller quantity at the same
//! price shrinks the order where it stands. Anything else takes it off its level and sends it
//! through the match loop again as a taker, under its old id and nonce.

use super::{
	orders::lock_of,
	place::{crosses_book, within_band, Accepted, Funding, Taker},
	CoreError, Engine, Order,
};
use crate::{Amend, OrderKind, Output, RejectReason, TimeInForce, Timestamp};
use clob_primitives::{AssetKind, Seq};

/// What an amend that passed every check does.
enum Plan {
	/// Same price, fewer lots: the order keeps its place and gives back `freed` of `asset`.
	Reduce {
		order: Order,
		asset: AssetKind,
		freed: u128,
	},
	/// The order leaves its level, its lock goes from `old_lock` to `accepted.funding`, and it
	/// matches again.
	Requeue {
		order: Order,
		old_lock: u128,
		accepted: Accepted,
	},
}

impl Engine {
	/// Amends the order `amend.order_nonce` names. The signer check runs first and spends
	/// nothing. After it, a fresh nonce is used up even if a later check rejects the amend.
	/// A rejected amend leaves the order untouched.
	pub(super) fn amend(
		&mut self,
		seq: Seq,
		now: Timestamp,
		amend: &Amend,
	) -> Result<Vec<Output>, CoreError> {
		let rejected = |reason| {
			Ok(vec![Output::AmendRejected {
				account: amend.account,
				market: amend.market,
				order_nonce: amend.order_nonce,
				nonce: amend.nonce,
				reason,
			}])
		};
		if let Err(reason) = self.check_signer(&amend.account, &amend.signer, now) {
			return rejected(reason);
		}
		let window = self.nonces.entry(amend.account).or_default();
		if !window.is_fresh(amend.nonce) {
			return rejected(RejectReason::NonceReused);
		}
		window.record(amend.nonce);
		let plan = match self.check_amend(now, amend) {
			Ok(plan) => plan,
			Err(reason) => return rejected(reason),
		};
		let amended = |order: &Order, kept_priority| Output::Amended {
			order_id: order.id,
			account: order.account,
			market: order.market,
			price_ticks: amend.price_ticks,
			qty_lots: amend.qty_lots,
			kept_priority,
		};
		match plan {
			Plan::Reduce {
				order,
				asset,
				freed,
			} => {
				self.balances.unlock(&order.account, asset, freed)?;
				let resting = self
					.orders
					.get_mut(&order.id)
					.ok_or(CoreError::BookCorrupt(order.id))?;
				resting.remaining_lots = amend.qty_lots;
				Ok(vec![amended(&order, true)])
			}
			Plan::Requeue {
				order,
				old_lock,
				accepted,
			} => {
				// Off the book and out of every index, so self-trade prevention cannot meet
				// it; whatever is left after matching goes back under the same id and nonce.
				self.remove_order(order.id)?;
				if let Funding::Locked { asset, amount } = accepted.funding {
					if amount >= old_lock {
						self.balances
							.lock(&order.account, asset, amount - old_lock)?;
					} else {
						self.balances
							.unlock(&order.account, asset, old_lock - amount)?;
					}
				}
				let taker = Taker {
					id: order.id,
					account: order.account,
					market: order.market,
					side: order.side,
					kind: OrderKind::Limit,
					tif: order.tif,
					price_ticks: amend.price_ticks,
					nonce: order.nonce,
					priority: seq,
				};
				let mut out = vec![amended(&order, false)];
				self.match_and_rest(&taker, amend.qty_lots, &accepted, &mut out)?;
				Ok(out)
			}
		}
	}

	/// The checks, in the order the spec lists them. The first failure is the reason.
	fn check_amend(&self, now: Timestamp, amend: &Amend) -> Result<Plan, RejectReason> {
		let (market, fee_account) = self.tradable(now, amend.expiry, amend.market)?;
		// The nonce index holds resting orders and stops, each under its own account. A stop
		// is not in `orders`, so it, another account's order, and a filled one are all
		// unknown here.
		let order = *self
			.by_nonce
			.get(&(amend.account, amend.order_nonce))
			.and_then(|id| self.orders.get(id))
			.filter(|order| order.market == amend.market)
			.ok_or(RejectReason::UnknownOrder)?;
		if amend.qty_lots == 0 || amend.price_ticks == 0 {
			return Err(RejectReason::InvalidOrder);
		}
		let config = market.config;
		let (asset, old_lock) =
			lock_of(&config, order.side, order.price_ticks, order.remaining_lots)
				.ok_or(RejectReason::Overflow)?;
		if amend.price_ticks == order.price_ticks && amend.qty_lots < order.remaining_lots {
			let (_, new_lock) = lock_of(&config, order.side, order.price_ticks, amend.qty_lots)
				.ok_or(RejectReason::Overflow)?;
			let freed = old_lock
				.checked_sub(new_lock)
				.ok_or(RejectReason::Overflow)?;
			return Ok(Plan::Reduce {
				order,
				asset,
				freed,
			});
		}
		let band = config.band_bounds(market.reference_price_ticks);
		if !within_band(order.side, amend.price_ticks, band) {
			return Err(RejectReason::PriceOutOfBand);
		}
		if order.tif == TimeInForce::PostOnly
			&& crosses_book(&market.book, order.side, amend.price_ticks)
		{
			return Err(RejectReason::WouldCross);
		}
		let (_, new_lock) = lock_of(&config, order.side, amend.price_ticks, amend.qty_lots)
			.ok_or(RejectReason::Overflow)?;
		// The order's own lock pays first; only the rest must come from `available`.
		let spendable = self
			.balances
			.get(&order.account, asset)
			.available
			.checked_add(old_lock)
			.ok_or(RejectReason::Overflow)?;
		if new_lock > spendable {
			return Err(RejectReason::InsufficientBalance);
		}
		Ok(Plan::Requeue {
			order,
			old_lock,
			accepted: Accepted {
				config,
				funding: Funding::Locked {
					asset,
					amount: new_lock,
				},
				fee_account,
				band,
			},
		})
	}
}
