//! The published engine 0.2.1. It has its own copies of every type, `clob-primitives`
//! included, so records reach it as SCALE bytes and answers come back as `Debug` text.

use super::skips::Skips;
use clob_engine_core::{
	lock::{lock_of, locked_asset},
	AccountId, OrderId, Side,
};
use clob_engine_core_v02 as v02;
use clob_ledger_core::{Payout, Record};
use clob_primitives::{AssetKind, Epoch, MarketConfig, MarketId, WithdrawId};
use scale_codec::{Decode, Encode};
use std::collections::BTreeMap;

#[derive(Clone)]
pub struct Oracle {
	engine: v02::Engine,
}

impl Oracle {
	pub fn new(fill_cap: usize) -> Oracle {
		let fill_cap = v02::FillCap::new(fill_cap).expect("a valid cap");
		Oracle {
			engine: v02::Engine::default().with_fill_cap(fill_cap),
		}
	}

	/// The outputs or the error, as `Debug` text. 0.2.1 leaves its state unspecified after an
	/// error (it has moved the chain cursor, say), so the state from before is put back.
	pub fn apply(&mut self, record: &Record) -> Result<String, String> {
		self.apply_except(record, &Skips::default())
	}

	/// `apply` without the outputs about skipped accounts.
	pub fn apply_except(&mut self, record: &Record, skips: &Skips) -> Result<String, String> {
		self.run(&read(record)).map(|outputs| skips.text(&outputs))
	}

	/// Applies `record` and, unless it is refused, shows it to `builder`.
	pub fn apply_and_observe(&mut self, record: &Record, builder: &mut v02::BatchBuilder) {
		let record = read(record);
		if let Ok(outputs) = self.run(&record) {
			builder.observe(&record, &outputs).expect("in order");
		}
	}

	fn run(&mut self, record: &v02::Record) -> Result<Vec<v02::Output>, String> {
		let before = self.engine.clone();
		self.engine.apply(record).map_err(|error| {
			self.engine = before;
			format!("{error:?}")
		})
	}

	/// Whether a fill reached the trigger of a stop, which now waits to run.
	pub fn has_triggered(&self) -> bool {
		self.engine.has_triggered()
	}

	pub fn triggered_len(&self) -> usize {
		self.engine.triggered_len()
	}

	pub fn is_triggered(&self, id: OrderId) -> bool {
		self.engine.is_triggered(id)
	}

	/// Every triggered stop that waits to run, by id, and whose it is.
	pub fn queued(&self) -> Vec<(OrderId, AccountId)> {
		let stops = self.engine.open_stops();
		stops
			.filter(|stop| self.engine.is_triggered(stop.id))
			.map(|stop| (stop.id, AccountId(stop.account.0)))
			.collect()
	}

	pub fn is_frozen(&self) -> bool {
		self.engine.mode() == v02::EngineMode::Frozen
	}

	pub fn epoch(&self) -> Epoch {
		self.engine.epoch()
	}

	/// Whether `id` still rests, or still waits as a stop.
	pub fn is_open(&self, id: OrderId) -> bool {
		self.engine.order(id).is_some() || self.engine.stop(id).is_some()
	}

	/// `(market, side, trigger)` of every stop whose trigger was not reached yet, those
	/// nearest to the last price first.
	pub fn pending_stops(&self) -> Vec<(MarketId, Side, u64)> {
		let mut stops: Vec<_> = self
			.engine
			.open_stops()
			.filter(|stop| !self.engine.is_triggered(stop.id))
			.map(|stop| (stop.market, same(&stop.side), stop.trigger_ticks))
			.collect();
		stops.sort_by_key(|(market, _, trigger)| {
			self.reference_price(*market)
				.map(|price| price.abs_diff(*trigger))
		});
		stops
	}

	/// The last price of `market`, if it is listed.
	pub fn reference_price(&self, market: MarketId) -> Option<u64> {
		let market = self.engine.market(market)?;
		Some(market.reference_price_ticks)
	}

	pub fn market_config(&self, market: MarketId) -> Option<MarketConfig> {
		self.engine
			.market(market)
			.map(|market| same(&market.config))
	}

	/// What `account` can spend of `asset`.
	pub fn available(&self, account: &AccountId, asset: AssetKind) -> u128 {
		let account = v02::AccountId(account.0);
		self.engine.balance(&account, same(&asset)).available
	}

	/// What each open order and stop of `account` locks of `asset`, newest first.
	pub fn locks(&self, account: &AccountId, asset: AssetKind) -> Vec<u128> {
		let config = |market| self.market_config(market).expect("a listed market");
		let orders = self.engine.open_orders().map(|order| {
			let (config, side) = (config(order.market), same(&order.side));
			let lock = lock_of(&config, side, order.price_ticks, order.remaining_lots);
			(order.id, order.account, lock.expect("a resting lock fits"))
		});
		let stops = self.engine.open_stops().map(|stop| {
			let of = locked_asset(&config(stop.market), same(&stop.side));
			(stop.id, stop.account, (of, stop.locked))
		});
		let mut locks: Vec<_> = orders
			.chain(stops)
			.filter(|(_, owner, (of, _))| owner.0 == account.0 && *of == asset)
			.map(|(id, _, (_, amount))| (id, amount))
			.collect();
		locks.sort_by_key(|(id, _)| std::cmp::Reverse(*id));
		locks.into_iter().map(|(_, amount)| amount).collect()
	}

	/// The payout of request `id`, while it is open.
	pub fn payout(&self, id: WithdrawId) -> Option<Payout> {
		self.engine.payout(id).map(|payout| Payout {
			who: AccountId(payout.who.0),
			asset: same(&payout.asset),
			amount: payout.amount,
		})
	}

	/// `(available, locked)` of every non-zero balance.
	pub fn balances(&self) -> BTreeMap<(AccountId, AssetKind), (u128, u128)> {
		self.engine
			.balances()
			.iter()
			.map(|((account, asset), balance)| {
				let key = (AccountId(account.0), same(asset));
				(key, (balance.available, balance.locked))
			})
			.collect()
	}
}

/// The record as 0.2.1 reads it.
fn read(record: &Record) -> v02::Record {
	let bytes = record.encode();
	let unread = &mut &bytes[..];
	let record = v02::Record::decode(unread).expect("0.2.1 reads the record");
	assert!(unread.is_empty(), "0.2.1 left bytes of the record unread");
	record
}

/// `value` as the type of the same name on the other side.
fn same<T: Decode>(value: &impl Encode) -> T {
	T::decode(&mut &value.encode()[..]).expect("the same encoding")
}
