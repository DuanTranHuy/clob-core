//! Markets and the exchange mode, as the chain reports them.

use super::{Matcher, MatcherError};
use crate::{input::EngineMode, Book, Market, Output, RejectReason};
use clob_primitives::{MarketConfig, MarketId};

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

	/// Tracks the exchange mode. Once frozen, only a new epoch makes the matcher active
	/// again, so the `Active` that the chain reports just before it is ignored.
	pub(super) fn mode_changed(&mut self, mode: EngineMode) {
		if self.mode == EngineMode::Frozen && mode == EngineMode::Active {
			return;
		}
		self.mode = mode;
	}
}
