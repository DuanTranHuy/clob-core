//! Stop triggering: fills move pending stops to the triggered queue, and each
//! `MatcherInput::RunTriggeredStop` runs the head of the queue as an order.

use super::{
	snapshot::restored,
	stops::{placed, stop},
	*,
};
use crate::{quote_units, CancelReason, EngineMode, OrderId, RejectReason, StopKind};

/// Account 2 rests a sell of one lot at `price` and account 3 buys it: one fill at `price`.
fn trade(h: &mut Harness, price: u64) {
	let nonce = h.next_seq();
	h.place(limit(acct(2), Side::Sell, price, 1, nonce));
	let outputs = h.place(limit(acct(3), Side::Buy, price, 1, nonce));
	assert!(
		outputs
			.iter()
			.any(|output| matches!(output, Output::Fill(fill) if fill.price_ticks == price)),
		"{outputs:?}"
	);
}

/// Runs the head of the triggered queue.
pub(super) fn run(h: &mut Harness) -> Vec<Output> {
	h.apply(MatcherInput::RunTriggeredStop).outputs
}

/// Moves a pending stop to the triggered queue, as the trigger pass does.
pub(super) fn queue(h: &mut Harness, id: OrderId) {
	let stop = h.matcher.stops[&id];
	let key = (stop.market, stop.side, stop.trigger_ticks, id);
	assert!(h.matcher.stops_by_trigger.remove(&key).is_some());
	h.matcher.triggered.push_back(id);
}

/// The triggered queue, front first.
pub(super) fn queue_of(h: &Harness) -> Vec<OrderId> {
	h.matcher.triggered.iter().copied().collect()
}

fn accepted(id: OrderId, n: u8, side: Side, price_ticks: u64, qty_lots: u64, nonce: u64) -> Output {
	Output::OrderAccepted {
		order_id: id,
		account: acct(n),
		market: 0,
		side,
		price_ticks,
		qty_lots,
		nonce,
	}
}

#[test]
fn buy_stop_triggers_when_fill_reaches_trigger() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 2, 1),
	);
	let lock = quote_units(&config(), 53, 2).unwrap();
	// A fill below the trigger leaves it pending.
	trade(&mut h, 51);
	assert!(!h.matcher.has_triggered());
	assert_eq!(h.matcher.stops_by_trigger.len(), 1);
	trade(&mut h, 52);
	assert!(h.matcher.has_triggered());
	assert_eq!(queue_of(&h), [id]);
	// Queued: out of the trigger index, still a stop, still holding its lock and its slot.
	assert!(h.matcher.stops_by_trigger.is_empty());
	assert!(h.matcher.stop(id).is_some());
	assert_eq!(h.held(acct(1), QUOTE), lock);
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 1);
	// A later fill past the trigger does not queue it twice.
	trade(&mut h, 53);
	assert_eq!(queue_of(&h), [id]);
}

#[test]
fn sell_stop_triggers_on_intermediate_fill_even_if_final_price_recovers() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 49, 0, 2, 1),
	);
	h.place(limit(acct(2), Side::Buy, 47, 2, 10));
	h.place(limit(acct(2), Side::Sell, 48, 1, 11));
	h.place(limit(acct(2), Side::Sell, 51, 1, 12));
	// One taker fills at 48 and then at 51: the input ends above the trigger.
	let outputs = h.place(limit(acct(3), Side::Buy, 51, 2, 1));
	let prices: Vec<u64> = outputs
		.iter()
		.filter_map(|output| match output {
			Output::Fill(fill) => Some(fill.price_ticks),
			_ => None,
		})
		.collect();
	assert_eq!(prices, [48, 51]);
	assert_eq!(h.matcher.market(0).unwrap().reference_price_ticks, 51);
	assert_eq!(queue_of(&h), [id]);

	// It runs as an IOC market sell into the bid.
	let outputs = run(&mut h);
	assert_eq!(outputs.len(), 3, "{outputs:?}");
	assert_eq!(outputs[0], Output::StopTriggered { stop_id: id });
	assert_eq!(outputs[1], accepted(id, 1, Side::Sell, 0, 2, 1));
	assert!(matches!(
		&outputs[2],
		Output::Fill(fill) if fill.taker_order == id && fill.price_ticks == 47 && fill.qty_lots == 2
	));
	assert_eq!(h.held(acct(1), BASE), 0);
	assert!(h.matcher.stop(id).is_none() && h.matcher.order(id).is_none());
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 0);
	assert!(!h.matcher.has_triggered());
}

/// A record that brings `order` and what it locks.
fn place(h: &Harness, order: PlaceOrder) -> Message {
	Message::Place {
		order,
		funds: h.funds_of(&order),
	}
}

/// Three buy stops of account 1, the asks that make them cascade, and the fill that starts
/// it. Returns the messages and the stop ids `(a, b, c)`: `a` and `b` trigger together, and
/// `a`'s own fill triggers `c`, which was placed first.
fn cascade(h: &Harness) -> (Vec<Message>, [OrderId; 3]) {
	let first = h.next_seq();
	let buy = |trigger, price, nonce| Message::PlaceStop {
		stop: stop(
			acct(1),
			Side::Buy,
			StopKind::Limit,
			trigger,
			price,
			1,
			nonce,
		),
		funds: quote(u128::from(price) * 10),
	};
	let messages = vec![
		buy(53, 54, 1),
		buy(52, 53, 2),
		buy(51, 51, 3),
		place(h, limit(acct(2), Side::Sell, 53, 1, 1)),
		place(h, limit(acct(2), Side::Sell, 52, 1, 2)),
		place(h, limit(acct(3), Side::Buy, 52, 1, 1)),
	];
	(messages, [first + 1, first + 2, first])
}

/// Sends `message` as the ledger would.
fn send(h: &mut Harness, message: Message) {
	match message {
		Message::Place { order, funds } => h.send(order, funds),
		Message::PlaceStop { stop, funds } => h.send_stop(stop, funds),
		other => panic!("not part of a cascade: {other:?}"),
	};
}

#[test]
fn cascade_runs_one_record_per_stop_in_id_order() {
	let mut h = funded();
	let (messages, [a, b, c]) = cascade(&h);
	for message in messages {
		send(&mut h, message);
	}
	// By trigger price `b` (51) sorts before `a` (52); the queue is in id order.
	assert_eq!(queue_of(&h), [a, b]);

	// `a` buys the ask at 53, and that fill triggers `c`, which queues behind `b`.
	let outputs = run(&mut h);
	assert_eq!(outputs.len(), 3, "{outputs:?}");
	assert_eq!(outputs[0], Output::StopTriggered { stop_id: a });
	assert_eq!(outputs[1], accepted(a, 1, Side::Buy, 53, 1, 2));
	assert!(matches!(
		&outputs[2],
		Output::Fill(fill) if fill.taker_order == a && fill.price_ticks == 53
	));
	assert_eq!(queue_of(&h), [b, c]);

	let outputs = run(&mut h);
	assert_eq!(outputs[0], Output::StopTriggered { stop_id: b });
	assert_eq!(queue_of(&h), [c]);

	let outputs = run(&mut h);
	assert_eq!(outputs[0], Output::StopTriggered { stop_id: c });
	assert!(!h.matcher.has_triggered());
	assert_eq!(h.matcher.open_stops().count(), 0);
	// `b` and `c` rest as orders.
	assert_eq!(
		h.matcher
			.open_orders()
			.map(|order| order.id)
			.collect::<Vec<_>>(),
		[c, b]
	);
}

#[test]
fn triggered_stop_limit_rests_as_gtc() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 2, 7),
	);
	let lock = quote_units(&config(), 53, 2).unwrap();
	trade(&mut h, 52);
	let seq = h.next_seq();
	let outputs = run(&mut h);
	assert_eq!(
		outputs,
		vec![
			Output::StopTriggered { stop_id: id },
			accepted(id, 1, Side::Buy, 53, 2, 7),
			Output::OrderRested {
				order_id: id,
				remaining_lots: 2
			},
		]
	);
	// The order keeps the stop's id and nonce, and queues where the run record puts it.
	let order = *h.matcher.order(id).unwrap();
	assert_eq!(
		(order.tif, order.nonce, order.priority),
		(TimeInForce::Gtc, 7, seq)
	);
	assert_eq!((order.price_ticks, order.remaining_lots), (53, 2));
	assert!(h.matcher.stop(id).is_none());
	assert_eq!(h.matcher.open_stops().count(), 0);
	// The stop's lock is now the order's, and its cap slot is the order's: one, not two.
	assert_eq!(h.held(acct(1), QUOTE), lock);
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 1);
	// Cancel by the stop's nonce still finds it.
	let outputs = h
		.cancel(cancel_order(acct(1), 0, CancelTarget::Nonce(7)))
		.outputs;
	assert!(matches!(
		outputs.as_slice(),
		[Output::OrderCancelled { order_id, reason: CancelReason::User, .. }] if *order_id == id
	));
	assert_eq!(h.held(acct(1), QUOTE), 0);
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 0);
}

#[test]
fn triggered_stop_limit_buy_refunds_price_improvement() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 55, 2, 1),
	);
	trade(&mut h, 52);
	h.place(limit(acct(2), Side::Sell, 53, 1, 90));
	let outputs = run(&mut h);
	assert!(matches!(
		outputs.as_slice(),
		[
			Output::StopTriggered { .. },
			Output::OrderAccepted { .. },
			Output::Fill(fill),
			Output::OrderRested { remaining_lots: 1, .. },
		] if fill.price_ticks == 53 && fill.taker_order == id
	));
	// One lot bought at 53, one resting at 55.
	let paid = quote_units(&config(), 53, 1).unwrap();
	let rest = quote_units(&config(), 55, 1).unwrap();
	assert_eq!(
		h.balance(acct(1), QUOTE),
		Balance {
			available: 100_000 - paid - rest,
			locked: rest
		}
	);
}

#[test]
fn triggered_stop_market_buy_capped_by_locked_quote_after_gap() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Market, 52, 0, 10, 1),
	);
	// Locked for 10 lots at 57, the top of the band around the trigger.
	let lock = quote_units(&config(), 57, 10).unwrap();
	assert_eq!(h.held(acct(1), QUOTE), lock);
	trade(&mut h, 52);
	// The band widens before the stop runs, and the only ask is past what it locked for.
	h.apply(MatcherInput::MarketUpdated {
		id: 0,
		config: MarketConfig {
			band_up_bps: 3_000,
			..config()
		},
	});
	h.place(limit(acct(2), Side::Sell, 62, 20, 90));
	let outputs = run(&mut h);
	assert_eq!(outputs.len(), 4, "{outputs:?}");
	assert_eq!(outputs[0], Output::StopTriggered { stop_id: id });
	assert_eq!(outputs[1], accepted(id, 1, Side::Buy, 0, 10, 1));
	// 5_700 locked buys 9 lots at 620 each.
	assert!(matches!(
		&outputs[2],
		Output::Fill(fill) if fill.price_ticks == 62 && fill.qty_lots == 9
	));
	assert_eq!(
		outputs[3],
		Output::OrderCancelled {
			order_id: id,
			account: acct(1),
			market: 0,
			remaining_lots: 1,
			reason: CancelReason::Unfilled,
		}
	);
	let paid = quote_units(&config(), 62, 9).unwrap();
	assert!(paid <= lock);
	assert_eq!(
		h.balance(acct(1), QUOTE),
		Balance {
			available: 100_000 - paid,
			locked: 0
		}
	);
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 0);
}

#[test]
fn triggered_stop_market_buy_stops_at_the_band() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Market, 52, 0, 2, 1),
	);
	trade(&mut h, 52);
	// 58 is past the band around 52 (57): nothing fills and the whole lock comes back.
	h.place(limit(acct(2), Side::Sell, 58, 5, 90));
	let outputs = run(&mut h);
	assert!(matches!(
		outputs.as_slice(),
		[
			Output::StopTriggered { .. },
			Output::OrderAccepted { .. },
			Output::OrderCancelled { order_id, remaining_lots: 2, reason: CancelReason::Unfilled, .. },
		] if *order_id == id
	));
	assert_eq!(
		h.balance(acct(1), QUOTE),
		Balance {
			available: 100_000,
			locked: 0
		}
	);
}

#[test]
fn triggered_stop_failing_band_rejects_and_unlocks() {
	let mut h = funded();
	// A sell stop whose limit is far below its trigger: out of the band when it runs.
	let id = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Limit, 48, 40, 2, 5),
	);
	assert_eq!(h.held(acct(1), BASE), 200);
	trade(&mut h, 48);
	assert_eq!(queue_of(&h), [id]);
	let outputs = run(&mut h);
	assert_eq!(
		outputs,
		vec![Output::StopRejected {
			stop_id: id,
			account: acct(1),
			market: 0,
			reason: RejectReason::PriceOutOfBand,
		}]
	);
	assert_eq!(h.held(acct(1), BASE), 0);
	assert!(h.matcher.stop(id).is_none() && h.matcher.order(id).is_none());
	assert!(!h.matcher.has_triggered());
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 0);
	// Its nonce names nothing any more.
	let outputs = h
		.cancel(cancel_order(acct(1), 0, CancelTarget::Nonce(5)))
		.outputs;
	assert!(matches!(
		outputs.as_slice(),
		[Output::CancelRejected { .. }]
	));
}

#[test]
fn triggered_stop_applies_self_trade_prevention() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 1),
	);
	trade(&mut h, 52);
	// The stop's owner rests the only ask it would cross.
	let own = h.next_seq();
	h.place(limit(acct(1), Side::Sell, 53, 1, 2));
	let outputs = run(&mut h);
	assert!(matches!(
		outputs.as_slice(),
		[
			Output::StopTriggered { .. },
			Output::OrderAccepted { .. },
			Output::OrderCancelled { order_id, reason: CancelReason::SelfTrade, .. },
			Output::OrderRested { order_id: rested, remaining_lots: 1 },
		] if *order_id == own && *rested == id
	));
}

#[test]
fn no_trigger_while_draining_then_runs_after_active() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 1),
	);
	trade(&mut h, 52);
	h.apply(MatcherInput::ModeChanged {
		mode: EngineMode::Draining,
	});
	let before = h.balance(acct(1), QUOTE);
	assert_eq!(run(&mut h), vec![]);
	assert_eq!(queue_of(&h), [id]);
	assert!(h.matcher.stop(id).is_some());
	assert_eq!(h.balance(acct(1), QUOTE), before);
	// The owner can still cancel it; here it waits instead.
	h.apply(MatcherInput::ModeChanged {
		mode: EngineMode::Active,
	});
	let outputs = run(&mut h);
	assert_eq!(outputs[0], Output::StopTriggered { stop_id: id });
	assert!(!h.matcher.has_triggered());
	assert!(h.matcher.order(id).is_some());
}

#[test]
fn run_triggered_on_empty_is_noop() {
	let mut h = funded();
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 1),
	);
	let before = h.matcher.clone();
	assert_eq!(run(&mut h), vec![]);
	assert_eq!(h.matcher.stops, before.stops);
	assert_eq!(h.matcher.pool, before.pool);
	assert_eq!(h.matcher.rows, before.rows);
	assert_eq!(h.matcher.last_seq(), before.last_seq() + 1);
}

/// A matcher that is restored from a snapshot before every record, with stops in the queue too,
/// answers as the one that never stopped.
#[test]
fn replay_determinism_with_cascade() {
	let h = funded();
	let (messages, _) = cascade(&h);
	let inputs = (h.next_seq()..)
		.zip(messages)
		.map(|(seq, sent)| message(seq, sent))
		.chain(std::iter::repeat_n(MatcherInput::RunTriggeredStop, 4));
	let (mut live, mut replay) = (h.matcher.clone(), h.matcher.clone());
	let mut queued = 0;
	for (seq, input) in (h.next_seq()..).zip(inputs) {
		let record = MatcherRecord {
			seq,
			timestamp: h.now,
			input,
		};
		replay = restored(&replay);
		let applied = live.apply(&record).unwrap();
		assert_eq!(replay.apply(&record).unwrap(), applied, "record {seq}");
		assert_eq!(live, replay);
		assert_eq!(live.state_hash(), replay.state_hash());
		queued = queued.max(live.triggered_len());
	}
	assert_eq!(queued, 2, "a snapshot held a queue");
	assert!(!live.has_triggered());
	assert_eq!(live.open_orders().count(), 2);
}

/// Accounts 2 and 3 can trade next at 49, 50, 51, or 52, and account 1 has a stop on each side
/// of 50: `(the harness, the buy stop at 52, the sell stop at 49)`.
fn between_stops() -> (Harness, OrderId, OrderId) {
	let mut h = funded();
	let buy = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 1),
	);
	let sell = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 49, 0, 1, 2),
	);
	(h, buy, sell)
}

/// A trade at the trigger reaches the stop and one a tick short does not, whoever takes.
#[test]
fn both_bounds_of_the_trigger_range_are_exact() {
	for maker_side in [Side::Sell, Side::Buy] {
		for price in 49..=52 {
			let (mut h, buy, sell) = between_stops();
			h.place(limit(acct(2), maker_side, price, 1, 1));
			let outputs = h.place(limit(acct(3), maker_side.opposite(), price, 1, 1));
			assert!(matches!(outputs[1], Output::Fill(_)), "{outputs:?}");
			let expected = match price {
				49 => vec![sell],
				52 => vec![buy],
				_ => vec![],
			};
			assert_eq!(queue_of(&h), expected, "{price}");
			assert_eq!(h.matcher.triggered_len(), expected.len());
			for id in [buy, sell] {
				assert_eq!(h.matcher.is_triggered(id), expected.contains(&id));
			}
		}
	}
}

#[test]
fn a_fill_of_an_amend_triggers_a_stop() {
	let (mut h, _, sell) = between_stops();
	h.place(limit(acct(2), Side::Sell, 49, 1, 1));
	h.place(limit(acct(3), Side::Buy, 48, 1, 2));
	let outputs = h.amend(Amend {
		account: acct(3),
		market: 0,
		order_nonce: 2,
		price_ticks: 49,
		qty_lots: 1,
		nonce: 3,
		expiry: u64::MAX,
		signer: Signer::Account,
	});
	assert!(matches!(outputs[1], Output::Fill(_)), "{outputs:?}");
	assert_eq!(queue_of(&h), [sell]);
}

/// A trade in one market does not reach the stops of another.
#[test]
fn a_fill_reaches_only_stops_of_its_market() {
	let (mut h, _, _) = between_stops();
	h.apply(market_created(1, config()));
	let elsewhere = |account, side| PlaceOrder {
		market: 1,
		..limit(account, side, 52, 1, 1)
	};
	h.place(elsewhere(acct(2), Side::Sell));
	let outputs = h.place(elsewhere(acct(3), Side::Buy));
	assert!(matches!(outputs[1], Output::Fill(_)), "{outputs:?}");
	assert!(!h.matcher.has_triggered());
	assert_eq!(h.matcher.open_stops().count(), 2);
}

/// The leg of a stop is open while it waits, while it is queued, and while its order rests. It
/// closes with the record after which the order can never rest again.
#[test]
fn a_triggered_stop_keeps_its_leg_until_it_finishes() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 2, 1),
	);
	let doomed = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 48, 0, 1, 2),
	);
	let legs = |h: &Harness| h.legs.get(&(acct(1), 0)).copied();
	trade(&mut h, 52);
	assert_eq!((queue_of(&h), legs(&h)), (vec![id], Some(2)));
	// It rests: nothing closes and nothing comes back.
	let applied = h.apply(MatcherInput::RunTriggeredStop);
	assert_eq!(
		applied.outputs.last(),
		Some(&Output::OrderRested {
			order_id: id,
			remaining_lots: 2
		})
	);
	assert_eq!((applied.returns, legs(&h)), (vec![], Some(2)));
	// A partial fill keeps the leg and the last one closes it, once.
	let sell = |nonce| limit(acct(2), Side::Sell, 53, 1, nonce);
	let closes = |applied: &Applied| applied.returns.contains(&closed(acct(1), 1));
	let first = h.send(sell(90), h.funds_of(&sell(90)));
	assert_eq!((closes(&first), legs(&h)), (false, Some(2)));
	let last = h.send(sell(91), h.funds_of(&sell(91)));
	assert_eq!((closes(&last), legs(&h)), (true, Some(1)));

	// A stop-market never rests: its leg closes with the record that runs it.
	trade(&mut h, 48);
	assert_eq!((queue_of(&h), legs(&h)), (vec![doomed], Some(1)));
	let applied = h.apply(MatcherInput::RunTriggeredStop);
	assert_eq!(
		applied.returns,
		[credit(acct(1), BASE, 100), closed(acct(1), 1)]
	);
	assert_eq!(legs(&h), None);
}

/// Whatever else the account owns, the run spends only what the stop locked, and what it does
/// not spend goes back with the same record.
#[test]
fn a_stop_market_buy_spends_only_its_budget() {
	let mut h = funded();
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Market, 52, 0, 10, 1),
	);
	trade(&mut h, 52);
	// A tick is worth 10 quote, so 5_700 is locked: 10 lots at 57. It pays for 9 lots at 62.
	h.apply(MatcherInput::MarketUpdated {
		id: 0,
		config: MarketConfig {
			band_up_bps: 3_000,
			..config()
		},
	});
	h.place(limit(acct(2), Side::Sell, 62, 20, 90));
	assert_eq!(h.free(acct(1), QUOTE), 94_300);
	let applied = h.apply(MatcherInput::RunTriggeredStop);
	assert!(matches!(
		applied.outputs[2],
		Output::Fill(ref fill) if fill.qty_lots == 9 && fill.quote_amount == 5_580
	));
	// 900 base less the 2 of the taker fee.
	assert_eq!(
		applied.returns,
		[
			credit(acct(1), QUOTE, 120),
			credit(acct(1), BASE, 898),
			credit(acct(2), QUOTE, 5_574),
			closed(acct(1), 1),
		]
	);
	assert_eq!(
		h.balance(acct(1), QUOTE),
		Balance {
			available: 94_420,
			locked: 0
		}
	);
}

#[test]
fn the_queue_and_its_order_are_part_of_the_state_hash() {
	let (mut h, buy, sell) = between_stops();
	let pending = h.matcher.state_hash();
	let mut other = h.clone();
	for id in [buy, sell] {
		queue(&mut h, id);
	}
	for id in [sell, buy] {
		queue(&mut other, id);
	}
	assert_ne!(h.matcher.state_hash(), pending);
	assert_ne!(h.matcher.state_hash(), other.matcher.state_hash());
}
