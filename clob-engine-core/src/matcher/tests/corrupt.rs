//! Records that would break an index, which are refused before they do, and indexes that are
//! broken already, which stop the matcher instead of giving a wrong answer.

use super::{
	stops::{placed, stop},
	triggers::queue,
	*,
};
use crate::{
	matcher::{decode_matcher_snapshot, encode_matcher_snapshot, legs::LegTally},
	EngineMode, FillCap, OrderId, StopKind,
};

fn order_with(nonce: u64) -> Message {
	Message::Place {
		order: limit(acct(1), Side::Buy, 48, 1, nonce),
		funds: quote(480),
	}
}

fn stop_with(nonce: u64) -> Message {
	Message::PlaceStop {
		stop: stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, nonce),
		funds: quote(560),
	}
}

/// The harness checks that the refusal changes nothing.
#[test]
fn a_nonce_that_is_open_is_not_taken_again() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 48, 1, 1));
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2),
	);
	let queued = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 3),
	);
	queue(&mut h, queued);
	for nonce in [1, 2, 3] {
		for again in [order_with(nonce), stop_with(nonce)] {
			let refused = h.try_apply(message(h.seq + 1, again));
			let error = MatcherError::NonceInUse {
				account: acct(1),
				nonce,
			};
			assert_eq!(refused, Err(error), "{again:?}");
		}
	}
	// It is the account's own.
	h.place(limit(acct(2), Side::Buy, 48, 1, 1));
	assert_eq!(h.matcher.rows.nonces().count(), 4);
}

#[test]
fn a_new_epoch_needs_a_freeze() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 48, 1, 1));
	for mode in [EngineMode::Active, EngineMode::Draining] {
		h.apply(MatcherInput::ModeChanged { mode });
		assert_eq!(
			h.try_apply(MatcherInput::Unfrozen { epoch: 1 }),
			Err(MatcherError::NotFrozen)
		);
	}
	assert_eq!(h.matcher.open_orders().count(), 1);
}

/// Breaks one index of a matcher with this order and this stop, both of account 1.
type Fault = fn(&mut Matcher, OrderId, OrderId);

/// Takes `id` out of the ids of account 1.
fn unlist(m: &mut Matcher, id: OrderId) {
	let removed = m.rows.change(&acct(1), |row| row.ids.remove(id));
	assert!(removed.is_some());
}

/// Takes `nonce` out of the nonces of account 1.
fn unname(m: &mut Matcher, nonce: u64) {
	let removed = m.rows.change(&acct(1), |row| row.nonces.remove(nonce));
	assert!(removed.is_some());
}

#[test]
fn a_broken_index_is_fatal() {
	let mut h = funded();
	let order = h.next_seq();
	h.place(limit(acct(1), Side::Sell, 52, 1, 1));
	let waiting = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2),
	);
	let cancel = |id| Message::Cancel {
		cancel: cancel_order(acct(1), 0, CancelTarget::Id(id)),
	};
	let fok = Message::Place {
		order: PlaceOrder {
			tif: TimeInForce::Fok,
			..limit(acct(2), Side::Buy, 52, 1, 1)
		},
		funds: quote(520),
	};
	let cases: [(&str, Fault, Message, OrderId); 6] = [
		(
			"order by account",
			|m, order, _| unlist(m, order),
			cancel(order),
			order,
		),
		(
			"order by nonce",
			|m, _, _| unname(m, 1),
			cancel(order),
			order,
		),
		(
			"stop by account",
			|m, _, stop| unlist(m, stop),
			cancel(waiting),
			waiting,
		),
		(
			"stop by nonce",
			|m, _, _| unname(m, 2),
			cancel(waiting),
			waiting,
		),
		(
			"stop by market",
			|m, _, stop| assert!(m.stops_by_market.remove(&(0, stop))),
			cancel(waiting),
			waiting,
		),
		(
			"order on the book only",
			|m, order, _| assert!(m.orders.remove(&order).is_some()),
			fok,
			order,
		),
	];
	for (what, fault, sent, id) in cases {
		let mut broken = h.matcher.clone();
		fault(&mut broken, order, waiting);
		let record = MatcherRecord {
			seq: h.seq + 1,
			timestamp: h.now,
			input: message(h.seq + 1, sent),
		};
		let answer = broken.apply(&record);
		assert_eq!(answer, Err(MatcherError::BookCorrupt(id)), "{what}");
		assert_eq!(broken.legs, LegTally::default(), "{what}");
		broken.pool.assert_nothing_free();
		broken.rows.assert_tidy();
		broken.pool.assert_counted(&broken.rows);
		let bytes = encode_matcher_snapshot(&broken);
		let (cap, interval) = (FillCap::default(), FeeInterval::default());
		let read = decode_matcher_snapshot(&bytes, broken.last_seq, cap, interval);
		assert!(read.is_err(), "{what}");
	}
	// An id that is open already cannot come in again.
	let twice = h.matcher.step(acct(1)).index_open(acct(1), 0, order, 9);
	assert_eq!(twice, Err(MatcherError::BookCorrupt(order)));
}

/// Cancel-all looks at all its orders before it cancels the first.
#[test]
fn a_cancel_all_that_misses_an_order_cancels_none() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 47, 1, 1));
	h.place(limit(acct(1), Side::Buy, 48, 1, 2));
	let missing = h.seq;
	assert!(h.matcher.orders.remove(&missing).is_some());
	let before = h.matcher.clone();
	for scope in [None, Some(0), Some(9)] {
		let cancel = cancel_all(acct(1), scope);
		let answer = h.matcher.apply(&MatcherRecord {
			seq: h.seq + 1,
			timestamp: h.now,
			input: message(h.seq + 1, Message::CancelAll { cancel }),
		});
		assert_eq!(answer, Err(MatcherError::BookCorrupt(missing)));
		assert_eq!(h.matcher, before);
	}
}

/// An error in the middle of a record leaves the money it was moving where a snapshot shows it.
#[test]
fn a_snapshot_after_a_fatal_error_is_refused() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 52, 1, 1));
	let maker = h.seq;
	let buy = |tif| Message::Place {
		order: PlaceOrder {
			tif,
			..limit(acct(2), Side::Buy, 52, 1, 1)
		},
		funds: quote(520),
	};
	let by_nonce: Fault = |m, _, _| unname(m, 1);
	let order: Fault = |m, id, _| assert!(m.orders.remove(&id).is_some());
	// The fee takes all that the maker gets, so nothing is left available. The slots are not in the
	// snapshot, so reading it would count them right again.
	let slot: Fault = |m, _, _| {
		m.markets.get_mut(&0).unwrap().config.maker_fee_bps = 10_000;
		m.rows.change(&acct(1), |row| row.slots.remove(0)).unwrap();
	};
	let free = "the pool holds funds that nothing locks";
	let index = "an index does not list exactly the orders and stops";
	// The second fails before anything is locked, the others after the taker paid.
	for (what, fault, tif, why) in [
		("after a fill", by_nonce, TimeInForce::Gtc, free),
		("before the lock", order, TimeInForce::Fok, free),
		(
			"after a fill that is all fee",
			slot,
			TimeInForce::Gtc,
			index,
		),
	] {
		let mut broken = h.matcher.clone();
		fault(&mut broken, maker, 0);
		let last_seq = broken.last_seq;
		let answer = broken.apply(&MatcherRecord {
			seq: h.seq + 1,
			timestamp: h.now,
			input: message(h.seq + 1, buy(tif)),
		});
		assert_eq!(answer, Err(MatcherError::BookCorrupt(maker)), "{what}");
		let totals = [(QUOTE, 520), (BASE, 100)].into();
		assert_eq!(*broken.pool.totals(), totals, "{what}");
		broken.rows.assert_tidy();
		broken.pool.assert_counted(&broken.rows);
		let (cap, interval) = (FillCap::default(), FeeInterval::default());
		let bytes = encode_matcher_snapshot(&broken);
		assert_eq!(
			decode_matcher_snapshot(&bytes, last_seq, cap, interval),
			Err(why),
			"{what}"
		);
	}
}

/// Every way to break one entry of `m`, by name.
fn faults(m: &Matcher) -> Vec<(String, Matcher)> {
	let mut all = vec![];
	let mut add = |what: String, fault: &dyn Fn(&mut Matcher)| {
		let mut broken = m.clone();
		fault(&mut broken);
		all.push((what, broken));
	};
	let orders = m.orders.values().map(|o| (o.account, o.id, o.nonce));
	let stops = m.stops.values().map(|s| (s.account, s.id, s.nonce));
	for (account, id, nonce) in orders.chain(stops) {
		add(format!("id of {id}"), &|m| {
			m.rows.change(&account, |row| row.ids.remove(id)).unwrap();
		});
		add(format!("nonce of {id}"), &|m| {
			m.rows
				.change(&account, |row| row.nonces.remove(nonce))
				.unwrap();
		});
		add(format!("order or stop {id}"), &|m| {
			assert!(m.orders.remove(&id).is_some() || m.stops.remove(&id).is_some());
		});
	}
	for order in m.orders.values() {
		add(format!("book of {}", order.id), &|m| {
			let book = &mut m.markets.get_mut(&0).unwrap().book;
			assert!(book.remove(order.side, order.price_ticks, order.priority, order.id));
		});
	}
	for stop in m.stops.values() {
		add(format!("market of {}", stop.id), &|m| {
			assert!(m.stops_by_market.remove(&(0, stop.id)));
		});
		add(format!("trigger of {}", stop.id), &|m| {
			let key = (0, stop.side, stop.trigger_ticks, stop.id);
			assert!(m.stops_by_trigger.remove(&key).is_some() || m.triggered.remove(stop.id));
		});
	}
	for (asset, total) in m.pool.totals() {
		for wrong in [0, 1, total - 1, u128::MAX] {
			add(format!("total of {asset:?}: {wrong}"), &|m| {
				let totals = m.pool.totals_mut();
				totals.remove(asset);
				if wrong > 0 {
					totals.insert(*asset, wrong);
				}
			});
		}
	}
	add("no such stop".into(), &|m| {
		assert!(m.stops_by_market.insert((0, 1)));
	});
	for account in [acct(1), acct(2), acct(3)] {
		for left in [0, 1] {
			add(format!("slots of {account:?}: {left}"), &|m| {
				m.rows.change(&account, |row| {
					row.slots.remove(0);
					if left > 0 {
						row.slots.set(0, left);
					}
				});
			});
		}
		for asset in [BASE, QUOTE] {
			add(format!("lock of {account:?} in {asset:?}"), &|m| {
				m.rows.change(&account, |row| row.balances.remove(asset));
			});
		}
	}
	all
}

/// One of everything a record can do to the orders and stops of `m`.
fn inputs(m: &Matcher, seq: Seq) -> Vec<MatcherInput> {
	let mut sent = vec![];
	for (n, side, price) in [
		(1, Side::Buy, 54),
		(2, Side::Buy, 54),
		(2, Side::Buy, 52),
		(2, Side::Sell, 46),
	] {
		let funds = |amount| match side {
			Side::Buy => quote(amount * 10 * u128::from(price)),
			Side::Sell => Funds {
				asset: BASE,
				amount: amount * 100,
			},
		};
		for (tif, lots) in [
			(TimeInForce::Gtc, 1),
			(TimeInForce::Gtc, 9),
			(TimeInForce::Fok, 2),
		] {
			sent.push(Message::Place {
				order: PlaceOrder {
					tif,
					..limit(acct(n), side, price, lots, 90)
				},
				funds: funds(u128::from(lots)),
			});
		}
		sent.push(Message::Place {
			order: market(acct(n), side, 3, 90),
			funds: funds(3),
		});
	}
	sent.push(stop_with(90));
	for order in m.orders.values() {
		// Fewer lots, more lots, and a price that trades.
		let across = match order.side {
			Side::Buy => 54,
			Side::Sell => 46,
		};
		for (price_ticks, qty_lots) in [(order.price_ticks, 1), (order.price_ticks, 4), (across, 1)]
		{
			for funds in [0, 5_000] {
				sent.push(Message::Amend {
					amend: Amend {
						account: order.account,
						market: 0,
						order_nonce: order.nonce,
						price_ticks,
						qty_lots,
						nonce: 91,
						expiry: u64::MAX,
						signer: Signer::Account,
					},
					base: funds,
					quote: funds,
				});
			}
		}
	}
	let orders = m.orders.values().map(|o| (o.account, o.id, o.nonce));
	let stops = m.stops.values().map(|s| (s.account, s.id, s.nonce));
	for (account, id, nonce) in orders.chain(stops) {
		for target in [CancelTarget::Id(id), CancelTarget::Nonce(nonce)] {
			let cancel = cancel_order(account, 0, target);
			sent.push(Message::Cancel { cancel });
		}
	}
	for account in [acct(1), acct(2), acct(3)] {
		let cancel = cancel_all(account, None);
		sent.push(Message::CancelAll { cancel });
		for asset in [BASE, QUOTE] {
			sent.push(Message::ReleaseFor {
				withdraw_id: 1,
				account,
				asset,
				need: u128::MAX,
			});
		}
	}
	let mut inputs: Vec<_> = sent.into_iter().map(|sent| message(seq, sent)).collect();
	inputs.push(MatcherInput::Advance);
	inputs.push(MatcherInput::RunTriggeredStop);
	inputs.push(MatcherInput::MarketUpdated {
		id: 0,
		config: MarketConfig {
			enabled: false,
			..m.market(0).unwrap().config
		},
	});
	inputs
}

/// Whatever is broken and whatever record finds it: either the record changed nothing, or no
/// snapshot of what it left is read back. No money is missing in both.
#[test]
fn a_failed_record_changes_nothing_or_is_never_read_back() {
	let mut h = funded();
	// Fees of both assets wait to be paid out.
	h.place(limit(acct(1), Side::Sell, 50, 5, 5));
	h.place(limit(acct(2), Side::Buy, 50, 5, 5));
	h.place(limit(acct(1), Side::Sell, 52, 2, 1));
	h.place(limit(acct(1), Side::Buy, 47, 2, 2));
	h.place(limit(acct(2), Side::Sell, 53, 2, 1));
	h.place(limit(acct(2), Side::Buy, 48, 2, 2));
	let stops = [
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 55, 1, 3),
		stop(acct(1), Side::Buy, StopKind::Market, 54, 0, 1, 4),
		stop(acct(2), Side::Sell, StopKind::Limit, 46, 46, 1, 3),
		// All that account 3 has open.
		stop(acct(3), Side::Sell, StopKind::Limit, 45, 45, 1, 1),
	];
	let [_, second, third, _] = stops.map(|stop| placed(&mut h, stop));
	queue(&mut h, second);
	queue(&mut h, third);
	let seq = h.seq + 1;
	let (mut untouched, mut refused, mut unmarked, mut read_back) = (0, 0, 0, vec![]);
	// With the highest fee the side that rests gets nothing. The later time is in the next fee
	// interval, so that a record pays the fees out as well.
	for (maker_fee_bps, later) in [(10, 0), (10, 1_000), (10_000, 0), (10_000, 1_000)] {
		let mut whole = h.matcher.clone();
		whole.markets.get_mut(&0).unwrap().config.maker_fee_bps = maker_fee_bps;
		assert_eq!(whole.accruals().count(), 2);
		for (what, before) in faults(&whole) {
			for input in inputs(&whole, seq) {
				let mut after = before.clone();
				let what = format!("{what}, {input:?}, {later} ms later");
				let record = MatcherRecord {
					seq,
					timestamp: h.now + later,
					input,
				};
				let Err(error) = after.apply(&record) else {
					continue;
				};
				after.rows.assert_tidy();
				after.pool.assert_nothing_free();
				assert_eq!(after.legs, LegTally::default(), "{what}");
				if !what.starts_with("lock") && !what.starts_with("total") {
					after.pool.assert_counted(&after.rows);
				}
				if after == before {
					untouched += 1;
					continue;
				}
				// Without the mark there is still a change: one that did nothing gets none.
				let mut bare = after.clone();
				bare.rows.change(&acct(0), |row| row.ids.remove(seq));
				assert!(bare != before, "{what}");
				// Such a record only passed money on, fees that are due among it, and failed at that.
				unmarked += usize::from(bare == after);
				refused += 1;
				let bytes = encode_matcher_snapshot(&after);
				let (cap, interval) = (FillCap::default(), FeeInterval::default());
				let read = decode_matcher_snapshot(&bytes, seq - 1, cap, interval);
				if read.is_ok() {
					read_back.push(format!("{what}: {error}"));
				}
			}
		}
	}
	assert!(read_back.is_empty(), "{read_back:#?}");
	let counts = [untouched, refused, unmarked];
	assert!(counts.iter().all(|count| *count > 0), "{counts:?}");
}
