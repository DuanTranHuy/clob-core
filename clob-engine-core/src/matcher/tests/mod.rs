mod amend;
mod amend_funds;
mod band;
mod cancel;
mod cancel_all_timing;
mod cap_timing;
mod caps;
mod cascade;
mod corrupt;
mod fees;
mod fok;
mod frozen;
mod held;
mod huge_tick;
mod long_index;
mod markets;
mod messages;
mod open_counts;
mod place;
mod release;
mod rows;
mod snapshot;
mod stops;
mod stops_cancel;
mod stops_lifecycle;
mod stp;
mod triggers;

use super::{
	balances::Balance, pool::Pool, rows::Rows, Applied, FeeInterval, Matcher, MatcherError,
	MatcherInput, MatcherRecord,
};
use crate::{
	lock::{lock_of, order_funds, stop_lock, OrderFunds},
	AccountId, Amend, CancelAll, CancelOrder, CancelTarget, Funds, Message, OrderKind, Output,
	PlaceOrder, PlaceStop, Return, Side, Signer, Source, TimeInForce, Timestamp,
};
use clob_primitives::{AssetKind, MarketConfig, MarketId, Seq};
use std::collections::BTreeMap;

const BASE: AssetKind = AssetKind::Asset(1);
const QUOTE: AssetKind = AssetKind::Native;
const FEES: AccountId = AccountId([101; 20]);
/// The group every harness message comes from.
const LEDGER: u32 = 7;

fn acct(n: u8) -> AccountId {
	AccountId([n; 20])
}

/// Market 0: 10 quote units per tick, 100 base units per lot, maker 10 bps, taker 20 bps.
fn config() -> MarketConfig {
	MarketConfig {
		band_up_bps: 1_000,
		band_down_bps: 1_000,
		max_open_orders: 200,
		base: BASE,
		quote: QUOTE,
		tick_size: 10,
		lot_size: 100,
		maker_fee_bps: 10,
		taker_fee_bps: 20,
		enabled: true,
	}
}

fn market_created(id: MarketId, config: MarketConfig) -> MatcherInput {
	MatcherInput::MarketCreated {
		id,
		config,
		initial_price_ticks: 50,
	}
}

/// A GTC limit order on market 0.
fn limit(
	account: AccountId,
	side: Side,
	price_ticks: u64,
	qty_lots: u64,
	nonce: u64,
) -> PlaceOrder {
	PlaceOrder {
		account,
		market: 0,
		side,
		kind: OrderKind::Limit,
		tif: TimeInForce::Gtc,
		price_ticks,
		qty_lots,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	}
}

/// An IOC market order (price 0) on market 0.
fn market(account: AccountId, side: Side, qty_lots: u64, nonce: u64) -> PlaceOrder {
	PlaceOrder {
		kind: OrderKind::Market,
		tif: TimeInForce::Ioc,
		..limit(account, side, 0, qty_lots, nonce)
	}
}

fn cancel_order(account: AccountId, market: MarketId, target: CancelTarget) -> CancelOrder {
	CancelOrder {
		account,
		market,
		target,
		signer: Signer::Account,
	}
}

/// The matcher does not read its nonce.
fn cancel_all(account: AccountId, market: Option<MarketId>) -> CancelAll {
	CancelAll {
		account,
		market,
		nonce: 0,
		signer: Signer::Account,
	}
}

fn credit(account: AccountId, asset: AssetKind, amount: u128) -> Return {
	Return::Credit {
		account,
		asset,
		amount,
	}
}

fn closed(account: AccountId, legs: u32) -> Return {
	Return::Closed {
		account,
		market: 0,
		legs,
	}
}

fn quote(amount: u128) -> Funds {
	Funds {
		asset: QUOTE,
		amount,
	}
}

/// Market 0 listed; accounts 1, 2, and 3 hold 100_000 of both assets.
fn funded() -> Harness {
	let mut h = Harness::listed();
	for n in 1..=3 {
		h.deposit(acct(n), QUOTE, 100_000);
		h.deposit(acct(n), BASE, 100_000);
	}
	h
}

/// A message from `LEDGER`'s record `seq`.
fn message(seq: Seq, message: Message) -> MatcherInput {
	MatcherInput::Message {
		source: Source { from: LEDGER, seq },
		message,
	}
}

/// The funds that `input` brings.
fn attached(matcher: &Matcher, input: &MatcherInput) -> Vec<Funds> {
	let MatcherInput::Message { message, .. } = input else {
		return vec![];
	};
	match *message {
		Message::Place { funds, .. } | Message::PlaceStop { funds, .. } => vec![funds],
		Message::Amend { amend, base, quote } => {
			let config = matcher.market(amend.market).expect("listed").config;
			let of = |asset, amount| Funds { asset, amount };
			vec![of(config.base, base), of(config.quote, quote)]
		}
		_ => vec![],
	}
}

/// The wallets, the pool, and every lock.
type Money = (
	BTreeMap<(AccountId, AssetKind), u128>,
	Pool,
	Vec<(AccountId, AssetKind, u128)>,
);

/// Drives a matcher with consecutive seqs and a clock that advances 1 ms per record, and
/// plays the ledger: it keeps the free balances, debits what it attaches, and counts the open
/// legs.
#[derive(Clone)]
struct Harness {
	matcher: Matcher,
	wallet: BTreeMap<(AccountId, AssetKind), u128>,
	legs: BTreeMap<(AccountId, MarketId), u32>,
	seq: Seq,
	now: Timestamp,
	fee_interval: u64,
}

impl Harness {
	fn new() -> Self {
		Self {
			matcher: Matcher::default(),
			wallet: BTreeMap::new(),
			legs: BTreeMap::new(),
			seq: 0,
			now: 1_000,
			fee_interval: 1_000,
		}
	}

	/// The same with fees paid out every `ms` milliseconds.
	fn with_fee_interval(self, ms: u64) -> Self {
		let interval = FeeInterval::new(ms).expect("not zero");
		Self {
			matcher: self.matcher.with_fee_interval(interval),
			fee_interval: ms,
			..self
		}
	}

	/// Fee account set and market 0 listed.
	fn listed() -> Self {
		let mut h = Self::new();
		h.apply(MatcherInput::FeeAccountSet { account: FEES });
		h.apply(market_created(0, config()));
		h
	}

	/// Every record any test applies also checks what holds after each record: a refused one
	/// changed nothing; an applied one left nothing free, its returns are in order and bring
	/// the money and the open legs of the ledger's side up to date, and fees leave when they
	/// are due. A new epoch leaves no money at all. A snapshot gives the same matcher back.
	fn try_apply(&mut self, input: MatcherInput) -> Result<Applied, MatcherError> {
		let record = MatcherRecord {
			seq: self.seq + 1,
			timestamp: self.now,
			input,
		};
		let before = self.matcher.clone();
		let applied = self.matcher.apply(&record).inspect_err(|_| {
			self.matcher.rows.assert_tidy();
			assert!(self.matcher == before, "an error changes nothing");
		})?;
		self.matcher.rows.assert_tidy();
		self.matcher.pool.assert_swept(&self.matcher.rows);
		self.matcher.assert_open_counts();
		self.matcher.assert_stop_indexes();
		assert_eq!(self.matcher.legs, Default::default());
		// The check walks the whole state several times. In the few tests that rest hundreds of
		// orders one by one, it runs only now and then.
		if self.matcher.rows.ids().count() <= 32 || record.seq.is_multiple_of(50) {
			assert_eq!(snapshot::restored(&self.matcher), self.matcher);
		}
		if let MatcherInput::Unfrozen { .. } = record.input {
			// The ledger forgets its open legs in the same way.
			self.legs.clear();
			assert_eq!(self.matcher.pool, Pool::default());
			assert_eq!(self.matcher.rows, Rows::default());
		} else {
			self.check_money(&before, &record, &applied.returns);
		}
		self.receive(&applied.returns);
		assert_eq!(
			self.legs,
			self.matcher.rows.open_counts(),
			"the open legs are the resting orders and the stops"
		);
		self.seq += 1;
		self.now += 1;
		Ok(applied)
	}

	fn apply(&mut self, input: MatcherInput) -> Applied {
		self.try_apply(input).expect("record applies")
	}

	/// What came in with the record and did not go out with its returns is in the pool. The
	/// first record of an interval pays every accrual, and no other record touches one.
	fn check_money(&self, before: &Matcher, record: &MatcherRecord, returns: &[Return]) {
		let mut expected = before.pool.totals().clone();
		for funds in attached(before, &record.input) {
			*expected.entry(funds.asset).or_insert(0) += funds.amount;
		}
		let mut credits = BTreeMap::new();
		for returned in returns {
			if let Return::Credit {
				account,
				asset,
				amount,
			} = *returned
			{
				*expected.get_mut(&asset).expect("the pool held it") -= amount;
				credits.insert((account, asset), amount);
			}
		}
		expected.retain(|_, total| *total > 0);
		assert_eq!(*self.matcher.pool.totals(), expected);

		let accruals = self.matcher.pool.accruals();
		let interval = |timestamp| timestamp / self.fee_interval;
		let due = interval(record.timestamp) > interval(before.last_timestamp);
		if due {
			assert!(accruals.is_empty(), "unpaid: {accruals:?}");
		}
		let now_at = if due { &credits } else { accruals };
		for (key, waiting) in before.pool.accruals() {
			let there = now_at.get(key).copied().unwrap_or(0);
			assert!(there >= *waiting, "{key:?}: {there} of {waiting}");
		}
	}

	fn receive(&mut self, returns: &[Return]) {
		// Credits first, then closed legs, each with one entry per key in key order, and at
		// most one released withdrawal at the end.
		let keys: Vec<_> = returns
			.iter()
			.map(|returned| match returned {
				Return::Credit { account, asset, .. } => (0, *account, Some(*asset), 0),
				Return::Closed {
					account, market, ..
				} => (1, *account, None, *market),
				Return::Released { .. } => (2, AccountId([0; 20]), None, 0),
			})
			.collect();
		assert!(keys.is_sorted_by(|a, b| a < b), "{returns:?}");
		for returned in returns {
			match *returned {
				Return::Credit {
					account,
					asset,
					amount,
				} => {
					assert!(amount > 0, "an empty credit");
					self.deposit(account, asset, amount);
				}
				Return::Closed {
					account,
					market,
					legs,
				} => {
					assert!(legs > 0, "nothing closed");
					let open = self
						.legs
						.get_mut(&(account, market))
						.expect("a leg is open");
					*open = open.checked_sub(legs).expect("no leg closes twice");
					if *open == 0 {
						self.legs.remove(&(account, market));
					}
				}
				Return::Released { .. } => {}
			}
		}
	}

	fn deposit(&mut self, who: AccountId, asset: AssetKind, amount: u128) {
		*self.wallet.entry((who, asset)).or_insert(0) += amount;
	}

	/// What `who` can spend: the balance the ledger keeps.
	fn free(&self, who: AccountId, asset: AssetKind) -> u128 {
		self.wallet.get(&(who, asset)).copied().unwrap_or(0)
	}

	fn held(&self, who: AccountId, asset: AssetKind) -> u128 {
		self.matcher.held(&who, asset)
	}

	/// Free and held together.
	fn balance(&self, who: AccountId, asset: AssetKind) -> Balance {
		Balance {
			available: self.free(who, asset),
			locked: self.held(who, asset),
		}
	}

	/// All money and where it is, to compare before and after.
	fn balances(&self) -> Money {
		let locks = self.matcher.locks().collect();
		(self.wallet.clone(), self.matcher.pool.clone(), locks)
	}

	/// All money there is of `asset`: in the wallets, locked, and accrued.
	fn total_of(&self, asset: AssetKind) -> u128 {
		let free: u128 = self
			.wallet
			.iter()
			.filter(|((_, a), _)| *a == asset)
			.map(|(_, amount)| amount)
			.sum();
		free + self.matcher.pool.totals().get(&asset).copied().unwrap_or(0)
	}

	/// What the ledger attaches to `order`: its lock, or all free quote for a market buy.
	fn funds_of(&self, order: &PlaceOrder) -> Funds {
		let config = self.matcher.market(order.market).expect("listed").config;
		match order_funds(&config, order).expect("the lock fits") {
			OrderFunds::Lock { asset, amount } => Funds { asset, amount },
			OrderFunds::QuoteBudget => Funds {
				asset: config.quote,
				amount: self.free(order.account, config.quote),
			},
		}
	}

	fn take(&mut self, account: AccountId, funds: Funds) {
		if funds.amount > 0 {
			let free = self
				.wallet
				.get_mut(&(account, funds.asset))
				.expect("the wallet holds the asset");
			*free = free
				.checked_sub(funds.amount)
				.expect("the wallet covers the funds");
		}
	}

	/// Sends `order` with exactly `funds`, taken from the wallet.
	fn send(&mut self, order: PlaceOrder, funds: Funds) -> Applied {
		self.take(order.account, funds);
		*self.legs.entry((order.account, order.market)).or_insert(0) += 1;
		self.apply(message(self.seq + 1, Message::Place { order, funds }))
	}

	/// Sends `order` as the ledger would. The wallet must cover it.
	fn place(&mut self, order: PlaceOrder) -> Vec<Output> {
		let funds = self.funds_of(&order);
		self.send(order, funds).outputs
	}

	/// Sends `stop` with exactly `funds`, taken from the wallet.
	fn send_stop(&mut self, stop: PlaceStop, funds: Funds) -> Applied {
		self.take(stop.account, funds);
		*self.legs.entry((stop.account, stop.market)).or_insert(0) += 1;
		self.apply(message(self.seq + 1, Message::PlaceStop { stop, funds }))
	}

	/// Sends `stop` as the ledger would: with what it locks. The wallet must cover it.
	fn place_stop(&mut self, stop: PlaceStop) -> Vec<Output> {
		let config = self.matcher.market(stop.market).expect("listed").config;
		let (asset, amount) = stop_lock(&config, &stop).expect("the lock fits");
		self.send_stop(stop, Funds { asset, amount }).outputs
	}

	/// Sends `amend` with exactly these amounts, taken from the wallet.
	fn send_amend(&mut self, amend: Amend, base: u128, quote: u128) -> Applied {
		let input = message(self.seq + 1, Message::Amend { amend, base, quote });
		for funds in attached(&self.matcher, &input) {
			self.take(amend.account, funds);
		}
		self.apply(input)
	}

	/// Sends `amend` as the ledger would: with what it would lock on either side, or all that
	/// is free if that is less.
	fn amend(&mut self, amend: Amend) -> Vec<Output> {
		let config = self.matcher.market(amend.market).expect("listed").config;
		let funds = |side| {
			let (asset, lock) =
				lock_of(&config, side, amend.price_ticks, amend.qty_lots).expect("the lock fits");
			lock.min(self.free(amend.account, asset))
		};
		let (base, quote) = (funds(Side::Sell), funds(Side::Buy));
		self.send_amend(amend, base, quote).outputs
	}

	fn cancel(&mut self, cancel: CancelOrder) -> Applied {
		self.apply(message(self.seq + 1, Message::Cancel { cancel }))
	}

	fn cancel_all(&mut self, cancel: CancelAll) -> Applied {
		self.apply(message(self.seq + 1, Message::CancelAll { cancel }))
	}

	/// The seq the next record gets, which is also the id of an order it places.
	fn next_seq(&self) -> Seq {
		self.seq + 1
	}
}
