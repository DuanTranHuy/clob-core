//! What decoding a snapshot refuses. The harness checks after every record of nearly every test
//! that a good one gives the same matcher back; `tests/matcher_format.rs` pins the bytes.

use super::{
	stops::{placed, stop},
	triggers::queue,
	*,
};
use crate::{
	frame,
	matcher::{
		decode_matcher_snapshot, encode_matcher_snapshot, pool::StoredPool, rows::Held,
		MATCHER_SNAPSHOT_VERSION,
	},
	FillCap, OrderId, StopKind, MATCHER_SNAPSHOT_MAGIC,
};
use scale_codec::{Decode, Encode, Output as Sink};

/// `matcher` after a snapshot, with the configuration it had.
pub(super) fn restored(matcher: &Matcher) -> Matcher {
	let bytes = encode_matcher_snapshot(matcher);
	let (cap, interval) = (matcher.fill_cap, matcher.fee_interval);
	decode_matcher_snapshot(&bytes, matcher.last_seq, cap, interval).expect("decodes")
}

fn decode(bytes: &[u8], seq: Seq) -> Result<Matcher, &'static str> {
	decode_matcher_snapshot(bytes, seq, FillCap::default(), FeeInterval::default())
}

/// Resting orders on both sides, one stop that waits and one that is queued, and unpaid fees.
/// Returns the ids of the bid, the ask, the waiting stop, and the queued one.
fn busy() -> (Harness, [OrderId; 4]) {
	let mut h = funded();
	let waiting = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 46, 0, 1, 1),
	);
	let queued = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 2),
	);
	let ask = h.next_seq();
	h.place(limit(acct(2), Side::Sell, 52, 3, 1));
	h.place(limit(acct(3), Side::Buy, 52, 1, 1));
	let bid = h.next_seq();
	h.place(limit(acct(3), Side::Buy, 48, 2, 2));
	assert_eq!(h.matcher.triggered.iter().collect::<Vec<_>>(), [&queued]);
	(h, [bid, ask, waiting, queued])
}

#[test]
fn a_snapshot_rebuilds_every_derived_index() {
	let (h, _) = busy();
	let restored = restored(&h.matcher);
	// None of the four is in the bytes, and none is empty here, so an equal one was rebuilt.
	assert_eq!(restored.stops_by_market.len(), 2);
	assert_eq!(restored.stops_by_market, h.matcher.stops_by_market);
	assert_eq!(restored.rows.open_counts().len(), 3);
	assert_eq!(restored.rows.open_counts(), h.matcher.rows.open_counts());
	assert_eq!(restored.pool.totals().len(), 2);
	assert_eq!(restored.pool.totals(), h.matcher.pool.totals());
	assert_eq!(restored, h.matcher);
}

/// Breaks one thing in the state of [`busy`], given its ids.
type Fault = fn(&mut Matcher, [OrderId; 4]);

#[test]
fn a_snapshot_of_an_impossible_state_is_refused() {
	fn order(m: &mut Matcher, id: OrderId) -> &mut crate::Order {
		m.orders.get_mut(&id).unwrap()
	}
	fn market(m: &mut Matcher) -> &mut crate::Market {
		m.markets.get_mut(&0).unwrap()
	}
	/// Gives the queued stop another id, in every index.
	fn rename_queued(m: &mut Matcher, from: OrderId, to: OrderId) {
		let stop = crate::Stop {
			id: to,
			..m.stops.remove(&from).unwrap()
		};
		m.stops.insert(to, stop);
		m.rows.change(&stop.account, |row| {
			row.ids.remove(from);
			row.ids.set(to, ());
			row.nonces.set(stop.nonce, to);
		});
		assert!(m.triggered.remove(from));
		m.triggered.push_back(to);
	}
	let faults: [(&str, &str, Fault); 28] = [
		(
			"one id for an order and a stop of two accounts",
			"an order and a stop share an id",
			|m, [bid, .., queued]| rename_queued(m, queued, bid),
		),
		(
			"one id for an order and a stop of one account",
			"an order and a stop share an id",
			|m, [bid, .., queued]| {
				let owner = m.stops[&queued].account;
				let maker = order(m, bid).account;
				m.rows.change(&maker, |row| row.ids.remove(bid));
				order(m, bid).account = owner;
				order(m, bid).nonce = 9;
				rename_queued(m, queued, bid);
			},
		),
		(
			"stop lock overflows",
			"the lock of a stop overflows",
			|m, [.., queued]| {
				let stop = m.stops.get_mut(&queued).unwrap();
				stop.price_ticks = u64::MAX;
				stop.qty_lots = u64::MAX;
			},
		),
		(
			"locks of one account overflow",
			"the locks overflow",
			|m, [bid, .., queued]| {
				let stop = m.stops.get_mut(&queued).unwrap();
				stop.kind = StopKind::Market;
				stop.price_ticks = 0;
				stop.locked = u128::MAX;
				let owner = stop.account;
				order(m, bid).account = owner;
				order(m, bid).nonce = 9;
			},
		),
		(
			"price 0",
			"a market has an invalid config or price",
			|m, _| market(m).reference_price_ticks = 0,
		),
		(
			"config",
			"a market has an invalid config or price",
			|m, _| market(m).config.tick_size = 0,
		),
		(
			"no market",
			"an order or a stop is in a market that is not listed",
			|m, _| m.markets.clear(),
		),
		(
			"empty book",
			"the books do not hold exactly the orders",
			|m, _| market(m).book.clear(),
		),
		(
			"more on the book",
			"the books do not hold exactly the orders",
			|m, _| market(m).book.insert(Side::Buy, 40, 3, 3),
		),
		(
			"no order",
			"the books do not hold exactly the orders",
			|m, [bid, ..]| {
				m.orders.remove(&bid);
			},
		),
		(
			"order id",
			"an order could not rest like this",
			|m, [bid, ..]| order(m, bid).id += 1,
		),
		(
			"order qty",
			"an order could not rest like this",
			|m, [bid, ..]| order(m, bid).remaining_lots = 0,
		),
		(
			"order lock",
			"the locked funds are not what the orders and stops lock",
			|m, [bid, ..]| order(m, bid).remaining_lots += 1,
		),
		(
			"order lock overflows",
			"the lock of an order overflows",
			|m, [bid, ..]| {
				market(m).config.tick_size = u128::MAX;
				order(m, bid).remaining_lots = u64::MAX;
			},
		),
		(
			"order tif",
			"an order could not rest like this",
			|m, [bid, ..]| order(m, bid).tif = TimeInForce::Ioc,
		),
		(
			"order priority",
			"an order could not rest like this",
			|m, [bid, ..]| order(m, bid).priority = u64::MAX,
		),
		(
			"order from the future",
			"an order could not rest like this",
			|m, _| m.last_seq = 3,
		),
		(
			"same nonce",
			"two orders or stops of an account share a nonce",
			|m, [bid, ask, ..]| {
				let owner = order(m, ask).account;
				order(m, bid).account = owner;
				order(m, bid).nonce = 1;
			},
		),
		(
			"no stop",
			"an index does not list exactly the orders and stops",
			|m, [.., waiting, _]| {
				m.stops.remove(&waiting);
			},
		),
		(
			"stop id",
			"a stop could not wait like this",
			|m, [.., waiting, _]| m.stops.get_mut(&waiting).unwrap().id += 1,
		),
		(
			"stop lock",
			"a stop does not lock what it needs",
			|m, [.., waiting, _]| m.stops.get_mut(&waiting).unwrap().locked += 1,
		),
		(
			"stop price",
			"a stop could not wait like this",
			|m, [.., waiting, _]| m.stops.get_mut(&waiting).unwrap().price_ticks = 9,
		),
		(
			"queued twice",
			"the trigger index does not list exactly the pending stops",
			|m, [.., queued]| {
				let stop = m.stops[&queued];
				let key = (stop.market, stop.side, stop.trigger_ticks, queued);
				m.stops_by_trigger.insert(key, ());
			},
		),
		(
			"neither queued nor waiting",
			"the trigger index does not list exactly the pending stops",
			|m, _| m.triggered.clear(),
		),
		(
			"queued order",
			"the triggered queue holds a stop that does not exist",
			|m, [bid, ..]| m.triggered.push_back(bid),
		),
		(
			"by account",
			"an index does not list exactly the orders and stops",
			|m, _| {
				for n in 1..=3 {
					m.rows.change(&acct(n), |row| row.ids = Default::default());
				}
			},
		),
		(
			"by nonce",
			"an index does not list exactly the orders and stops",
			|m, [bid, ..]| {
				m.rows.change(&acct(9), |row| row.nonces.set(9, bid));
			},
		),
		(
			"pool",
			"the locked funds are not what the orders and stops lock",
			|m, _| {
				for n in 1..=3 {
					m.rows
						.change(&acct(n), |row| row.balances = Default::default());
				}
				m.pool = Pool::default();
			},
		),
	];
	let (h, ids) = busy();
	for (what, why, fault) in faults {
		let mut broken = h.matcher.clone();
		fault(&mut broken, ids);
		assert_eq!(broken.check_state(), Err(why), "{what}");
		let bytes = encode_matcher_snapshot(&broken);
		let refused = decode(&bytes, broken.last_seq);
		assert_eq!(refused, Err(why), "{what}");
	}
}

/// Money in the pool that nothing locks, a zero, or more than fits is refused.
#[test]
fn a_snapshot_of_an_impossible_pool_is_refused() {
	let native = |amount| Funds {
		asset: QUOTE,
		amount,
	};
	let stored = |pool: &Pool, rows: &Rows| {
		let mut bytes = Vec::new();
		rows.encode_balances(&mut bytes);
		pool.accruals().encode_to(&mut bytes);
		StoredPool::decode(&mut &bytes[..]).unwrap()
	};
	let read = |pool: &Pool, rows: &Rows| Pool::from_stored(stored(pool, rows));
	let (mut free, mut rows) = (Pool::default(), Rows::default());
	free.attach(&acct(1), native(5)).unwrap();
	free.keep_free(&mut rows).unwrap();
	assert!(read(&free, &rows).is_err());

	let mut full = Pool::default();
	full.attach(&acct(1), native(u128::MAX)).unwrap();
	let mut rows = Rows::default();
	full.lock(
		&mut Held::new(&mut rows, acct(1)),
		&acct(1),
		QUOTE,
		u128::MAX,
	)
	.unwrap();
	assert_eq!(read(&full, &rows).unwrap().0.totals(), full.totals());
	full.accrue(&FEES, BASE, 1).unwrap();
	assert!(read(&full, &rows).is_ok());
	full.accrue(&FEES, QUOTE, 1).unwrap();
	assert!(read(&full, &rows).is_err());

	let zero = BTreeMap::from([((FEES, QUOTE), 0u128)]);
	assert!(Pool::from_stored((Default::default(), zero)).is_err());
}

/// The parts that are checked before the whole state name their check too.
#[test]
fn a_snapshot_names_what_is_wrong_with_a_part() {
	let (h, [.., queued]) = busy();
	let seq = h.matcher.last_seq;
	let mut broken = h.matcher.clone();
	broken.pool.attach(&acct(1), quote(5)).unwrap();
	broken.pool.keep_free(&mut broken.rows).unwrap();
	assert_eq!(
		decode(&encode_matcher_snapshot(&broken), seq),
		Err("the pool holds funds that nothing locks")
	);
	// The queue comes last: one id behind its length.
	let mut state = h.matcher.encode();
	state.truncate(state.len() - vec![queued].encode().len());
	state.extend(vec![queued, queued].encode());
	let framed = frame::encode(
		MATCHER_SNAPSHOT_MAGIC,
		MATCHER_SNAPSHOT_VERSION,
		seq,
		&Raw(state),
	);
	assert_eq!(
		decode(&framed, seq),
		Err("a stop is in the triggered queue twice")
	);
}

/// The seq in the header must be the one asked for and the state's own.
#[test]
fn a_snapshot_of_another_seq_is_refused() {
	let (h, _) = busy();
	let seq = h.matcher.last_seq;
	let bytes = encode_matcher_snapshot(&h.matcher);
	assert_eq!(decode(&bytes, seq + 1), Err("taken at another seq"));
	let lying = frame::encode(
		MATCHER_SNAPSHOT_MAGIC,
		MATCHER_SNAPSHOT_VERSION,
		seq + 1,
		&h.matcher,
	);
	assert_eq!(decode(&lying, seq + 1), Err("the state is at another seq"));
}

/// Bytes that encode as themselves, to frame a damaged state with a good checksum and hash.
struct Raw(Vec<u8>);

impl Encode for Raw {
	fn encode_to<T: Sink + ?Sized>(&self, dest: &mut T) {
		dest.write(&self.0);
	}
}

/// Whatever the bytes, decoding answers. What it lets through encodes to the same bytes, and
/// the matcher can go on with it.
#[test]
fn a_damaged_snapshot_never_panics() {
	let (mut h, [.., queued]) = busy();
	let next = placed(
		&mut h,
		stop(acct(2), Side::Buy, StopKind::Market, 55, 0, 1, 3),
	);
	queue(&mut h, next);
	assert!(h.matcher.is_triggered(queued));
	let (seq, state) = (h.matcher.last_seq, h.matcher.encode());
	let framed = |state| {
		frame::encode(
			MATCHER_SNAPSHOT_MAGIC,
			MATCHER_SNAPSHOT_VERSION,
			seq,
			&Raw(state),
		)
	};
	assert_eq!(framed(state.clone()), encode_matcher_snapshot(&h.matcher));
	for at in 0..state.len() {
		assert!(decode(&framed(state[..at].to_vec()), seq).is_err());
		for change in [1, 0x80, 0xff] {
			let mut damaged = state.clone();
			damaged[at] ^= change;
			if let Ok(mut matcher) = decode(&framed(damaged.clone()), seq) {
				assert_eq!(matcher.encode(), damaged);
				let record = MatcherRecord {
					seq: seq + 1,
					timestamp: u64::MAX,
					input: MatcherInput::RunTriggeredStop,
				};
				matcher.apply(&record).expect("applies");
			}
		}
	}
	let whole = encode_matcher_snapshot(&h.matcher);
	for at in 0..whole.len() {
		assert!(decode(&whole[..at], seq).is_err());
		let mut damaged = whole.clone();
		damaged[at] ^= 1;
		assert!(decode(&damaged, seq).is_err());
	}
}
