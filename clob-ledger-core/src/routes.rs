//! Which matcher group owns a market.

use clob_engine_core::GroupId;
use clob_primitives::MarketId;
use std::collections::BTreeMap;

/// The map from markets to matcher groups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Routes {
	by_market: BTreeMap<MarketId, GroupId>,
	default: GroupId,
}

impl Routes {
	/// Sends every market to `group`.
	pub fn single(group: GroupId) -> Routes {
		Routes::by_market(BTreeMap::new(), group)
	}

	/// Sends each market to its group in `map`, and every other market to `default`.
	pub fn by_market(map: BTreeMap<MarketId, GroupId>, default: GroupId) -> Routes {
		Routes {
			by_market: map,
			default,
		}
	}

	/// The group that owns `market`.
	pub fn group_of(&self, market: MarketId) -> GroupId {
		self.by_market.get(&market).copied().unwrap_or(self.default)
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

	#[test]
	fn by_market_looks_the_group_up() {
		let routes = Routes::by_market(BTreeMap::from([(0, 5), (7, 2)]), 3);
		let groups = [0, 7, 1, MarketId::MAX].map(|market| routes.group_of(market));
		assert_eq!(groups, [5, 2, 3, 3]);
	}
}
