//! Snapshots of a [`Matcher`]: its whole state after some record, as bytes, and what must hold
//! of a state that is read back. [`frame`] has the layout.

use super::{
	legs::LegTally,
	pool::{Pool, StoredPool},
	queue::TriggeredQueue,
	rows::{Rows, StoredIds, StoredNonces},
	EngineMode, Market, Matcher, Order, Stop,
};
use crate::{
	frame, lock::lock_of, AccountId, Book, FeeInterval, FillCap, GroupId, OrderId, Side, StopKind,
	TimeInForce, Timestamp,
};
use clob_primitives::{AssetKind, MarketConfig, MarketId, Seq};
use scale_codec::{Decode, Error, Input};
use std::collections::{BTreeMap, BTreeSet};

/// The first eight bytes of every encoded matcher snapshot.
pub const MATCHER_SNAPSHOT_MAGIC: [u8; 8] = *b"CLOBSNAP";
/// The version of the matcher snapshot format, which tracks the encoding of the matcher's state.
/// Versions up to 7 held the engine of releases 0.1 and 0.2, accounts included. Bytes of any
/// other version are refused, never skipped.
pub const MATCHER_SNAPSHOT_VERSION: u32 = 8;

/// Encodes a snapshot of `matcher` after record `matcher.last_seq()`. The fill cap and the fee
/// interval are configuration and not in it.
pub fn encode_matcher_snapshot(matcher: &Matcher) -> Vec<u8> {
	frame::encode(
		MATCHER_SNAPSHOT_MAGIC,
		MATCHER_SNAPSHOT_VERSION,
		matcher.last_seq,
		matcher,
	)
}

/// Decodes and checks a snapshot that must hold the state after record `seq`. Pass the fill cap
/// and the fee interval the journal is written with: a snapshot cannot tell if they are wrong.
/// The error names the first check that failed.
///
/// The checksum and the hash find damage, not forgery: whoever writes the bytes can write both to
/// match. Take the bytes from a source you trust, or compare the state hash with one you trust.
pub fn decode_matcher_snapshot(
	bytes: &[u8],
	seq: Seq,
	fill_cap: FillCap,
	fee_interval: FeeInterval,
) -> Result<Matcher, &'static str> {
	let matcher = frame::decode(
		MATCHER_SNAPSHOT_MAGIC,
		MATCHER_SNAPSHOT_VERSION,
		bytes,
		seq,
		Matcher::from_stored,
	)?;
	if matcher.last_seq != seq {
		return Err("the state is at another seq");
	}
	Ok(matcher
		.with_fill_cap(fill_cap)
		.with_fee_interval(fee_interval))
}

/// The fields that `Encode` writes for a [`Matcher`], in that order and not checked.
#[derive(Decode)]
struct Stored {
	last_seq: Seq,
	last_timestamp: Timestamp,
	mode: EngineMode,
	fee_account: Option<AccountId>,
	markets: BTreeMap<MarketId, Market>,
	pool: StoredPool,
	orders: BTreeMap<OrderId, Order>,
	by_account: StoredIds,
	by_nonce: StoredNonces,
	applied: BTreeMap<GroupId, Seq>,
	stops: BTreeMap<OrderId, Stop>,
	stops_by_trigger: BTreeMap<(MarketId, Side, u64, OrderId), ()>,
	triggered: Vec<OrderId>,
}

impl Matcher {
	/// Builds the fields that the encoding leaves out and refuses a state no record could have
	/// left. The fill cap and the fee interval are the defaults; set them before the next record.
	fn from_stored(stored: Stored) -> Result<Matcher, &'static str> {
		let (pool, balances) = Pool::from_stored(stored.pool)?;
		let mut matcher = Matcher {
			last_seq: stored.last_seq,
			last_timestamp: stored.last_timestamp,
			mode: stored.mode,
			fee_account: stored.fee_account,
			markets: stored.markets,
			rows: Rows::from_stored(balances, stored.by_account, stored.by_nonce),
			pool,
			orders: stored.orders,
			applied: stored.applied,
			stops: stored.stops,
			stops_by_trigger: stored.stops_by_trigger,
			triggered: TriggeredQueue::from_stored(stored.triggered)?,
			stops_by_market: BTreeSet::new(),
			legs: LegTally::default(),
			changed: false,
			fill_cap: FillCap::default(),
			fee_interval: FeeInterval::default(),
		};
		matcher.check_state()?;
		let orders = matcher.orders.values().map(|o| (o.account, o.market));
		let stops = matcher.stops.values().map(|s| (s.account, s.market));
		for (account, market) in orders.chain(stops) {
			let counted = matcher.rows.change(&account, |row| row.take_slot(market));
			counted.ok_or("the open orders overflow")?;
		}
		let stops = matcher.stops.values().map(|stop| (stop.market, stop.id));
		matcher.stops_by_market = stops.collect();
		Ok(matcher)
	}
}

/// Decodes what `Encode` writes, with the checks of a snapshot but for its checksum and its hash.
impl Decode for Matcher {
	fn decode<I: Input>(input: &mut I) -> Result<Self, Error> {
		Ok(Matcher::from_stored(Stored::decode(input)?)?)
	}
}

/// The indexes and the locks that the orders and the stops of a matcher imply.
#[derive(Default)]
struct Implied {
	books: BTreeMap<MarketId, Book>,
	by_account: StoredIds,
	by_nonce: StoredNonces,
	stops_by_trigger: BTreeMap<(MarketId, Side, u64, OrderId), ()>,
	locks: BTreeMap<(AccountId, AssetKind), u128>,
}

impl Implied {
	/// Adds the order or stop `id`, which locks `amount` of `asset`.
	fn open(
		&mut self,
		(account, id, nonce): (AccountId, OrderId, u64),
		(asset, amount): (AssetKind, u128),
	) -> Result<(), &'static str> {
		self.by_account.insert((account, id));
		if self.by_nonce.insert((account, nonce), id).is_some() {
			return Err("two orders or stops of an account share a nonce");
		}
		let lock = self.locks.entry((account, asset)).or_insert(0);
		*lock = lock.checked_add(amount).ok_or("the locks overflow")?;
		Ok(())
	}
}

impl Matcher {
	/// Makes the state of a matcher whose record `seq` failed halfway one that [`check_state`]
	/// refuses, whatever the record did before it failed. It lists the id `seq` as open. No sound
	/// state has an order or a stop of that id, since `seq` is above `last_seq`, and without one
	/// the index is wrong. No money moves.
	///
	/// [`check_state`]: Matcher::check_state
	#[cold]
	pub(super) fn spoil(&mut self, seq: Seq) {
		self.rows
			.change(&AccountId([0; 20]), |row| row.ids.set(seq, ()));
	}

	/// What every record leaves true and later ones rely on. Decoding refuses a state that
	/// breaks any of it, since applying a record to it could fail or answer wrongly.
	pub(super) fn check_state(&self) -> Result<(), &'static str> {
		for market in self.markets.values() {
			if !market.config.is_valid() || market.reference_price_ticks == 0 {
				return Err("a market has an invalid config or price");
			}
		}
		let mut implied = Implied {
			books: self
				.markets
				.keys()
				.map(|id| (*id, Book::default()))
				.collect(),
			..Implied::default()
		};
		self.check_orders(&mut implied)?;
		self.check_stops(&mut implied)?;
		if !implied
			.books
			.values()
			.eq(self.markets.values().map(|market| &market.book))
		{
			return Err("the books do not hold exactly the orders");
		}
		let listed = self.rows.ids().eq(implied.by_account.iter().copied());
		let by_nonce = implied.by_nonce.iter().map(|(key, id)| (*key, *id));
		if !listed || !self.rows.nonces().eq(by_nonce) {
			return Err("an index does not list exactly the orders and stops");
		}
		if self.stops_by_trigger != implied.stops_by_trigger {
			return Err("the trigger index does not list exactly the pending stops");
		}
		let locks = implied
			.locks
			.iter()
			.map(|((account, asset), amount)| (*account, *asset, *amount));
		if !self.rows.locks().eq(locks) {
			return Err("the locked funds are not what the orders and stops lock");
		}
		Ok(())
	}

	fn listed(&self, market: MarketId) -> Result<&MarketConfig, &'static str> {
		self.markets
			.get(&market)
			.map(|market| &market.config)
			.ok_or("an order or a stop is in a market that is not listed")
	}

	fn check_orders(&self, implied: &mut Implied) -> Result<(), &'static str> {
		for (id, order) in &self.orders {
			// The id is the seq that placed the order, and the priority that seq or a later one.
			let placed =
				*id == order.id && *id <= order.priority && order.priority <= self.last_seq;
			let can_rest = matches!(order.tif, TimeInForce::Gtc | TimeInForce::PostOnly);
			if !placed || !can_rest || order.price_ticks == 0 || order.remaining_lots == 0 {
				return Err("an order could not rest like this");
			}
			let config = self.listed(order.market)?;
			let lock = lock_of(config, order.side, order.price_ticks, order.remaining_lots)
				.ok_or("the lock of an order overflows")?;
			implied.open((order.account, *id, order.nonce), lock)?;
			implied.books.entry(order.market).or_default().insert(
				order.side,
				order.price_ticks,
				order.priority,
				*id,
			);
		}
		Ok(())
	}

	fn check_stops(&self, implied: &mut Implied) -> Result<(), &'static str> {
		for (id, stop) in &self.stops {
			// Whoever owns the two: the stop would replace the order when it runs and rests.
			if self.orders.contains_key(id) {
				return Err("an order and a stop share an id");
			}
			let priced = (stop.kind == StopKind::Limit) == (stop.price_ticks > 0);
			let placed = *id == stop.id && *id <= self.last_seq;
			if !placed || !priced || stop.trigger_ticks == 0 || stop.qty_lots == 0 {
				return Err("a stop could not wait like this");
			}
			let config = self.listed(stop.market)?;
			let (asset, lock) = lock_of(config, stop.side, stop.price_ticks, stop.qty_lots)
				.ok_or("the lock of a stop overflows")?;
			// A stop-market buy locks at the band of when it was placed, which nothing records.
			let fits = match (stop.side, stop.kind) {
				(Side::Buy, StopKind::Market) => stop.locked > 0,
				_ => stop.locked == lock,
			};
			if !fits {
				return Err("a stop does not lock what it needs");
			}
			implied.open((stop.account, *id, stop.nonce), (asset, stop.locked))?;
			if !self.triggered.contains(*id) {
				let key = (stop.market, stop.side, stop.trigger_ticks, *id);
				implied.stops_by_trigger.insert(key, ());
			}
		}
		if self.triggered.iter().any(|id| !self.stops.contains_key(id)) {
			return Err("the triggered queue holds a stop that does not exist");
		}
		Ok(())
	}
}
