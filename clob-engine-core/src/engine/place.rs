//! `PlaceOrder`: checks, matching with price-time priority, and resting the rest.

use super::{orders::lock_of, CoreError, Engine, Market, Order};
use crate::{
	base_units, crosses, fee, input::EngineMode, quote_units, AccountId, Book, CancelReason, Fill,
	OrderId, OrderKind, Output, PlaceOrder, RejectReason, Side, TimeInForce, Timestamp,
};
use clob_primitives::{AssetKind, MarketConfig, MarketId, Seq};

/// Whether the unfilled rest of an order goes on the book. IOC, FOK, and market orders never
/// rest, and neither does a limit order whose match loop stopped at the fill limit. A FOK is
/// refused up front unless it fills whole, so the FOK arm is a second guard if the pre-check
/// walk and the match loop ever disagree.
fn rests_after_match(kind: OrderKind, tif: TimeInForce, capped: bool) -> bool {
	kind == OrderKind::Limit && !matches!(tif, TimeInForce::Ioc | TimeInForce::Fok) && !capped
}

/// How an accepted order pays for what it trades.
#[derive(Clone, Copy)]
pub(super) enum Funding {
	/// Limit orders and market sells lock `amount` of `asset` before matching: quote at the
	/// limit price for a buy, base for a sell.
	Locked { asset: AssetKind, amount: u128 },
	/// A market buy has no price to lock at. It pays each fill from `available` and stops
	/// when that runs out.
	Available,
	/// A triggered stop-market buy pays each fill from the `amount` of quote it locked when
	/// it was placed, stops when that runs out, and gets the unspent rest back.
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

/// The incoming side of the match loop: a new order, or a resting order that an amend sends
/// through matching again under its old id and nonce.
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

/// How `order` pays. `None` if what it locks does not fit in `u128`.
fn funding(config: &MarketConfig, order: &PlaceOrder) -> Option<Funding> {
	match (order.side, order.kind) {
		(Side::Buy, OrderKind::Market) => Some(Funding::Available),
		_ => {
			let (asset, amount) = lock_of(config, order.side, order.price_ticks, order.qty_lots)?;
			Some(Funding::Locked { asset, amount })
		}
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

impl Engine {
	/// Places `order` as order `id`. The signer check runs first and spends nothing. After
	/// it, a fresh nonce is used up even if a later check rejects the order, so a signed
	/// order can be submitted at most once.
	pub(super) fn place_order(
		&mut self,
		id: OrderId,
		now: Timestamp,
		order: &PlaceOrder,
	) -> Result<Vec<Output>, CoreError> {
		if let Err(reason) = self.check_signer(&order.account, &order.signer, now) {
			return Ok(rejected(order, reason));
		}
		let window = self.nonces.entry(order.account).or_default();
		if !window.is_fresh(order.nonce) {
			return Ok(rejected(order, RejectReason::NonceReused));
		}
		window.record(order.nonce);
		match self.check(now, order) {
			Ok(accepted) => self.execute(id, order, &accepted),
			Err(reason) => Ok(rejected(order, reason)),
		}
	}

	/// The checks every input that can trade starts with, after its nonce: the signature has
	/// not expired, the exchange is active, the market is listed and enabled, and fees have
	/// somewhere to go. Returns the market and the fee account.
	pub(super) fn tradable(
		&self,
		now: Timestamp,
		expiry: Timestamp,
		market: MarketId,
	) -> Result<(&Market, AccountId), RejectReason> {
		if now >= expiry {
			return Err(RejectReason::Expired);
		}
		self.trading(market)
	}

	/// `tradable` without the expiry: a triggered stop runs on these, since the signature
	/// that placed it was checked then.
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

	fn check(&self, now: Timestamp, order: &PlaceOrder) -> Result<Accepted, RejectReason> {
		let (market, fee_account) = self.tradable(now, order.expiry, order.market)?;
		// A limit order needs a price. A market order has none, and it never rests, so it
		// cannot be post-only.
		let well_formed = order.qty_lots > 0
			&& match order.kind {
				OrderKind::Limit => order.price_ticks > 0,
				OrderKind::Market => order.price_ticks == 0 && order.tif != TimeInForce::PostOnly,
			};
		if !well_formed {
			return Err(RejectReason::InvalidOrder);
		}
		let config = market.config;
		let funding = funding(&config, order).ok_or(RejectReason::Overflow)?;
		let affordable = match funding {
			Funding::Locked { asset, amount } => {
				self.balances.get(&order.account, asset).available >= amount
			}
			// How much a market buy fills depends on the book; it needs some quote to start.
			Funding::Available => self.balances.get(&order.account, config.quote).available > 0,
			// Only a triggered stop has a budget, and it locked it when it was placed.
			Funding::Budget { .. } => true,
		};
		if !affordable {
			return Err(RejectReason::InsufficientBalance);
		}
		if order.tif == TimeInForce::PostOnly
			&& crosses_book(&market.book, order.side, order.price_ticks)
		{
			return Err(RejectReason::WouldCross);
		}
		// Only an order that can rest takes a slot; IOC, FOK and market orders never do.
		let can_rest = order.kind == OrderKind::Limit
			&& matches!(order.tif, TimeInForce::Gtc | TimeInForce::PostOnly);
		if can_rest && self.open_order_count(&order.account, order.market) >= config.max_open_orders
		{
			return Err(RejectReason::TooManyOpenOrders);
		}
		let band = config.band_bounds(market.reference_price_ticks);
		if order.kind == OrderKind::Limit && !within_band(order.side, order.price_ticks, band) {
			return Err(RejectReason::PriceOutOfBand);
		}
		let accepted = Accepted {
			config,
			funding,
			fee_account,
			band,
		};
		if order.tif == TimeInForce::Fok && !self.fok_fillable(order, &accepted) {
			return Err(RejectReason::FokNotFilled);
		}
		Ok(accepted)
	}

	/// Whether the match loop would fill all of the FOK `order`. A read-only walk of the
	/// opposite side that mirrors the loop: it stops at the limit price or the band, skips
	/// the account's own makers (STP cancels those, it does not fill them), counts at most
	/// `fill_cap` foreign makers, and for a market buy stops where the available
	/// quote runs out.
	fn fok_fillable(&self, order: &PlaceOrder, accepted: &Accepted) -> bool {
		let Some(market) = self.markets.get(&order.market) else {
			return false;
		};
		let config = &accepted.config;
		let mut quote_left = match accepted.funding {
			Funding::Available => Some(self.balances.get(&order.account, config.quote).available),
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
			let Some(maker) = self.orders.get(&maker_id) else {
				return false;
			};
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
					return false;
				};
				let affordable = u64::try_from(*left / per_lot).unwrap_or(u64::MAX);
				lots = lots.min(affordable);
				if lots == 0 {
					break;
				}
				let Some(cost) = quote_units(config, price, lots) else {
					return false;
				};
				*left = left.saturating_sub(cost);
			}
			remaining -= lots;
			makers += 1;
		}
		remaining == 0
	}

	fn execute(
		&mut self,
		id: OrderId,
		order: &PlaceOrder,
		accepted: &Accepted,
	) -> Result<Vec<Output>, CoreError> {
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
		if let Funding::Locked { asset, amount } = accepted.funding {
			self.balances.lock(&order.account, asset, amount)?;
		}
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
	) -> Result<(), CoreError> {
		let config = &accepted.config;
		let mut remaining = qty_lots;
		let mut fills = 0usize;
		let mut capped = false;
		// What a `Funding::Budget` taker has left to spend; unused otherwise.
		let mut budget = match accepted.funding {
			Funding::Budget { amount } => amount,
			Funding::Locked { .. } | Funding::Available => 0,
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
				.ok_or(CoreError::BookCorrupt(maker_id))?;
			// Self-trade prevention: the account's own resting order is cancelled, not filled.
			// It makes no trade, charges no fee, leaves the reference price alone, and does
			// not count toward the fill limit.
			if maker.account == taker.account {
				out.push(self.cancel_order(maker_id, CancelReason::SelfTrade)?);
				continue;
			}
			if fills == self.fill_cap.get() {
				capped = true;
				break;
			}
			let mut lots = remaining.min(maker.remaining_lots);
			// A market buy takes only the lots its quote pays for at this price: what is
			// available, or what is left of the lock of a triggered stop.
			let spendable = match accepted.funding {
				Funding::Available => {
					Some(self.balances.get(&taker.account, config.quote).available)
				}
				Funding::Budget { .. } => Some(budget),
				Funding::Locked { .. } => None,
			};
			if let Some(spendable) = spendable {
				// A maker sells at any price, since it locks only base. If one lot there costs
				// more than `u128` holds, nobody can pay for it.
				let affordable = quote_units(config, price, 1)
					.and_then(|per_lot| spendable.checked_div(per_lot))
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
					.ok_or(CoreError::Overflow)?;
			}
			out.push(Output::Fill(fill));
			remaining -= lots;
			fills += 1;
		}
		if let Funding::Budget { .. } = accepted.funding {
			self.balances.unlock(&taker.account, config.quote, budget)?;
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
				.ok_or(CoreError::Overflow)?;
			self.balances.unlock(&taker.account, asset, amount)?;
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
	) -> Result<Fill, CoreError> {
		let config = &accepted.config;
		let base_amount = base_units(config, lots).ok_or(CoreError::Overflow)?;
		let quote_amount =
			quote_units(config, maker.price_ticks, lots).ok_or(CoreError::Overflow)?;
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
			maker_fee: maker_fee.ok_or(CoreError::Overflow)?,
			taker_fee: taker_fee.ok_or(CoreError::Overflow)?,
			fee_account: accepted.fee_account,
		};

		// Pay: the seller's base and the buyer's quote leave locked funds, or `available` for
		// a market buy. A limit buy taker gets back what it locked above the maker's price; a
		// triggered stop-market buy gets its unspent lock back after its last fill.
		match (order.side, accepted.funding) {
			(Side::Buy, Funding::Available) => {
				self.balances
					.debit(&order.account, config.quote, quote_amount)?;
			}
			(Side::Buy, Funding::Budget { .. }) => {
				self.balances
					.spend_locked(&order.account, config.quote, quote_amount)?;
			}
			(Side::Buy, Funding::Locked { .. }) => {
				self.balances
					.spend_locked(&order.account, config.quote, quote_amount)?;
				let at_limit =
					quote_units(config, order.price_ticks, lots).ok_or(CoreError::Overflow)?;
				let refund = at_limit
					.checked_sub(quote_amount)
					.ok_or(CoreError::Overflow)?;
				self.balances.unlock(&order.account, config.quote, refund)?;
			}
			(Side::Sell, _) => {
				self.balances
					.spend_locked(&order.account, config.base, base_amount)?;
			}
		}
		match order.side {
			Side::Buy => self
				.balances
				.spend_locked(&maker.account, config.base, base_amount)?,
			Side::Sell => self
				.balances
				.spend_locked(&maker.account, config.quote, quote_amount)?,
		}

		// Receive, net of fees; the fees go to the fee account.
		let buyer_gets = base_amount
			.checked_sub(fill.buyer_fee())
			.ok_or(CoreError::Overflow)?;
		let seller_gets = quote_amount
			.checked_sub(fill.seller_fee())
			.ok_or(CoreError::Overflow)?;
		self.balances
			.credit(&fill.buyer(), config.base, buyer_gets)?;
		self.balances
			.credit(&fill.seller(), config.quote, seller_gets)?;
		self.balances
			.credit(&fill.fee_account, config.base, fill.buyer_fee())?;
		self.balances
			.credit(&fill.fee_account, config.quote, fill.seller_fee())?;

		let left = maker.remaining_lots - lots;
		if left == 0 {
			self.remove_order(maker.id)?;
		} else if let Some(resting) = self.orders.get_mut(&maker.id) {
			resting.remaining_lots = left;
		}
		if let Some(market) = self.markets.get_mut(&order.market) {
			market.reference_price_ticks = maker.price_ticks;
		}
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
