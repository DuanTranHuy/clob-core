//! Markets and the exchange mode, as the chain reports them.

use super::{Matcher, MatcherError};
use crate::{Book, Output, RejectReason};
use clob_primitives::{MarketConfig, MarketId};
use scale_codec::{Decode, Encode};

/// The on-chain pallet's `Mode` without the draining deadline, which does not matter here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub enum EngineMode {
	/// Normal trading: orders are accepted and matched.
	#[default]
	Active,
	/// Winding down before a freeze: no new orders; cancels and withdrawals still work.
	Draining,
	/// Halted until `Unfrozen`: no trading; accounts exit through emergency withdrawals.
	Frozen,
}

/// A listed market.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Market {
	/// The market's trading rules.
	pub config: MarketConfig,
	/// `initial_price_ticks` from `MarketCreated` until the first trade, then the price of
	/// the last trade.
	pub reference_price_ticks: u64,
	/// The resting orders.
	pub book: Book,
}

impl Matcher {
	/// Lists a market with an empty book.
	pub(super) fn market_created(
		&mut self,
		id: MarketId,
		config: &MarketConfig,
		initial_price_ticks: u64,
	) -> Result<(), MatcherError> {
		if self.markets.contains_key(&id) {
			return Err(MatcherError::MarketExists(id));
		}
		if !config.is_valid() || initial_price_ticks == 0 {
			return Err(MatcherError::InvalidMarket(id));
		}
		self.markets.insert(
			id,
			Market {
				config: *config,
				reference_price_ticks: initial_price_ticks,
				book: Book::default(),
			},
		);
		Ok(())
	}

	/// Applies new fees, bands, limits, and the `enabled` flag. Resting orders stay; a
	/// disabled market takes no new orders. Its stops could no longer run, so disabling a
	/// market drops them as `StopRejected { MarketDisabled }`.
	pub(super) fn market_updated(
		&mut self,
		id: MarketId,
		config: &MarketConfig,
	) -> Result<Vec<Output>, MatcherError> {
		let market = self
			.markets
			.get_mut(&id)
			.ok_or(MatcherError::UnknownMarket(id))?;
		if !config.is_valid() {
			return Err(MatcherError::InvalidMarket(id));
		}
		let current = market.config;
		let same_units = current.base == config.base
			&& current.quote == config.quote
			&& current.tick_size == config.tick_size
			&& current.lot_size == config.lot_size;
		if !same_units {
			return Err(MatcherError::MarketChanged(id));
		}
		market.config = *config;
		if current.enabled && !config.enabled {
			return self.reject_stops_of(id, RejectReason::MarketDisabled);
		}
		Ok(Vec::new())
	}

	/// Tracks the exchange mode. Once frozen, only a new epoch ends it and every mode change is
	/// ignored, such as the `Active` that the chain reports just before the epoch. Otherwise
	/// orders could trade money that an emergency withdrawal already took off the chain.
	pub(super) fn mode_changed(&mut self, mode: EngineMode) {
		if self.mode != EngineMode::Frozen {
			self.mode = mode;
		}
	}
}
