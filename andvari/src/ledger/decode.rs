//! Reading a ledger back: the fields a snapshot holds, and what must hold of them.

use super::{AgentGrant, ChainCursor, Ledger, LedgerConfig, Payout, Waiting};
use crate::{
	nonce::NonceWindow,
	rows::{Rows, StoredBalances, StoredLegs},
};
use clob_engine_core::{AccountId, AgentId, EngineMode, GroupId, Matcher, Timestamp};
use clob_primitives::{AssetKind, Epoch, MarketConfig, MarketId, Seq, WithdrawId};
use scale_codec::{Decode, Error, Input};
use std::collections::BTreeMap;

/// The fields that `Encode` writes for a [`Ledger`], in that order and not checked.
#[derive(Decode)]
pub(crate) struct Stored {
	last_seq: Seq,
	last_timestamp: Timestamp,
	epoch: Epoch,
	mode: EngineMode,
	treasury: Option<AccountId>,
	fee_account: Option<AccountId>,
	markets: BTreeMap<MarketId, MarketConfig>,
	balances: StoredBalances,
	/// Each window as the nonces it lists.
	nonces: BTreeMap<AccountId, Vec<u64>>,
	agents: BTreeMap<AccountId, BTreeMap<AgentId, AgentGrant>>,
	open_legs: StoredLegs,
	applied: BTreeMap<GroupId, Seq>,
	chain: Option<ChainCursor>,
	payouts: BTreeMap<WithdrawId, Payout>,
	waiting: BTreeMap<WithdrawId, Waiting>,
}

/// Decodes what `Encode` writes, with the checks of a snapshot but for its checksum and its hash.
impl Decode for Ledger {
	fn decode<I: Input>(input: &mut I) -> Result<Self, Error> {
		Ok(Ledger::from_stored(Stored::decode(input)?)?)
	}
}

impl Ledger {
	/// Refuses a state no record could have left. The configuration is the default; set it
	/// before the next record.
	pub(crate) fn from_stored(stored: Stored) -> Result<Ledger, &'static str> {
		let mut windows = BTreeMap::new();
		for (account, used) in stored.nonces {
			windows.insert(account, NonceWindow::from_stored(used)?);
		}
		let ledger = Ledger {
			last_seq: stored.last_seq,
			last_timestamp: stored.last_timestamp,
			epoch: stored.epoch,
			mode: stored.mode,
			treasury: stored.treasury,
			fee_account: stored.fee_account,
			markets: stored.markets,
			rows: Rows::from_stored(stored.balances, windows, stored.open_legs)?,
			agents: stored.agents,
			applied: stored.applied,
			chain: stored.chain,
			payouts: stored.payouts,
			waiting: stored.waiting,
			config: LedgerConfig::default(),
		};
		ledger.check_state()?;
		Ok(ledger)
	}

	/// What every record leaves true and later ones rely on.
	pub(super) fn check_state(&self) -> Result<(), &'static str> {
		if !self.markets.values().all(|config| config.is_valid()) {
			return Err("a market has an invalid config");
		}
		if self.agents.values().any(BTreeMap::is_empty) {
			return Err("an account without agent grants is stored");
		}
		let open = |((_, market), legs)| legs > 0 && self.markets.contains_key(&market);
		if !self.rows.legs().all(open) {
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
		let mut open = StoredLegs::new();
		for key in orders.chain(stops) {
			let count = open.entry(key).or_insert(0);
			*count = count.checked_add(1).ok_or("the open orders overflow")?;
		}
		if !self.rows.legs().eq(open) {
			return Err("the open legs are not the open orders and stops");
		}
		let orders = matcher.open_orders().map(|o| (o.account, o.nonce));
		let stops = matcher.open_stops().map(|s| (s.account, s.nonce));
		// A nonce that could still be used would give a second order the place of the first in the
		// matcher's nonce index.
		let spent = |(account, nonce): (AccountId, u64)| {
			let window = self.rows.get(&account).and_then(|row| row.window.as_ref());
			window.is_some_and(|window| !window.is_fresh(nonce))
		};
		if !orders.chain(stops).all(spent) {
			return Err("an order or a stop is open with a nonce that is not spent");
		}
		self.check_supply(matcher)?;
		if self.applied(other) > self.last_seq || matcher.applied(own) > self.last_seq {
			return Err("messages of later records are applied");
		}
		if !self.waiting.is_empty() {
			return Err("a withdraw request waits");
		}
		Ok(())
	}

	/// Whether all the money of each asset, wherever it is, fits `u128`: free, in open payouts,
	/// locked, or waiting as fees. Later records add these up.
	fn check_supply(&self, matcher: &Matcher) -> Result<(), &'static str> {
		let free = self
			.balances()
			.iter()
			.map(|(_, asset, amount)| (asset, amount));
		let paid = self.payouts.values().map(|paid| (paid.asset, paid.amount));
		let held = matcher.locks().chain(matcher.accruals());
		let held = held.map(|(_, asset, amount)| (asset, amount));
		let mut supply: BTreeMap<AssetKind, u128> = BTreeMap::new();
		for (asset, amount) in free.chain(paid).chain(held) {
			let sum = supply.entry(asset).or_insert(0);
			*sum = sum
				.checked_add(amount)
				.ok_or("there is more of an asset than u128 holds")?;
		}
		Ok(())
	}
}
