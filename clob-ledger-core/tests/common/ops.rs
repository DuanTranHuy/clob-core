//! Random operations for the differential test; `world.rs` turns them into records.
//!
//! To add an operation: add a variant to [`Op`], its strategy to [`op`], and its input to
//! `World::drafts` in `world.rs`, whose `match` does not compile without it.
//!
//! The fee accounts ([`FEES`] and [`OTHER_FEES`]) never sign anything. The split pays fees out
//! once per interval, so a fee account that trades could spend less than in 0.2.1. That
//! difference is by design, so it is excluded here.
//!
//! A trade that reaches the trigger of a waiting stop is not supported yet, so `World` leaves the
//! order or amend that would make it out of the journal.

use super::{acct, config, FEES};
use clob_engine_core::{AccountId, EngineMode, OrderKind, Side, StopKind, TimeInForce};
use clob_primitives::{AssetKind, MarketConfig, MarketId};
use proptest::{collection::vec, prelude::*, sample::select};

/// Accounts `0..TRADERS` trade. Any of them may be the treasury.
pub const TRADERS: u8 = 4;
pub const OTHER_FEES: AccountId = AccountId([102; 20]);
/// Holds one unit and never trades, so that a deposit of `u128::MAX` to it always overflows.
pub(super) const FULL: AccountId = AccountId([103; 20]);
/// Markets 0 and 1 are listed at some point; the third is named but never listed.
pub const MARKETS: MarketId = 3;

pub(super) const HOUR_MS: u64 = 3_600_000;
pub(super) const DAY_MS: u64 = 24 * HOUR_MS;

/// Every account a journal can name.
pub fn accounts() -> impl Iterator<Item = AccountId> {
	(0..TRADERS).map(acct).chain([FEES, OTHER_FEES, FULL])
}

/// Market 0 trades asset 1 for the native token; any other trades asset 2 for asset 1, so money
/// earned in one market can be spent in the other.
pub(super) fn market_config(id: MarketId) -> MarketConfig {
	if id == 0 {
		return config();
	}
	MarketConfig {
		base: AssetKind::Asset(2),
		quote: AssetKind::Asset(1),
		tick_size: 1,
		lot_size: 7,
		..config()
	}
}

#[derive(Clone, Copy, Debug)]
pub enum NoncePick {
	/// Never used before.
	Fresh,
	/// One the account named before, picked modulo their number.
	Again(usize),
	/// This far ahead of the record's timestamp.
	Ahead(u64),
}

#[derive(Clone, Copy, Debug)]
pub struct Place {
	pub(super) account: u8,
	pub(super) market: MarketId,
	pub(super) side: Side,
	pub(super) kind: OrderKind,
	pub(super) tif: TimeInForce,
	pub(super) price: u64,
	pub(super) qty: u64,
	pub(super) nonce: NoncePick,
	/// The expiry in ms after the record's timestamp; `None` never expires.
	pub(super) ttl: Option<u64>,
	pub(super) agent: Option<u8>,
}

#[derive(Clone, Copy, Debug)]
pub struct Stopping {
	pub(super) account: u8,
	pub(super) market: MarketId,
	pub(super) side: Side,
	pub(super) kind: StopKind,
	pub(super) trigger: u64,
	pub(super) price: u64,
	pub(super) qty: u64,
	pub(super) nonce: NoncePick,
	/// As in [`Place`].
	pub(super) ttl: Option<u64>,
	pub(super) agent: Option<u8>,
}

/// What an amend asks for.
#[derive(Clone, Copy, Debug)]
pub enum Change {
	/// The price the order was placed at, and at least one lot but, unless it had only one,
	/// fewer than it was placed with.
	Fewer(u64),
	/// This many lots, at the last price the first band allows on the order's side, so that it
	/// meets most of what rests opposite it.
	Across(u64),
	To {
		price: u64,
		qty: u64,
	},
}

#[derive(Clone, Copy, Debug)]
pub struct Amending {
	/// Counted back (modulo) from the last order sent that may rest: the older an order, the
	/// likelier it is gone.
	pub(super) back: usize,
	/// Names a stop, which no amend may change, instead of an order.
	pub(super) a_stop: bool,
	/// As this account instead of the owner.
	pub(super) stranger: Option<u8>,
	pub(super) wrong_market: bool,
	/// Names a nonce no order has.
	pub(super) wrong_nonce: bool,
	pub(super) change: Change,
	pub(super) nonce: NoncePick,
	/// As in [`Place`].
	pub(super) ttl: Option<u64>,
	pub(super) agent: Option<u8>,
}

/// Records that are often, not always, refused by both sides.
#[derive(Clone, Copy, Debug)]
pub enum Fault {
	SeqGap,
	TimeWentBack,
	ListAgain,
	UnknownMarket,
	OtherUnits,
	InvalidConfig,
	Overflow,
	/// A chain input that no marker announced.
	Unannounced,
	/// A marker that announces two inputs, one input, and the next marker.
	Incomplete,
	/// The last marker's number again.
	SameBlock,
}

#[derive(Clone, Copy, Debug)]
pub enum Op {
	Place(Place),
	PlaceStop(Stopping),
	Amend(Amending),
	/// Cancels the `pick`-th order or stop sent so far (modulo).
	Cancel {
		pick: usize,
		by_nonce: bool,
		/// As this account instead of the owner.
		stranger: Option<u8>,
		wrong_market: bool,
		agent: Option<u8>,
	},
	CancelAll {
		account: u8,
		market: Option<MarketId>,
		nonce: NoncePick,
		agent: Option<u8>,
	},
	Approve {
		account: u8,
		agent: u8,
		ttl: u64,
		nonce: NoncePick,
	},
	Revoke {
		account: u8,
		agent: u8,
		by: Option<u8>,
		nonce: NoncePick,
	},
	Deposit {
		account: u8,
		asset: AssetKind,
		amount: u128,
	},
	List {
		market: MarketId,
		credited: u128,
	},
	Update {
		market: MarketId,
		enabled: bool,
		band_bps: u16,
		max_open_orders: u32,
		fees_bps: (u16, u16),
	},
	Mode(EngineMode),
	Treasury(u8),
	FeeAccount(AccountId),
	/// A chain event that only moves the cursor.
	Settled,
	Fault(Fault),
}

/// An `Op` and how long after the last record it comes.
#[derive(Clone, Copy, Debug)]
pub struct Timed {
	pub(super) wait: u64,
	pub(super) op: Op,
}

#[derive(Clone, Debug)]
pub struct Case {
	pub fill_cap: usize,
	pub fee_interval_ms: u64,
	/// Every record is at least this long after the one before it.
	pub(super) min_wait: u64,
	/// Whether `ChainBlock` markers announce the chain inputs.
	pub(super) markers: bool,
	pub(super) fee_account: bool,
	/// Whether market 1 is listed from the start.
	pub(super) both_markets: bool,
	/// What each trader starts with of every asset.
	pub(super) wealth: u128,
	pub(super) steps: Vec<Timed>,
}

fn nonce() -> impl Strategy<Value = NoncePick> {
	// Both bounds of the wallet and of an agent, from either side.
	let leads = vec![HOUR_MS, HOUR_MS + 1, DAY_MS, DAY_MS + 1, u64::MAX];
	prop_oneof![
		16 => Just(NoncePick::Fresh),
		1 => any::<usize>().prop_map(NoncePick::Again),
		1 => select(leads).prop_map(NoncePick::Ahead),
	]
}

/// The wallet, agent 0, which `Case::setup` approves, or an agent that may have no grant.
fn agent() -> impl Strategy<Value = Option<u8>> {
	prop_oneof![9 => Just(None), 3 => Just(Some(0)), 1 => (1u8..3).prop_map(Some)]
}

fn market() -> impl Strategy<Value = MarketId> {
	prop_oneof![12 => Just(0), 8 => Just(1), 1 => Just(2)]
}

fn ttl() -> impl Strategy<Value = Option<u64>> {
	prop_oneof![12 => Just(None), 1 => (0u64..3).prop_map(Some)]
}

fn place() -> impl Strategy<Value = Op> {
	let limit_tif = prop_oneof![
		5 => Just(TimeInForce::Gtc),
		2 => Just(TimeInForce::Ioc),
		2 => Just(TimeInForce::PostOnly),
		2 => Just(TimeInForce::Fok),
	];
	// Now and then the price is out of any band, or price times quantity is out of `u128`.
	let price = prop_oneof![30 => 44u64..=56, 1 => 0u64..=100, 1 => Just(u64::MAX)];
	let qty = prop_oneof![24 => 1u64..=10, 6 => 10u64..=40, 1 => Just(0), 1 => Just(u64::MAX)];
	let usual = (price, qty.clone());
	let price_and_qty = prop_oneof![40 => usual, 1 => Just((u64::MAX, u64::MAX))];
	let limit = (limit_tif, price_and_qty).prop_map(|(t, (p, q))| (OrderKind::Limit, t, p, q));
	let any_tif = select(vec![
		TimeInForce::Gtc,
		TimeInForce::Ioc,
		TimeInForce::Ioc,
		TimeInForce::Fok,
		TimeInForce::Fok,
		TimeInForce::PostOnly,
	]);
	let no_price = prop_oneof![20 => Just(0u64), 1 => Just(50u64)];
	let at_market = (any_tif, no_price, qty).prop_map(|(t, p, q)| (OrderKind::Market, t, p, q));
	(
		0..TRADERS,
		market(),
		select(vec![Side::Buy, Side::Sell]),
		prop_oneof![4 => limit, 1 => at_market],
		nonce(),
		ttl(),
		agent(),
	)
		.prop_map(
			|(account, market, side, (kind, tif, price, qty), nonce, ttl, agent)| {
				Op::Place(Place {
					account,
					market,
					side,
					kind,
					tif,
					price,
					qty,
					nonce,
					ttl,
					agent,
				})
			},
		)
}

fn stop() -> impl Strategy<Value = Op> {
	let side = select(vec![Side::Buy, Side::Sell]);
	// How far past the listing price of 50 the trigger is, on the side where the stop waits.
	// Zero and less is where it would trigger at once, unless the market has moved.
	let away = prop_oneof![4 => 1i64..=5, 6 => 5i64..=12, 2 => -4i64..=0];
	let trigger = (side, away).prop_map(|(side, away)| {
		let ticks = match side {
			Side::Buy => 50 + away,
			Side::Sell => 50 - away,
		};
		(side, ticks.unsigned_abs())
	});
	let odd_trigger = (
		select(vec![Side::Buy, Side::Sell]),
		select(vec![0, 1, u64::MAX]),
	);
	let price = prop_oneof![30 => 40u64..=60, 1 => Just(0), 1 => Just(u64::MAX)];
	let no_price = prop_oneof![20 => Just(0u64), 1 => Just(50u64)];
	let kind = prop_oneof![
		1 => price.prop_map(|price| (StopKind::Limit, price)),
		1 => no_price.prop_map(|price| (StopKind::Market, price)),
	];
	// The larger ones are more than a poor account can pay for.
	let qty = prop_oneof![24 => 1u64..=10, 6 => 10u64..=200, 1 => Just(0), 1 => Just(u64::MAX)];
	let terms = (kind, qty).prop_map(|((kind, price), qty)| (kind, price, qty));
	let terms = prop_oneof![30 => terms, 1 => Just((StopKind::Limit, u64::MAX, u64::MAX))];
	(
		0..TRADERS,
		market(),
		prop_oneof![30 => trigger, 1 => odd_trigger],
		terms,
		nonce(),
		ttl(),
		agent(),
	)
		.prop_map(
			|(account, market, (side, trigger), (kind, price, qty), nonce, ttl, agent)| {
				Op::PlaceStop(Stopping {
					account,
					market,
					side,
					kind,
					trigger,
					price,
					qty,
					nonce,
					ttl,
					agent,
				})
			},
		)
}

fn amend() -> impl Strategy<Value = Op> {
	// Every price from far below the market to far above it, so some cross, some do not, and
	// some are out of the band. The largest quantities are more than most accounts can pay for.
	let price = prop_oneof![30 => 44u64..=56, 1 => 0u64..=100, 1 => Just(u64::MAX)];
	let qty = prop_oneof![20 => 1u64..=12, 6 => 10u64..=200, 1 => Just(0), 1 => Just(u64::MAX)];
	let to = prop_oneof![40 => (price, qty), 2 => Just((u64::MAX, u64::MAX))];
	let change = prop_oneof![
		2 => any::<u64>().prop_map(Change::Fewer),
		2 => (1u64..=20).prop_map(Change::Across),
		3 => to.prop_map(|(price, qty)| Change::To { price, qty }),
	];
	(
		prop_oneof![6 => 0usize..8, 1 => any::<usize>()],
		prop::bool::weighted(0.05),
		prop_oneof![19 => Just(None), 1 => (0..TRADERS).prop_map(Some)],
		prop::bool::weighted(0.03),
		prop::bool::weighted(0.03),
		change,
		nonce(),
		ttl(),
		agent(),
	)
		.prop_map(
			|(back, a_stop, stranger, wrong_market, wrong_nonce, change, nonce, ttl, agent)| {
				Op::Amend(Amending {
					back,
					a_stop,
					stranger,
					wrong_market,
					wrong_nonce,
					change,
					nonce,
					ttl,
					agent,
				})
			},
		)
}

fn cancel() -> impl Strategy<Value = Op> {
	(
		any::<usize>(),
		any::<bool>(),
		prop_oneof![9 => Just(None), 1 => (0..TRADERS).prop_map(Some)],
		prop::bool::weighted(0.05),
		agent(),
	)
		.prop_map(
			|(pick, by_nonce, stranger, wrong_market, agent)| Op::Cancel {
				pick,
				by_nonce,
				stranger,
				wrong_market,
				agent,
			},
		)
}

fn grant() -> impl Strategy<Value = Op> {
	let ttl = select(vec![0, 1, 20, DAY_MS, 30 * DAY_MS, 30 * DAY_MS + 1]);
	let approve =
		(0..TRADERS, 0u8..6, ttl, nonce()).prop_map(|(account, agent, ttl, nonce)| Op::Approve {
			account,
			agent,
			ttl,
			nonce,
		});
	let revoke =
		(0..TRADERS, 0u8..3, agent(), nonce()).prop_map(|(account, agent, by, nonce)| Op::Revoke {
			account,
			agent,
			by,
			nonce,
		});
	prop_oneof![3 => approve, 1 => revoke]
}

fn update() -> impl Strategy<Value = Op> {
	(
		0..2u32,
		prop::bool::weighted(0.8),
		select(vec![0u16, 100, 1_000]),
		select(vec![1u32, 3, 200]),
		(
			select(vec![0u16, 10, 10_000]),
			select(vec![0u16, 20, 10_000]),
		),
	)
		.prop_map(
			|(market, enabled, band_bps, max_open_orders, fees_bps)| Op::Update {
				market,
				enabled,
				band_bps,
				max_open_orders,
				fees_bps,
			},
		)
}

fn chain() -> impl Strategy<Value = Op> {
	let asset = select(vec![
		AssetKind::Native,
		AssetKind::Asset(1),
		AssetKind::Asset(2),
	]);
	let amount = prop_oneof![1 => Just(0u128), 9 => 1u128..20_000];
	let mode = prop_oneof![4 => Just(EngineMode::Active), 1 => Just(EngineMode::Draining)];
	prop_oneof![
		6 => (0..TRADERS, asset, amount).prop_map(|(account, asset, amount)| Op::Deposit {
			account,
			asset,
			amount,
		}),
		2 => (0..2u32, 0u128..5_000)
			.prop_map(|(market, credited)| Op::List { market, credited }),
		3 => update(),
		3 => mode.prop_map(Op::Mode),
		1 => (0..TRADERS).prop_map(Op::Treasury),
		2 => select(vec![FEES, OTHER_FEES]).prop_map(Op::FeeAccount),
		1 => Just(Op::Settled),
	]
}

fn fault() -> impl Strategy<Value = Op> {
	select(vec![
		Fault::SeqGap,
		Fault::TimeWentBack,
		Fault::ListAgain,
		Fault::UnknownMarket,
		Fault::OtherUnits,
		Fault::InvalidConfig,
		Fault::Overflow,
		Fault::Unannounced,
		Fault::Incomplete,
		Fault::SameBlock,
	])
	.prop_map(Op::Fault)
}

/// How often some operations come. Everything else weighs 91.
#[derive(Clone, Copy)]
struct Weights {
	amends: u32,
	stops: u32,
	/// On top of the market updates among the other chain inputs. One in five disables a market.
	updates: u32,
}

fn op(weights: Weights) -> impl Strategy<Value = Op> {
	let cancel_all = (
		0..TRADERS,
		prop_oneof![1 => Just(None), 1 => market().prop_map(Some)],
		nonce(),
		agent(),
	)
		.prop_map(|(account, market, nonce, agent)| Op::CancelAll {
			account,
			market,
			nonce,
			agent,
		});
	prop_oneof![
		60 => place(),
		weights.stops => stop(),
		weights.amends => amend(),
		weights.updates => update(),
		12 => cancel(),
		3 => cancel_all,
		6 => grant(),
		8 => chain(),
		2 => fault(),
	]
}

fn timed(min_wait: u64, weights: Weights) -> impl Strategy<Value = Timed> {
	let wait = prop_oneof![
		20 => min_wait..=2,
		2 => 100u64..2_000,
		1 => Just(HOUR_MS),
	];
	(wait, op(weights)).prop_map(|(wait, op)| Timed { wait, op })
}

fn case(min_wait: u64, intervals: Vec<u64>, weights: Weights) -> impl Strategy<Value = Case> {
	(
		select(vec![1usize, 2, 3, 1_024]),
		select(intervals),
		any::<bool>(),
		prop::bool::weighted(0.9),
		prop::bool::weighted(0.8),
		select(vec![2_000u128, 50_000, 1 << 100]),
		vec(timed(min_wait, weights), 1..150),
	)
		.prop_map(
			move |(
				fill_cap,
				fee_interval_ms,
				markers,
				fee_account,
				both_markets,
				wealth,
				steps,
			)| Case {
				fill_cap,
				fee_interval_ms,
				min_wait,
				markers,
				fee_account,
				both_markets,
				wealth,
				steps,
			},
		)
}

/// For a journal of everything, one about amends, and one about stops.
const MIXED: Weights = Weights {
	amends: 12,
	stops: 6,
	updates: 1,
};
const MANY_AMENDS: Weights = Weights {
	amends: 40,
	..MIXED
};
const MANY_STOPS: Weights = Weights {
	stops: 40,
	updates: 4,
	..MIXED
};

const ANY_INTERVAL: [u64; 3] = [1, 5, 1_000];

/// Journals whose records may share a timestamp, with any fee interval.
pub fn any_case() -> impl Strategy<Value = Case> {
	case(0, ANY_INTERVAL.to_vec(), MIXED)
}

/// Journals that pay every fee in the record it was charged in, as 0.2.1 does.
pub fn prompt_fee_case() -> impl Strategy<Value = Case> {
	case(1, vec![1], MIXED)
}

/// `any_case` with two amends for every three orders.
pub fn amend_case() -> impl Strategy<Value = Case> {
	case(0, ANY_INTERVAL.to_vec(), MANY_AMENDS)
}

/// `prompt_fee_case` with two amends for every three orders.
pub fn prompt_fee_amend_case() -> impl Strategy<Value = Case> {
	case(1, vec![1], MANY_AMENDS)
}

/// `any_case` with two stops for every three orders.
pub fn stop_case() -> impl Strategy<Value = Case> {
	case(0, ANY_INTERVAL.to_vec(), MANY_STOPS)
}

/// `prompt_fee_case` with two stops for every three orders.
pub fn prompt_fee_stop_case() -> impl Strategy<Value = Case> {
	case(1, vec![1], MANY_STOPS)
}
