//! `Message::Amend`: changes the price or quantity of a resting order. A smaller quantity at the
//! same price shrinks the order where it stands. Anything else takes it off its level and sends
//! it through the match loop again as a taker, under its old id and nonce.

use super::{
	place::{crosses_book, within_band, Accepted, Funding, Taker},
	step::Step,
	MatcherError,
};
use crate::{
	lock::lock_of, Amend, Funds, Order, OrderKind, Output, RejectReason, Side, TimeInForce,
};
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

/// What the account of an amend has available in each asset of the market.
struct Available {
	base: u128,
	quote: u128,
}

impl Step<'_> {
	/// Amends the order `amend.order_nonce` names, with `base` and `quote` units of the
	/// market's assets to pay for a larger lock. The sender cannot know which of the two the
	/// order locks, so it attaches both; what the order does not lock or spend stays available
	/// for the sweep. A rejected amend leaves the order untouched.
	///
	/// The message does not name its assets, so an unlisted market is an error, not a
	/// rejection: there would be nothing to say what to refund.
	pub(super) fn amend(
		&mut self,
		seq: Seq,
		amend: &Amend,
		base: u128,
		quote: u128,
	) -> Result<Vec<Output>, MatcherError> {
		let config = self
			.markets
			.get(&amend.market)
			.ok_or(MatcherError::UnknownMarket(amend.market))?
			.config;
		let funds = |asset, amount| Funds { asset, amount };
		self.pool.attach_both(
			&amend.account,
			funds(config.base, base),
			funds(config.quote, quote),
		)?;
		*self.changed |= base > 0 || quote > 0;
		let available = Available {
			base: self.pool.available(&amend.account, config.base)?,
			quote: self.pool.available(&amend.account, config.quote)?,
		};
		let plan = match self.check_amend(amend, available) {
			Ok(plan) => plan,
			Err(reason) => {
				return Ok(vec![Output::AmendRejected {
					account: amend.account,
					market: amend.market,
					order_nonce: amend.order_nonce,
					nonce: amend.nonce,
					reason,
				}]);
			}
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
				self.pool
					.unlock(&mut self.held, &order.account, asset, freed)?;
				*self.changed = true;
				let resting = self
					.orders
					.get_mut(&order.id)
					.ok_or(MatcherError::BookCorrupt(order.id))?;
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
						self.pool
							.lock(&mut self.held, &order.account, asset, amount - old_lock)?;
					} else {
						self.pool.unlock(
							&mut self.held,
							&order.account,
							asset,
							old_lock - amount,
						)?;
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
	fn check_amend(&self, amend: &Amend, available: Available) -> Result<Plan, RejectReason> {
		let (market, fee_account) = self.trading(amend.market)?;
		// The nonce index holds each order and stop under its own account, so another account's
		// order, a filled one, and a stop are all unknown here: a stop is not in `orders`.
		let order = *self
			.open_id(&amend.account, amend.order_nonce)
			.and_then(|id| self.orders.get(&id))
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
		// The order's own lock pays first; only the rest must have come with the amend.
		let available = match order.side {
			Side::Buy => available.quote,
			Side::Sell => available.base,
		};
		let spendable = available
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
