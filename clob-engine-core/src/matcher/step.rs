//! A record at work on the matcher for one account.

use super::{
	legs::LegTally, pool::Pool, queue::TriggeredQueue, rows::Held, EngineMode, FillCap, Market,
	Matcher, MatcherError, Order, Stop,
};
use crate::{AccountId, Funds, Message, OrderId, Output, Side};
use clob_primitives::{MarketId, Seq};
use std::collections::{BTreeMap, BTreeSet};

/// The parts of a [`Matcher`] while a record acts for one account. The rows of the accounts are
/// not among them: `held` borrows those, so nothing that runs here can read them past it.
pub(super) struct Step<'a> {
	pub(super) held: Held<'a>,
	pub(super) mode: EngineMode,
	pub(super) fee_account: Option<AccountId>,
	pub(super) fill_cap: FillCap,
	pub(super) markets: &'a mut BTreeMap<MarketId, Market>,
	pub(super) pool: &'a mut Pool,
	pub(super) orders: &'a mut BTreeMap<OrderId, Order>,
	pub(super) stops: &'a mut BTreeMap<OrderId, Stop>,
	pub(super) stops_by_trigger: &'a mut BTreeMap<(MarketId, Side, u64, OrderId), ()>,
	pub(super) stops_by_market: &'a mut BTreeSet<(MarketId, OrderId)>,
	pub(super) triggered: &'a mut TriggeredQueue,
	pub(super) legs: &'a mut LegTally,
	/// Set it with the first change of a record, before anything after that can fail.
	pub(super) changed: &'a mut bool,
}

impl Matcher {
	/// Starts to act for `account`. Its row is back in its place when the step is dropped.
	pub(super) fn step(&mut self, account: AccountId) -> Step<'_> {
		Step {
			held: Held::new(&mut self.rows, account),
			mode: self.mode,
			fee_account: self.fee_account,
			fill_cap: self.fill_cap,
			markets: &mut self.markets,
			pool: &mut self.pool,
			orders: &mut self.orders,
			stops: &mut self.stops,
			stops_by_trigger: &mut self.stops_by_trigger,
			stops_by_market: &mut self.stops_by_market,
			triggered: &mut self.triggered,
			legs: &mut self.legs,
			changed: &mut self.changed,
		}
	}
}

/// The account that `message` acts for.
pub(super) fn acting(message: &Message) -> AccountId {
	match message {
		Message::Place { order, .. } => order.account,
		Message::Amend { amend, .. } => amend.account,
		Message::Cancel { cancel } => cancel.account,
		Message::CancelAll { cancel } => cancel.account,
		Message::PlaceStop { stop, .. } => stop.account,
		Message::ReleaseFor { account, .. } => *account,
	}
}

impl Step<'_> {
	/// Does what `message` asks for. `seq` is the id of an order or a stop it places.
	pub(super) fn message(
		&mut self,
		seq: Seq,
		message: &Message,
	) -> Result<Vec<Output>, MatcherError> {
		match message {
			Message::Place { order, funds } => {
				self.check_nonce(order.account, order.nonce)?;
				self.attach(&order.account, *funds)?;
				self.legs.opened(order.account, order.market)?;
				self.place_order(seq, order, *funds)
			}
			Message::Amend { amend, base, quote } => self.amend(seq, amend, *base, *quote),
			Message::Cancel { cancel } => self.cancel(cancel),
			Message::CancelAll { cancel } => self.cancel_all(cancel),
			Message::PlaceStop { stop, funds } => {
				self.check_nonce(stop.account, stop.nonce)?;
				self.attach(&stop.account, *funds)?;
				self.legs.opened(stop.account, stop.market)?;
				self.place_stop(seq, stop)
			}
			Message::ReleaseFor {
				account,
				asset,
				need,
				..
			} => self.release_for(account, *asset, *need),
		}
	}

	/// Takes in the funds of an order or a stop.
	fn attach(&mut self, account: &AccountId, funds: Funds) -> Result<(), MatcherError> {
		self.pool.attach(account, funds)?;
		*self.changed |= funds.amount > 0;
		Ok(())
	}

	/// Refuses the nonce of an order or a stop that is still open. The nonce index has room for
	/// one, so the older could no longer be found by its nonce.
	fn check_nonce(&self, account: AccountId, nonce: u64) -> Result<(), MatcherError> {
		if self.open_id(&account, nonce).is_some() {
			return Err(MatcherError::NonceInUse { account, nonce });
		}
		Ok(())
	}

	/// The resting order or stop that `account` placed with `nonce`.
	pub(super) fn open_id(&self, account: &AccountId, nonce: u64) -> Option<OrderId> {
		self.held.read(account, |row| row.nonces.get(nonce))
	}

	/// The resting orders and stops of `account`, by ascending id.
	pub(super) fn open_ids(&self, account: &AccountId) -> Vec<OrderId> {
		self.held
			.read(account, |row| row.ids.iter().map(|(id, ())| id).collect())
	}
}
