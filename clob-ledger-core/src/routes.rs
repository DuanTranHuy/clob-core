//! Which matcher group owns a market.

use clob_engine_core::GroupId;
use clob_primitives::MarketId;

/// The map from markets to matcher groups. For now one group owns every market.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Routes {
	group: GroupId,
}

impl Routes {
	/// Sends every market to `group`.
	pub fn single(group: GroupId) -> Routes {
		Routes { group }
	}

	/// The group that owns `market`.
	pub fn group_of(&self, _market: MarketId) -> GroupId {
		self.group
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn single_sends_every_market_to_one_group() {
		let routes = Routes::single(4);
		assert_eq!(routes.group_of(0), 4);
		assert_eq!(routes.group_of(MarketId::MAX), 4);
	}
}
