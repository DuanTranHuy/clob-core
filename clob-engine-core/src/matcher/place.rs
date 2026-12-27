//! `Message::Place`: checks, matching with price-time priority, and resting the rest.

use super::{step::Step, MatcherError};
use crate::{
	base_units, crosses, fee,
	lock::{lock_of, order_funds, order_is_well_formed, OrderFunds},
	quote_units, AccountId, Book, CancelReason, EngineMode, Fill, Funds, Market, Order, OrderId,
	OrderKind, Output, PlaceOrder, RejectReason, Side, TimeInForce,
};
use clob_primitives::{AssetKind, MarketConfig, MarketId, Seq};

/// Whether the unfilled rest of an order goes on the book. IOC, FOK, and market orders never
/// rest, and neither does a limit order whose match loop stopped at the fill limit. A FOK is
/// refused up front unless it fills whole, so the FOK arm is a second guard if the pre-check
/// walk and the match loop ever disagree.
fn rests_after_match(kind: OrderKind, tif: TimeInForce, capped: bool) -> bool {
	kind == OrderKind::Limit && !matches!(tif, TimeInForce::Ioc | TimeInForce::Fok) && !capped
}

/// How an accepted order pays for what it trades. Either way the amount is locked before
/// matching starts, and what is not spent is unlocked.
#[derive(Clone, Copy)]
pub(super) enum Funding {
	/// Limit orders and market sells lock `amount` of `asset`: quote at the limit price for a
	/// buy, base for a sell.
	Locked { asset: AssetKind, amount: u128 },
	/// A market buy has no price to lock at. It pays each fill from the `amount` of quote that
	/// came with it, and stops when that runs out.
	Budget { amount: u128 },
}

/// An order that passed every check, with what executing it needs.
pub(super) struct Accepted {
	pub(super) config: MarketConfig,
	pub(super) funding: Funding,
	pub(super) fee_account: AccountId,
	/// (highest buy price, lowest sell price) as of the order's arrival; `None` is no limit.
	/// Market orders stop matching at it.
	pub(super) band: (Option<u64>, Option<u64>),
}

/// The incoming side of the match loop: a new order, a stop that runs, or a resting order that
/// an amend sends through matching again under its old id and nonce.
pub(super) struct Taker {
	pub(super) id: OrderId,
	pub(super) account: AccountId,
	pub(super) market: MarketId,
	pub(super) side: Side,
	pub(super) kind: OrderKind,
	pub(super) tif: TimeInForce,
	pub(super) price_ticks: u64,
	/// The nonce the order was placed with.
	pub(super) nonce: u64,
	/// The seq of the record being applied: where the rest queues if it rests.
	pub(super) priority: Seq,
}

fn rejected(order: &PlaceOrder, reason: RejectReason) -> Vec<Output> {
	vec![Output::OrderRejected {
		account: order.account,
		nonce: order.nonce,
		reason,
	}]
}

/// How `order` pays from `funds`. Funds that fall short, or are in another asset, reject it.
fn funding(
	config: &MarketConfig,
	order: &PlaceOrder,
	funds: Funds,
) -> Result<Funding, RejectReason> {
	let attached = |asset| {
		if funds.asset == asset {
			funds.amount
		} else {
			0
		}
	};
	let (funding, affordable) = match order_funds(config, order).ok_or(RejectReason::Overflow)? {
		OrderFunds::Lock { asset, amount } => {
			(Funding::Locked { asset, amount }, attached(asset) >= amount)
		}
		// How much a market buy fills depends on the book; it needs some quote to start.
		OrderFunds::QuoteBudget => {
			let amount = attached(config.quote);
			(Funding::Budget { amount }, amount > 0)
		}
	};
	if affordable {
		Ok(funding)
	} else {
		Err(RejectReason::InsufficientBalance)
	}
}

/// Whether `price` is inside `band` for `side`: a buy may not exceed the first bound, a sell
/// may not go below the second.
pub(super) fn within_band(side: Side, price: u64, band: (Option<u64>, Option<u64>)) -> bool {
	match side {
		Side::Buy => band.0.is_none_or(|max| price <= max),
		Side::Sell => band.1.is_none_or(|min| price >= min),
	}
}

/// Whether an order on `side` at `price_ticks` would trade with the best order opposite it,
/// whoever owns that order. A post-only order may not.
pub(super) fn crosses_book(book: &Book, side: Side, price_ticks: u64) -> bool {
	book.best(side.opposite())
		.is_some_and(|(best, _)| crosses(side, price_ticks, best))
}

impl Step<'_> {
	/// Places `order` as order `id`, paid by `funds`, which the pool already holds as
	/// available. What the order does not lock or spend stays available for the sweep.
	pub(super) fn place_order(
		&mut self,
		id: OrderId,
		order: &PlaceOrder,
		funds: Funds,
	) -> Result<Vec<Output>, MatcherError> {
		let accepted = match self.check(order, funds) {
			Ok(accepted) => accepted,
			Err(reason) => return Ok(rejected(order, reason)),
		};
		if order.tif == TimeInForce::Fok && !self.fok_fillable(order, &accepted)? {
			return Ok(rejected(order, RejectReason::FokNotFilled));
		}
		self.execute(id, order, &accepted)
	}

	/// What every action that can trade needs: the exchange is active, the market is listed
	/// and enabled, and fees have somewhere to go. Returns the market and the fee account.
	pub(super) fn trading(&self, market: MarketId) -> Result<(&Market, AccountId), RejectReason> {
		if self.mode != EngineMode::Active {
			return Err(RejectReason::NotActive);
		}
		let market = self
			.markets
			.get(&market)
			.ok_or(RejectReason::UnknownMarket)?;
		if !market.config.enabled {
			return Err(RejectReason::MarketDisabled);
		}
		let fee_account = self.fee_account.ok_or(RejectReason::FeeAccountUnset)?;
		Ok((market, fee_account))
	}

	/// Every check but the last, whether a FOK would fill whole.
	fn check(&self, order: &PlaceOrder, funds: Funds) -> Result<Accepted, RejectReason> {
		let (market, fee_account) = self.trading(order.market)?;
		if !order_is_well_formed(order) {
			return Err(RejectReason::InvalidOrder);
		}
		let config = market.config;
		let funding = funding(&config, order, funds)?;
		if order.tif == TimeInForce::PostOnly
			&& crosses_book(&market.book, order.side, order.price_ticks)
		{
			return Err(RejectReason::WouldCross);
		}
		// Only an order that can rest takes a slot; IOC, FOK and market orders never do.
		let can_rest = order.kind == OrderKind::Limit
			&& matches!(order.tif, TimeInForce::Gtc | TimeInForce::PostOnly);
		let open = || {
			self.held
				.read(&order.account, |row| row.open_count(order.market))
		};
		if can_rest && open() >= config.max_open_orders {
			return Err(RejectReason::TooManyOpenOrders);
		}
		let band = config.band_bounds(market.reference_price_ticks);
		if order.kind == OrderKind::Limit && !within_band(order.side, order.price_ticks, band) {
			return Err(RejectReason::PriceOutOfBand);
		}
		Ok(Accepted {
			config,
			funding,
			fee_account,
			band,
		})
	}

	/// Whether the match loop would fill all of the FOK `order`. A read-only walk of the
	/// opposite side that mirrors the loop: it stops at the limit price or the band, skips
	/// the account's own makers (STP cancels those, it does not fill them), counts at most
	/// `fill_cap` foreign makers, and for a market buy stops where its budget runs out.
	fn fok_fillable(&self, order: &PlaceOrder, accepted: &Accepted) -> Result<bool, MatcherError> {
		let market = self
			.markets
			.get(&order.market)
			.ok_or(MatcherError::UnknownMarket(order.market))?;
		let config = &accepted.config;
		let mut quote_left = match accepted.funding {
			Funding::Budget { amount } => Some(amount),
			Funding::Locked { .. } => None,
		};
		let mut remaining = order.qty_lots;
		let mut makers = 0usize;
		for (price, maker_id) in market.book.iter(order.side.opposite()) {
			if remaining == 0 {
				break;
			}
			if order.kind == OrderKind::Limit && !crosses(order.side, order.price_ticks, price) {
				break;
			}
			if order.kind == OrderKind::Market && !within_band(order.side, price, accepted.band) {
				break;
			}
			let maker = self
				.orders
				.get(&maker_id)
				.ok_or(MatcherError::BookCorrupt(maker_id))?;
			if maker.account == order.account {
				continue;
			}
			if makers == self.fill_cap.get() {
				break;
			}
			let mut lots = remaining.min(maker.remaining_lots);
			if let Some(left) = quote_left.as_mut() {
				let Some(per_lot) = quote_units(config, price, 1).filter(|per_lot| *per_lot > 0)
				else {
					return Ok(false);
				};
				let affordable = u64::try_from(*left / per_lot).unwrap_or(u64::MAX);
				lots = lots.min(affordable);
				if lots == 0 {
					break;
				}
				let Some(cost) = quote_units(config, price, lots) else {
					return Ok(false);
				};
				*left = left.saturating_sub(cost);
			}
			remaining -= lots;
			makers += 1;
		}
		Ok(remaining == 0)
	}

	fn execute(
		&mut self,
		id: OrderId,
		order: &PlaceOrder,
		accepted: &Accepted,
	) -> Result<Vec<Output>, MatcherError> {
		// An accepted order nearly always emits a second output (it rests, fills, or is
		// cancelled), so room for one would be allocated again at once.
		let mut out = Vec::with_capacity(4);
		out.push(Output::OrderAccepted {
			order_id: id,
			account: order.account,
			market: order.market,
			side: order.side,
			price_ticks: order.price_ticks,
			qty_lots: order.qty_lots,
			nonce: order.nonce,
		});
		let (asset, amount) = match accepted.funding {
			Funding::Locked { asset, amount } => (asset, amount),
			Funding::Budget { amount } => (accepted.config.quote, amount),
		};
		self.pool
			.lock(&mut self.held, &order.account, asset, amount)?;
		let taker = Taker {
			id,
			account: order.account,
			market: order.market,
			side: order.side,
			kind: order.kind,
			tif: order.tif,
			price_ticks: order.price_ticks,
			nonce: order.nonce,
			priority: id,
		};
		self.match_and_rest(&taker, order.qty_lots, accepted, &mut out)?;
		Ok(out)
	}

	/// Matches `qty_lots` of `taker` against the opposite side with price-time priority and
	/// self-trade prevention, then rests or cancels what is left, pushing every output. A
	/// taker with `Funding::Locked` must already lock `lock_of` its price and `qty_lots`, and
	/// one with `Funding::Budget` its whole budget.
	pub(super) fn match_and_rest(
		&mut self,
		taker: &Taker,
		qty_lots: u64,
		accepted: &Accepted,
		out: &mut Vec<Output>,
	) -> Result<(), MatcherError> {
		let config = &accepted.config;
		let mut remaining = qty_lots;
		let mut fills = 0usize;
		let mut capped = false;
		// What a `Funding::Budget` taker has left to spend; unused otherwise.
		let mut budget = match accepted.funding {
			Funding::Budget { amount } => amount,
			Funding::Locked { .. } => 0,
		};
		while remaining > 0 {
			let best = self
				.markets
				.get(&taker.market)
				.and_then(|market| market.book.best(taker.side.opposite()));
			let Some((price, maker_id)) = best else {
				break;
			};
			// A limit order stops at its price; a market order has none.
			if taker.kind == OrderKind::Limit && !crosses(taker.side, taker.price_ticks, price) {
				break;
			}
			// A market order stops at the band; the rest is cancelled as unfilled.
			if taker.kind == OrderKind::Market && !within_band(taker.side, price, accepted.band) {
				break;
			}
			let maker = *self
				.orders
				.get(&maker_id)
				.ok_or(MatcherError::BookCorrupt(maker_id))?;
			// Self-trade prevention: the account's own resting order is cancelled, not filled.
			// It makes no trade, charges no fee, leaves the reference price alone, and does
			// not count toward the fill limit.
			if maker.account == taker.account {
				out.push(self.cancel_open(maker_id, CancelReason::SelfTrade)?);
				continue;
			}
			if fills == self.fill_cap.get() {
				capped = true;
				break;
			}
			let mut lots = remaining.min(maker.remaining_lots);
			// A market buy takes only the lots that what is left of its budget pays for at
			// this price.
			if let Funding::Budget { .. } = accepted.funding {
				// A maker sells at any price, since it locks only base. If one lot there costs
				// more than `u128` holds, nobody can pay for it.
				let affordable = quote_units(config, price, 1)
					.and_then(|per_lot| budget.checked_div(per_lot))
					.unwrap_or(0);
				lots = lots.min(u64::try_from(affordable).unwrap_or(u64::MAX));
				if lots == 0 {
					break;
				}
			}
			let fill = self.fill(taker, accepted, &maker, lots)?;
			if let Funding::Budget { .. } = accepted.funding {
				budget = budget
					.checked_sub(fill.quote_amount)
					.ok_or(MatcherError::Overflow)?;
			}
			out.push(Output::Fill(fill));
			remaining -= lots;
			fills += 1;
		}
		if let Funding::Budget { .. } = accepted.funding {
			self.pool
				.unlock(&mut self.held, &taker.account, config.quote, budget)?;
		}
		if remaining == 0 {
			return Ok(());
		}
		if rests_after_match(taker.kind, taker.tif, capped) {
			self.rest_order(Order {
				id: taker.id,
				account: taker.account,
				market: taker.market,
				side: taker.side,
				price_ticks: taker.price_ticks,
				remaining_lots: remaining,
				nonce: taker.nonce,
				priority: taker.priority,
				tif: taker.tif,
			})?;
			out.push(Output::OrderRested {
				order_id: taker.id,
				remaining_lots: remaining,
			});
			return Ok(());
		}
		if let Funding::Locked { .. } = accepted.funding {
			let (asset, amount) = lock_of(config, taker.side, taker.price_ticks, remaining)
				.ok_or(MatcherError::Overflow)?;
			self.pool
				.unlock(&mut self.held, &taker.account, asset, amount)?;
		}
		out.push(Output::OrderCancelled {
			order_id: taker.id,
			account: taker.account,
			market: taker.market,
			remaining_lots: remaining,
			reason: if capped {
				CancelReason::FillLimit
			} else {
				CancelReason::Unfilled
			},
		});
		Ok(())
	}

	/// Trades `lots` between the taker `order` and `maker` at the maker's price, moves the
	/// funds, and shrinks or removes the maker order.
	fn fill(
		&mut self,
		order: &Taker,
		accepted: &Accepted,
		maker: &Order,
		lots: u64,
	) -> Result<Fill, MatcherError> {
		let config = &accepted.config;
		let base_amount = base_units(config, lots).ok_or(MatcherError::Overflow)?;
		let quote_amount =
			quote_units(config, maker.price_ticks, lots).ok_or(MatcherError::Overflow)?;
		// Each side pays its fee in the asset it receives: the buyer in base, the seller in quote.
		let (maker_fee, taker_fee) = match order.side {
			Side::Buy => (
				fee(quote_amount, config.maker_fee_bps),
				fee(base_amount, config.taker_fee_bps),
			),
			Side::Sell => (
				fee(base_amount, config.maker_fee_bps),
				fee(quote_amount, config.taker_fee_bps),
			),
		};
		let fill = Fill {
			market: order.market,
			base: config.base,
			quote: config.quote,
			maker_order: maker.id,
			taker_order: order.id,
			maker: maker.account,
			taker: order.account,
			taker_side: order.side,
			price_ticks: maker.price_ticks,
			qty_lots: lots,
			base_amount,
			quote_amount,
			maker_fee: maker_fee.ok_or(MatcherError::Overflow)?,
			taker_fee: taker_fee.ok_or(MatcherError::Overflow)?,
			fee_account: accepted.fee_account,
		};

		let buyer_gets = base_amount
			.checked_sub(fill.buyer_fee())
			.ok_or(MatcherError::Overflow)?;
		let seller_gets = quote_amount
			.checked_sub(fill.seller_fee())
			.ok_or(MatcherError::Overflow)?;
		let base = (config.base, base_amount, buyer_gets, fill.buyer_fee());
		let quote = (config.quote, quote_amount, seller_gets, fill.seller_fee());
		let (from_taker, from_maker) = match order.side {
			Side::Buy => (quote, base),
			Side::Sell => (base, quote),
		};

		// Each side pays out of its locked funds, and what it pays goes on, net of the fee, before
		// the other side pays: an error between the two loses no money. The fees wait for the fee
		// account.
		let (asset, amount, net, fee) = from_taker;
		self.held
			.change(&order.account, |row| row.release(asset, amount))?;
		self.pool.credit(&maker.account, asset, net)?;
		self.pool.accrue(&fill.fee_account, asset, fee)?;
		// A limit buy taker gets back what it locked above the maker's price; a market buy gets its
		// unspent budget back after its last fill.
		if let (Side::Buy, Funding::Locked { .. }) = (order.side, accepted.funding) {
			let at_limit =
				quote_units(config, order.price_ticks, lots).ok_or(MatcherError::Overflow)?;
			let refund = at_limit
				.checked_sub(quote_amount)
				.ok_or(MatcherError::Overflow)?;
			self.pool
				.unlock(&mut self.held, &order.account, asset, refund)?;
		}

		let left = maker
			.remaining_lots
			.checked_sub(lots)
			.ok_or(MatcherError::Overflow)?;
		let (asset, amount, net, fee) = from_maker;
		self.held.change(&maker.account, |row| {
			row.pay_fill(maker, asset, amount, left == 0)
		})?;
		self.pool.credit(&order.account, asset, net)?;
		self.pool.accrue(&fill.fee_account, asset, fee)?;

		if left == 0 {
			// Its account no longer lists it.
			self.legs.unindexed(maker.account, maker.market)?;
			self.take_off_book(maker.id)?;
		} else {
			self.orders
				.get_mut(&maker.id)
				.ok_or(MatcherError::BookCorrupt(maker.id))?
				.remaining_lots = left;
		}
		self.markets
			.get_mut(&order.market)
			.ok_or(MatcherError::UnknownMarket(order.market))?
			.reference_price_ticks = maker.price_ticks;
		Ok(fill)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn fok_ioc_and_market_never_rest() {
		for capped in [false, true] {
			assert!(!rests_after_match(
				OrderKind::Limit,
				TimeInForce::Fok,
				capped
			));
			assert!(!rests_after_match(
				OrderKind::Limit,
				TimeInForce::Ioc,
				capped
			));
			for tif in [TimeInForce::Gtc, TimeInForce::PostOnly, TimeInForce::Fok] {
				assert!(!rests_after_match(OrderKind::Market, tif, capped));
			}
		}
	}

	#[test]
	fn gtc_and_post_only_rest_unless_capped() {
		for tif in [TimeInForce::Gtc, TimeInForce::PostOnly] {
			assert!(rests_after_match(OrderKind::Limit, tif, false));
			assert!(!rests_after_match(OrderKind::Limit, tif, true));
		}
	}
}
