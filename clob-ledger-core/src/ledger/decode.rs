//! Reading a ledger back: the fields a snapshot holds, and what must hold of them.

use super::{Ledger, LedgerConfig};
use clob_engine_core::{AccountId, GroupId, Matcher};
use clob_primitives::MarketId;
use scale_codec::{Decode, Error, Input};
use std::collections::BTreeMap;

/// Decodes the fields in the order `Encode` writes them and refuses a state no record could have
/// left. The configuration is the default; set it before the next record.
impl Decode for Ledger {
	fn decode<I: Input>(input: &mut I) -> Result<Self, Error> {
		let ledger = Ledger {
			last_seq: Decode::decode(input)?,
			last_timestamp: Decode::decode(input)?,
			epoch: Decode::decode(input)?,
			mode: Decode::decode(input)?,
			treasury: Decode::decode(input)?,
			fee_account: Decode::decode(input)?,
			markets: Decode::decode(input)?,
			available: Decode::decode(input)?,
			nonces: Decode::decode(input)?,
			agents: Decode::decode(input)?,
			open_legs: Decode::decode(input)?,
			applied: Decode::decode(input)?,
			chain: Decode::decode(input)?,
			payouts: Decode::decode(input)?,
			waiting: Decode::decode(input)?,
			config: LedgerConfig::default(),
		};
		ledger.check_state()?;
		Ok(ledger)
	}
}

impl Ledger {
	/// What every record leaves true and later ones rely on.
	pub(super) fn check_state(&self) -> Result<(), &'static str> {
		if !self.markets.values().all(|config| config.is_valid()) {
			return Err("a market has an invalid config");
		}
		if self.agents.values().any(BTreeMap::is_empty) {
			return Err("an account without agent grants is stored");
		}
		let open = |((_, market), legs): (&(AccountId, MarketId), &u32)| {
			*legs > 0 && self.markets.contains_key(market)
		};
		if !self.open_legs.iter().all(open) {
			return Err("no legs, or legs in a market that is not listed, are stored");
		}
		if self
			.chain
			.is_some_and(|cursor| cursor.seen > cursor.expected)
		{
			return Err("a chain block has more inputs than it announced");
		}
		if self.payouts.values().any(|payout| payout.amount == 0) {
			return Err("a payout of nothing is stored");
		}
		for (id, request) in &self.waiting {
			if request.amount == 0 {
				return Err("a withdraw request waits for nothing");
			}
			if self.payouts.contains_key(id) {
				return Err("a withdraw request waits that is answered already");
			}
		}
		Ok(())
	}

	/// Whether this ledger, in group `own`, and `matcher`, the only other group, can go on
	/// together on one journal: nothing is in transit, and they agree on what both keep.
	pub(crate) fn check_joined(
		&self,
		own: GroupId,
		matcher: &Matcher,
		other: GroupId,
	) -> Result<(), &'static str> {
		if self.last_seq != matcher.last_seq() || self.last_timestamp != matcher.last_timestamp() {
			return Err("the halves are at another seq or time");
		}
		if self.mode != matcher.mode() || self.fee_account != matcher.fee_account() {
			return Err("the halves have another mode or fee account");
		}
		let markets = matcher.markets().map(|(id, market)| (id, market.config));
		if !markets.eq(self.markets.iter().map(|(id, config)| (*id, *config))) {
			return Err("the halves have other markets");
		}
		let orders = matcher.open_orders().map(|o| (o.account, o.market));
		let stops = matcher.open_stops().map(|s| (s.account, s.market));
		let mut open: BTreeMap<(AccountId, MarketId), u32> = BTreeMap::new();
		for key in orders.chain(stops) {
			let count = open.entry(key).or_insert(0);
			*count = count.checked_add(1).ok_or("the open orders overflow")?;
		}
		if self.open_legs != open {
			return Err("the open legs are not the open orders and stops");
		}
		if self.applied(other) > self.last_seq || matcher.applied(own) > self.last_seq {
			return Err("messages of later records are applied");
		}
		if !self.waiting.is_empty() {
			return Err("a withdraw request waits");
		}
		Ok(())
	}
}
