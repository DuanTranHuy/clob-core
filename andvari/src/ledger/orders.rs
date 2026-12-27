//! `PlaceOrder`, `PlaceStop`, `Amend`, `CancelOrder`, and `CancelAll`: the ledger's half of the
//! checks, the debit, and the message that carries the funds. Checks that need the book are the
//! matcher's.

use super::{Ledger, LedgerError, Outbound, Step};
use crate::rows::Row;
use clob_engine_core::{
	lock::{
		lock_of, order_funds, order_is_well_formed, stop_is_well_formed, stop_lock, OrderFunds,
	},
	AccountId, Amend, CancelAll, CancelOrder, CancelTarget, EngineMode, Funds, Message, Output,
	PlaceOrder, PlaceStop, RejectReason, Side, Signer, Timestamp,
};
use clob_primitives::{AssetKind, MarketConfig, MarketId};
use std::collections::BTreeSet;

/// The answer to an order or a stop that is refused here.
fn order_rejected(account: AccountId, nonce: u64, reason: RejectReason) -> Output {
	Output::OrderRejected {
		account,
		nonce,
		reason,
	}
}

/// What an order and a stop have in common for the ledger.
struct Placement<'a> {
	account: AccountId,
	market: MarketId,
	nonce: u64,
	signer: &'a Signer,
}

/// The funds an order or a stop needs.
struct Wanted {
	asset: AssetKind,
	/// `None` for all that is free, which must be more than nothing.
	amount: Option<u128>,
}

impl Wanted {
	/// What to take from `row`, whose balance must cover it. Nothing is taken yet.
	fn out_of(self, row: &Row) -> Result<Funds, RejectReason> {
		let Wanted { asset, amount } = self;
		let free = row.free(asset);
		let affordable = amount.map_or(free > 0, |amount| amount <= free);
		if !affordable {
			return Err(RejectReason::InsufficientBalance);
		}
		let amount = amount.unwrap_or(free);
		Ok(Funds { asset, amount })
	}
}

/// The answer to a cancel-all that is refused. It does not say that the nonce was used.
fn cancel_all_rejected(cancel: &CancelAll, reason: RejectReason) -> Output {
	Output::CancelRejected {
		account: cancel.account,
		target: CancelTarget::Nonce(cancel.nonce),
		reason: (reason != RejectReason::NonceReused).then_some(reason),
	}
}

/// The `(base, quote)` to attach to `amend`: of each asset what the amended order would lock if
/// it were on that asset's side, or all that is free if that is less.
///
/// `Amend` names no side, so the ledger cannot tell which of the two matters. The matcher adds
/// the old lock and passes the amend if that covers the new one. More than the whole new lock
/// could not change its answer, and with less attached there was no more to give, so it answers
/// as if it saw the whole free balance. A lock that does not fit `u128` may be on the side the
/// order is not on, so it is not refused here.
///
/// One case is different: when the free balance plus the old lock exceeds `u128::MAX`, release
/// 0.2.1 answers `Overflow`, and here the amend may pass. The supply rule on
/// [`Matcher`](clob_engine_core::Matcher), that an asset's whole supply fits `u128`, excludes it.
pub(crate) fn amend_funds(
	config: &MarketConfig,
	amend: &Amend,
	free_base: u128,
	free_quote: u128,
) -> (u128, u128) {
	let attach = |side, free: u128| {
		lock_of(config, side, amend.price_ticks, amend.qty_lots)
			.map_or(free, |(_, lock)| lock.min(free))
	};
	(attach(Side::Sell, free_base), attach(Side::Buy, free_quote))
}

impl Ledger {
	/// How many orders and stops of `account` in `market` were sent to the matcher and are not
	/// reported finished yet.
	pub fn open_legs(&self, account: &AccountId, market: MarketId) -> u32 {
		self.rows.get(account).map_or(0, |row| row.legs(market))
	}

	/// Why an input `signer` signed for `account` would be refused at `now` before its nonce is
	/// looked at, or `None` if the signer may act. Such a refusal changes nothing, so a gateway
	/// may answer it from here and write no record.
	pub fn signer_rejection(
		&self,
		account: &AccountId,
		signer: &Signer,
		now: Timestamp,
	) -> Option<RejectReason> {
		self.check_signer(account, signer, now).err()
	}

	/// The `CancelRejected` a `CancelAll` record stamped `now` would answer, or `None` when it
	/// would spend its nonce and cancel. A rejected cancel-all changes nothing, so it needs no
	/// record.
	pub fn cancel_all_rejection(&self, now: Timestamp, cancel: &CancelAll) -> Option<Output> {
		self.check_signer(&cancel.account, &cancel.signer, now)
			.and_then(|()| self.check_nonce(&cancel.account, &cancel.signer, cancel.nonce, now))
			.err()
			.map(|reason| cancel_all_rejected(cancel, reason))
	}

	/// Debits what `order` needs, counts an open leg, and sends the order with its funds to the
	/// market's group; the matcher's outputs are the answer. The signer check runs first and
	/// spends nothing. After it, a fresh nonce is used up even if a later check rejects the
	/// order, so a signed order can be submitted at most once.
	pub(super) fn place_order(
		&mut self,
		now: Timestamp,
		order: &PlaceOrder,
		step: &mut Step,
	) -> Result<(), LedgerError> {
		let placement = Placement {
			account: order.account,
			market: order.market,
			nonce: order.nonce,
			signer: &order.signer,
		};
		let wanted = self.wanted_by(now, order);
		self.place(now, placement, wanted, step, |funds| Message::Place {
			order: *order,
			funds,
		})
	}

	/// Debits what `stop` locks, counts an open leg, and sends the stop with its funds to the
	/// market's group. The signer check and the nonce work as in `place_order`.
	///
	/// Whether the stop would trigger at once, and whether the account has a slot left, only the
	/// matcher can tell. So a stop that fails one of those checks and also the lock or the funds
	/// check is answered with the latter.
	pub(super) fn place_stop(
		&mut self,
		now: Timestamp,
		stop: &PlaceStop,
		step: &mut Step,
	) -> Result<(), LedgerError> {
		let placement = Placement {
			account: stop.account,
			market: stop.market,
			nonce: stop.nonce,
			signer: &stop.signer,
		};
		let wanted = self.wanted_by_stop(now, stop);
		self.place(now, placement, wanted, step, |funds| Message::PlaceStop {
			stop: *stop,
			funds,
		})
	}

	/// Checks the signer, the nonce, and the funds, in that order, then debits the funds, spends
	/// the nonce, counts an open leg, and addresses the message to the market's group. `wanted`
	/// holds the first of the checks between the nonce and the funds that failed; it counts only
	/// if the nonce is fresh.
	///
	/// The account's row is found once and written at the end, when nothing can fail any more.
	fn place(
		&mut self,
		now: Timestamp,
		placement: Placement,
		wanted: Result<Wanted, RejectReason>,
		step: &mut Step,
		message: impl FnOnce(Funds) -> Message,
	) -> Result<(), LedgerError> {
		let Placement {
			account,
			market,
			nonce,
			signer,
		} = placement;
		if let Err(reason) = self.check_signer(&account, signer, now) {
			step.outputs.push(order_rejected(account, nonce, reason));
			return Ok(());
		}
		let sent = self.rows.change(&account, |row| {
			if let Err(reason) = row.check_nonce(signer, nonce, now) {
				return Ok(Err(reason));
			}
			let funds = wanted.and_then(|wanted| wanted.out_of(row));
			if let Ok(Funds { asset, amount }) = funds {
				let legs = row.legs(market);
				let legs = legs.checked_add(1).ok_or(LedgerError::Overflow)?;
				// Cannot fail: it takes at most what is free.
				row.debit(asset, amount)?;
				row.set_legs(market, legs);
			}
			row.spend_nonce(nonce);
			Ok::<_, LedgerError>(funds)
		})?;
		match sent {
			Ok(funds) => step.messages.push(Outbound {
				to: self.config.routes.group_of(market),
				message: message(funds),
			}),
			Err(reason) => step.outputs.push(order_rejected(account, nonce, reason)),
		}
		Ok(())
	}

	/// Debits what `amend` could need of either asset and sends it to the market's group; the
	/// matcher finds the order, makes the other checks, and returns what is not used. The order
	/// keeps its leg, so no other is opened. The signer check and the nonce work as in
	/// `place_order`.
	pub(super) fn amend(
		&mut self,
		now: Timestamp,
		amend: &Amend,
		step: &mut Step,
	) -> Result<(), LedgerError> {
		let rejected = |reason| Output::AmendRejected {
			account: amend.account,
			market: amend.market,
			order_nonce: amend.order_nonce,
			nonce: amend.nonce,
			reason,
		};
		if let Err(reason) = self.check_signer(&amend.account, &amend.signer, now) {
			step.outputs.push(rejected(reason));
			return Ok(());
		}
		let config = self.tradable(now, amend.expiry, amend.market).copied();
		let sent = self.rows.change(&amend.account, |row| {
			if let Err(reason) = row.check_nonce(&amend.signer, amend.nonce, now) {
				return Ok(Err(reason));
			}
			// Without an open leg there is no order to amend.
			let config = config.and_then(|config| match row.legs(amend.market) {
				0 => Err(RejectReason::UnknownOrder),
				_ => Ok(config),
			});
			let funds = match config {
				Ok(config) => {
					let (free_base, free_quote) = (row.free(config.base), row.free(config.quote));
					let (base, quote) = amend_funds(&config, amend, free_base, free_quote);
					// Neither debit can fail: each takes at most what is free, and a valid market
					// has two distinct assets.
					row.debit(config.base, base)?;
					row.debit(config.quote, quote)?;
					Ok((base, quote))
				}
				Err(reason) => Err(reason),
			};
			row.spend_nonce(amend.nonce);
			Ok::<_, LedgerError>(funds)
		})?;
		match sent {
			Ok((base, quote)) => step.messages.push(Outbound {
				to: self.config.routes.group_of(amend.market),
				message: Message::Amend {
					amend: *amend,
					base,
					quote,
				},
			}),
			Err(reason) => step.outputs.push(rejected(reason)),
		}
		Ok(())
	}

	/// The checks every input that can trade starts with, after its nonce: the signature has
	/// not expired, the exchange is active, the market is listed and enabled, and fees have
	/// somewhere to go. Returns the market's rules.
	fn tradable(
		&self,
		now: Timestamp,
		expiry: Timestamp,
		market: MarketId,
	) -> Result<&MarketConfig, RejectReason> {
		if now >= expiry {
			return Err(RejectReason::Expired);
		}
		if self.mode != EngineMode::Active {
			return Err(RejectReason::NotActive);
		}
		let config = self
			.markets
			.get(&market)
			.ok_or(RejectReason::UnknownMarket)?;
		if !config.enabled {
			return Err(RejectReason::MarketDisabled);
		}
		if self.fee_account.is_none() {
			return Err(RejectReason::FeeAccountUnset);
		}
		Ok(config)
	}

	/// What `order` needs, or the first check it fails. The balance is not looked at.
	fn wanted_by(&self, now: Timestamp, order: &PlaceOrder) -> Result<Wanted, RejectReason> {
		let config = self.tradable(now, order.expiry, order.market)?;
		if !order_is_well_formed(order) {
			return Err(RejectReason::InvalidOrder);
		}
		Ok(
			match order_funds(config, order).ok_or(RejectReason::Overflow)? {
				OrderFunds::Lock { asset, amount } => Wanted {
					asset,
					amount: Some(amount),
				},
				// How much a market buy spends depends on the book, so all the free quote goes
				// with it and the rest comes back. It needs some to start.
				OrderFunds::QuoteBudget => Wanted {
					asset: config.quote,
					amount: None,
				},
			},
		)
	}

	/// What `stop` locks, or the first check it fails. The balance is not looked at.
	fn wanted_by_stop(&self, now: Timestamp, stop: &PlaceStop) -> Result<Wanted, RejectReason> {
		let config = self.tradable(now, stop.expiry, stop.market)?;
		if !stop_is_well_formed(config, stop) {
			return Err(RejectReason::InvalidOrder);
		}
		let (asset, amount) = stop_lock(config, stop).ok_or(RejectReason::Overflow)?;
		Ok(Wanted {
			asset,
			amount: Some(amount),
		})
	}

	/// Sends the cancel to the market's group if the account has an open leg there. Without one
	/// there is nothing to cancel, so the ledger answers. Allowed in every mode, and it has no
	/// nonce. The leg stays open until the matcher reports it finished.
	pub(super) fn cancel_order(&self, now: Timestamp, cancel: &CancelOrder, step: &mut Step) {
		let refused = self.signer_rejection(&cancel.account, &cancel.signer, now);
		if refused.is_some() || self.open_legs(&cancel.account, cancel.market) == 0 {
			step.outputs.push(Output::CancelRejected {
				account: cancel.account,
				target: cancel.target,
				reason: refused,
			});
			return;
		}
		step.messages.push(Outbound {
			to: self.config.routes.group_of(cancel.market),
			message: Message::Cancel { cancel: *cancel },
		});
	}

	/// Spends the nonce and sends the cancel to every group with an open leg in scope, in
	/// ascending group id. With no such leg the ledger answers `CancelledAll` with `count = 0`.
	/// Allowed in every mode, like `cancel_order`.
	pub(super) fn cancel_all(&mut self, now: Timestamp, cancel: &CancelAll, step: &mut Step) {
		let groups = self
			.check_signer(&cancel.account, &cancel.signer, now)
			.and_then(|()| {
				let routes = &self.config.routes;
				self.rows.change(&cancel.account, |row| {
					row.check_nonce(&cancel.signer, cancel.nonce, now)?;
					row.spend_nonce(cancel.nonce);
					let markets = row.legs.iter().map(|(market, _)| market);
					let in_scope =
						markets.filter(|market| cancel.market.is_none_or(|scope| scope == *market));
					Ok(in_scope
						.map(|market| routes.group_of(market))
						.collect::<BTreeSet<_>>())
				})
			});
		let groups = match groups {
			Ok(groups) => groups,
			Err(reason) => {
				step.outputs.push(cancel_all_rejected(cancel, reason));
				return;
			}
		};
		if groups.is_empty() {
			step.outputs.push(Output::CancelledAll {
				account: cancel.account,
				market: cancel.market,
				count: 0,
			});
		}
		step.messages.extend(groups.into_iter().map(|to| Outbound {
			to,
			message: Message::CancelAll { cancel: *cancel },
		}));
	}
}
