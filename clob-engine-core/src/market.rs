//! What must hold of a market that the chain lists or changes. The ledger and the matcher both
//! hear of it and must agree, so both ask here.

use clob_primitives::{MarketConfig, MarketId};

/// A market that the chain would not have accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MarketFault {
	/// Its config or its first price is not valid.
	#[error("market {0} is not valid")]
	Invalid(MarketId),
	/// The update changes a field that is fixed at listing.
	#[error("market {0} changes a field that is fixed at listing")]
	Changed(MarketId),
}

/// Checks a new market: a valid config, and a first price in ticks that is not 0.
pub fn check_listing(
	id: MarketId,
	config: &MarketConfig,
	initial_price_ticks: u64,
) -> Result<(), MarketFault> {
	if config.is_valid() && initial_price_ticks > 0 {
		Ok(())
	} else {
		Err(MarketFault::Invalid(id))
	}
}

/// Checks new rules for a listed market: a valid config with the assets, the tick size, and the
/// lot size of `current`.
pub fn check_update(
	id: MarketId,
	current: &MarketConfig,
	config: &MarketConfig,
) -> Result<(), MarketFault> {
	if !config.is_valid() {
		return Err(MarketFault::Invalid(id));
	}
	let units = |c: &MarketConfig| (c.base, c.quote, c.tick_size, c.lot_size);
	if units(current) != units(config) {
		return Err(MarketFault::Changed(id));
	}
	Ok(())
}
