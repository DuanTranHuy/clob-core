//! What a random journal is made of: a [`Case`] is a list of [`Op`]s and how to play them.
//! `ops.rs` draws them and `world.rs` turns them into records.

use clob_engine_core::{AccountId, EngineMode, OrderKind, Side, StopKind, TimeInForce};
use clob_primitives::{AssetKind, MarketId};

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
pub enum Trigger {
	/// This many ticks from the last price, on the side where the stop waits. At zero and below
	/// the stop would trigger at once.
	Away(i64),
	At(u64),
}

/// The limit price of a stop, or what a stop-market gives instead of one.
#[derive(Clone, Copy, Debug)]
pub enum StopPrice {
	/// This many ticks past the trigger.
	Past(i64),
	At(u64),
}

#[derive(Clone, Copy, Debug)]
pub struct Stopping {
	pub(super) account: u8,
	pub(super) market: MarketId,
	pub(super) side: Side,
	pub(super) kind: StopKind,
	pub(super) trigger: Trigger,
	pub(super) price: StopPrice,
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
	/// This many lots, at the last price the band allows on the order's side, so that it meets
	/// most of what rests opposite it.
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
	/// Counts only those that are still open.
	pub(super) open: bool,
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

/// How much a withdrawal asks for, given what the account has free and what it has locked.
#[derive(Clone, Copy, Debug)]
pub enum Ask {
	/// At most what is free: this modulo one more than that.
	Within(u128),
	/// What is free once the newest `cancels` orders and stops that lock the asset are gone, or
	/// one unit less or more. With 0 that is the free balance; with more than there are, all
	/// the account has.
	After {
		cancels: usize,
		off: i128,
	},
	Exactly(u128),
}

/// What is wrong with the ledger of an `Unfrozen`.
#[derive(Clone, Copy, Debug)]
pub enum Disorder {
	/// This entry, picked modulo their number, comes after the next one.
	Swapped(usize),
	/// This entry comes twice.
	Repeated(usize),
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
	/// A trade next to the trigger of a waiting stop: `maker` rests an order and `taker` meets
	/// it with an IOC order. What already rests may trade first.
	TradeAt {
		/// Which stop, counted (modulo) from the one nearest to the last price.
		pick: usize,
		/// Ticks past the trigger: 0 is the first price that reaches it, -1 the last that does
		/// not.
		past: i64,
		maker: u8,
		taker: u8,
		maker_side: Side,
		qty: u64,
	},
	/// Rests two lots on each side at 1, 2, and 3 ticks from the last price: something for
	/// amends and triggered stops to trade with, so that one stop can trigger the next.
	Ladder {
		account: u8,
		market: MarketId,
	},
	/// Runs the next triggered stop, if there is one.
	Run,
	/// Cancels the `pick`-th order or stop sent so far (modulo).
	Cancel {
		pick: usize,
		/// Counts only the triggered stops that wait to run, if there are any.
		queued: bool,
		by_nonce: bool,
		/// As this account instead of the owner.
		stranger: Option<u8>,
		wrong_market: bool,
		agent: Option<u8>,
	},
	CancelAll {
		account: u8,
		/// For the owner of the triggered stop that waits first, if one waits, instead.
		queued: bool,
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
	Withdraw {
		account: u8,
		asset: AssetKind,
		ask: Ask,
		/// Names the id of an earlier request, picked modulo their number, instead of a new one.
		again: Option<usize>,
	},
	/// The chain paid a request out, or failed to.
	Outcome {
		/// Which request, counted (modulo) from the first.
		pick: usize,
		/// Counts only those whose payout is open. Otherwise every id named so far counts, and
		/// one that never was.
		open: bool,
		failed: bool,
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
	/// The chain paid out all an account had of an asset, which it may do only while frozen.
	Emergency {
		account: AccountId,
		asset: AssetKind,
	},
	/// A new epoch, which may start only while frozen. The chain's ledger holds what every
	/// account has in 0.2.1, orders included.
	Unfreeze {
		/// How far the epoch is from the current one. Only 1 is right.
		ahead: u32,
		/// This much more for every trader, of every asset.
		extra: u128,
		disorder: Option<Disorder>,
	},
	Treasury(u8),
	FeeAccount(AccountId),
	/// A chain event that only moves the cursor.
	Settled,
	Fault(Fault),
}

/// An `Op`, how long after the last record it comes, and what runs after it.
#[derive(Clone, Copy, Debug)]
pub struct Timed {
	pub(super) wait: u64,
	pub(super) op: Op,
	/// At most this many `RunTriggeredStop` records follow, while a stop waits to run.
	pub(super) turn: usize,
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
	/// Whether two traders start with an [`Op::Ladder`] in each market.
	pub(super) depth: bool,
	/// Triggered stops get their turn only after every so many steps, so that some wait long.
	pub(super) turn_every: usize,
	pub(super) steps: Vec<Timed>,
}
