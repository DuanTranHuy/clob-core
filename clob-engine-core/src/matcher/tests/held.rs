//! The row that is held while a record applies: every step sees it as it is, and it is back in its
//! place when the record ends, however it ends.

use super::*;
use crate::{
	matcher::{decode_matcher_snapshot, encode_matcher_snapshot, rows::Held, rows::Row},
	CancelReason, FillCap, Order, OrderId,
};
use proptest::prelude::*;

/// One step on the row of an account.
#[derive(Clone, Copy, Debug)]
enum Op {
	Lock(AssetKind, u128),
	Release(AssetKind, u128),
	KeepAvailable(AssetKind, u128),
	Open(MarketId, OrderId, u64),
	Close(MarketId, OrderId, u64),
	PayFill(Order, AssetKind, u128, bool),
}

impl Op {
	/// Whatever fails changes nothing.
	fn run(self, row: &mut Row) -> Result<(), MatcherError> {
		let before = row.clone();
		let answer = match self {
			Op::Lock(asset, amount) => row.lock(asset, amount).map_err(Into::into),
			Op::Release(asset, amount) => row.release(asset, amount).map_err(Into::into),
			Op::KeepAvailable(asset, amount) => {
				row.keep_available(asset, amount).map_err(Into::into)
			}
			Op::Open(market, id, nonce) => row.open(market, id, nonce),
			Op::Close(market, id, nonce) => row.close(market, id, nonce),
			Op::PayFill(order, asset, amount, last) => row.pay_fill(&order, asset, amount, last),
		};
		assert!(answer.is_ok() || *row == before, "{self:?}");
		answer
	}
}

fn order(market: MarketId, id: OrderId, nonce: u64) -> Order {
	Order {
		id,
		account: acct(1),
		market,
		side: Side::Buy,
		price_ticks: 1,
		remaining_lots: 1,
		nonce,
		priority: id,
		tif: TimeInForce::Gtc,
	}
}

/// Few enough keys that an id, a nonce, or a lock is often there and often not. Now and then an
/// amount that overflows.
fn any_op() -> impl Strategy<Value = Op> {
	let asset = prop_oneof![Just(BASE), Just(QUOTE)];
	let amount = prop_oneof![9 => 0u128..4, 1 => Just(u128::MAX)];
	// The nonce follows from the id, but for the odd one that does not belong to it.
	let named = (0u32..2, 1u64..5, prop::bool::weighted(0.1))
		.prop_map(|(market, id, wrong)| (market, id, id + 10 + u64::from(wrong)));
	(0u8..6, asset, amount, named, any::<bool>()).prop_map(
		|(kind, asset, amount, (market, id, nonce), last)| match kind {
			0 => Op::Lock(asset, amount),
			1 => Op::Release(asset, amount),
			2 => Op::KeepAvailable(asset, amount),
			3 => Op::Open(market, id, nonce),
			4 => Op::Close(market, id, nonce),
			_ => Op::PayFill(order(market, id, nonce), asset, amount, last),
		},
	)
}

/// All that a row can be asked.
type Answers = (
	Vec<Balance>,
	Vec<u128>,
	Vec<u32>,
	Vec<OrderId>,
	Vec<Option<OrderId>>,
);

fn answers(row: &Row) -> Answers {
	let assets = [BASE, QUOTE];
	(
		assets
			.iter()
			.map(|asset| row.balances.get(*asset).copied().unwrap_or_default())
			.collect(),
		assets.iter().map(|asset| row.locked(*asset)).collect(),
		(0..2).map(|market| row.open_count(market)).collect(),
		row.ids.iter().map(|(id, ())| id).collect(),
		(10..17).map(|nonce| row.nonces.get(nonce)).collect(),
	)
}

proptest! {
	/// Records of a few steps each, for one account but on the rows of any: with the row of that
	/// account held they answer and leave what they do with every row in the map.
	#[test]
	fn a_held_row_is_the_row(
		records in prop::collection::vec(
			(1u8..4, prop::collection::vec((1u8..4, any_op()), 0..8)),
			0..30,
		),
	) {
		let (mut rows, mut model) = (Rows::default(), Rows::default());
		for (acting, steps) in records {
			let mut held = Held::new(&mut rows, acct(acting));
			for (n, op) in steps {
				let answer = held.change(&acct(n), |row| op.run(row));
				prop_assert_eq!(answer, model.change(&acct(n), |row| op.run(row)));
				for n in 1..4 {
					let there = model.get(&acct(n)).cloned().unwrap_or_default();
					prop_assert_eq!(held.read(&acct(n), answers), answers(&there));
				}
			}
			drop(held);
			rows.assert_tidy();
			prop_assert_eq!(&rows, &model);
		}
	}
}

#[test]
fn holding_a_row_and_doing_nothing_changes_nothing() {
	let mut rows = Rows::default();
	rows.change(&acct(1), |row| row.lock(BASE, 5)).unwrap();
	let before = rows.clone();
	for n in [1, 2] {
		drop(Held::new(&mut rows, acct(n)));
		rows.assert_tidy();
		assert_eq!(rows, before);
	}
}

/// The row of the account that acts is back after a fatal error in the middle of its record, with
/// all it had before.
#[test]
fn a_fatal_error_puts_the_held_row_back() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 52, 1, 1));
	let maker = h.seq;
	h.place(limit(acct(2), Side::Buy, 46, 1, 7));
	let resting = h.seq;
	let mut broken = h.matcher.clone();
	broken.rows.change(&acct(1), |row| row.nonces.remove(1));
	let answer = broken.apply(&MatcherRecord {
		seq: h.seq + 1,
		timestamp: h.now,
		input: message(
			h.seq + 1,
			Message::Place {
				order: limit(acct(2), Side::Buy, 53, 1, 8),
				funds: quote(530),
			},
		),
	});
	assert_eq!(answer, Err(MatcherError::BookCorrupt(maker)));
	broken.rows.assert_tidy();
	broken.pool.assert_nothing_free();
	broken.pool.assert_counted(&broken.rows);
	assert_eq!(
		*broken.pool.totals(),
		[(QUOTE, 460 + 530), (BASE, 100)].into()
	);
	assert_eq!(broken.held(&acct(2), QUOTE), 460);
	assert_eq!(broken.open_order_count(&acct(2), 0), 1);
	let by_nonce = cancel_order(acct(2), 0, CancelTarget::Nonce(7));
	assert_eq!(broken.cancel_target(&by_nonce), Some(resting));
	let (cap, interval) = (FillCap::default(), FeeInterval::default());
	assert_eq!(
		decode_matcher_snapshot(&encode_matcher_snapshot(&broken), h.seq, cap, interval),
		Err("the pool holds funds that nothing locks")
	);
}

/// Every lock, every accrued fee, and the hash of the whole state.
fn money(h: &Harness) -> String {
	let hash: String = h.matcher.state_hash()[..8]
		.iter()
		.map(|byte| format!("{byte:02x}"))
		.collect();
	let name = |account: AccountId| account.0[0];
	let locks = h
		.matcher
		.locks()
		.map(|(who, asset, n)| (name(who), asset, n));
	let fees = h
		.matcher
		.accruals()
		.map(|(who, asset, n)| (name(who), asset, n));
	format!(
		"{:?} {:?} {hash}",
		locks.collect::<Vec<_>>(),
		fees.collect::<Vec<_>>()
	)
}

/// The makers are the account itself and another one: the first is cancelled, out of the row that
/// is held.
#[test]
fn a_self_trade_reaches_the_held_row() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 46, 1, 1));
	let own = h.next_seq();
	h.place(limit(acct(1), Side::Sell, 51, 3, 2));
	h.place(limit(acct(2), Side::Sell, 52, 2, 1));
	let outputs = h.place(limit(acct(1), Side::Buy, 53, 5, 3));
	assert!(outputs.iter().any(|output| matches!(
		output,
		Output::OrderCancelled { order_id, reason: CancelReason::SelfTrade, .. } if *order_id == own
	)));
	assert_eq!(
		money(&h),
		"[(1, Native, 2050)] [(101, Native, 2), (101, Asset(1), 1)] 004be73e655eea17"
	);
}

/// The fees that wait for the taker, and those of its own fill, leave with the same record.
#[test]
fn the_fee_account_can_be_the_taker() {
	let mut h = funded();
	h.deposit(FEES, QUOTE, 10_000);
	h.place(limit(FEES, Side::Buy, 46, 1, 1));
	h.place(limit(acct(1), Side::Sell, 52, 9, 1));
	h.place(limit(acct(2), Side::Buy, 52, 2, 1));
	h.place(limit(FEES, Side::Buy, 53, 5, 2));
	assert_eq!(money(&h), "[(1, Asset(1), 200), (101, Native, 460)] [(101, Native, 5), (101, Asset(1), 2)] 07f6f0f7f4bf5de3");
	h.now += 1_000;
	h.place(limit(FEES, Side::Buy, 53, 3, 3));
	assert_eq!(money(&h), "[(101, Native, 990)] [] 3832bf8f844a1147");
}

/// One fill leaves a part of the order of the fee account, the next one takes it out.
#[test]
fn the_fee_account_can_be_a_maker() {
	let mut h = funded();
	h.deposit(FEES, BASE, 10_000);
	h.place(limit(FEES, Side::Sell, 52, 5, 1));
	h.place(limit(acct(1), Side::Buy, 53, 2, 1));
	assert_eq!(
		money(&h),
		"[(101, Asset(1), 300)] [(101, Native, 2), (101, Asset(1), 1)] e58685e94a1e1d58"
	);
	h.place(limit(acct(2), Side::Buy, 52, 4, 1));
	assert_eq!(
		money(&h),
		"[(2, Native, 520)] [(101, Native, 4), (101, Asset(1), 2)] 3c1531bb0139cc25"
	);
	h.now += 1_000;
	h.place(limit(acct(3), Side::Sell, 52, 1, 1));
	assert_eq!(money(&h), "[] [] c5b9265b7e08ddf3");
}
