//! Stop triggering: fills move pending stops to the triggered queue, and each
//! `Input::RunTriggeredStop` runs the head of the queue as an order.

use super::{
	stops::{cancel, funded, locked, placed, stop},
	*,
};
use crate::{
	quote_units, Balance, CancelReason, CancelTarget, OrderId, RejectReason, StopKind, TimeInForce,
};
use scale_codec::{Decode, Encode};

/// `funded`, plus account 3 with base and quote: 2 makes and 3 takes, so account 1's stops
/// never meet an order of their own.
fn market() -> Harness {
	let mut h = funded();
	h.deposit(acct(3), QUOTE, 1_000_000);
	h.deposit(acct(3), BASE, 100_000);
	h
}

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

fn run(h: &mut Harness) -> Vec<Output> {
	h.apply(Input::RunTriggeredStop)
}

fn queue_of(h: &Harness) -> Vec<OrderId> {
	h.engine.triggered.iter().copied().collect()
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
	let mut h = market();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 2, 1),
	);
	let lock = quote_units(&config(), 53, 2).unwrap();
	// A fill below the trigger leaves it pending.
	trade(&mut h, 51);
	assert!(!h.engine.has_triggered());
	assert_eq!(h.engine.stops_by_trigger.len(), 1);
	trade(&mut h, 52);
	assert!(h.engine.has_triggered());
	assert_eq!(queue_of(&h), [id]);
	// Queued: out of the trigger index, still a stop, still holding its lock and its slot.
	assert!(h.engine.stops_by_trigger.is_empty());
	assert!(h.engine.stop(id).is_some());
	assert_eq!(locked(&h, 1, QUOTE), lock);
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 1);
	// A later fill past the trigger does not queue it twice.
	trade(&mut h, 53);
	assert_eq!(queue_of(&h), [id]);
}

#[test]
fn sell_stop_triggers_on_intermediate_fill_even_if_final_price_recovers() {
	let mut h = market();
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
	assert_eq!(h.engine.market(0).unwrap().reference_price_ticks, 51);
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
	assert_eq!(locked(&h, 1, BASE), 0);
	assert!(h.engine.stop(id).is_none() && h.engine.order(id).is_none());
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 0);
	assert!(!h.engine.has_triggered());
}

/// Three buy stops of account 1, the asks that make them cascade, and the fill that starts
/// it. Returns the inputs and the stop ids `(a, b, c)`: `a` and `b` trigger together, and
/// `a`'s own fill triggers `c`, which was placed first.
fn cascade(h: &Harness) -> (Vec<Input>, [OrderId; 3]) {
	let first = h.next_seq();
	let inputs = vec![
		Input::PlaceStop(stop(acct(1), Side::Buy, StopKind::Limit, 53, 54, 1, 1)),
		Input::PlaceStop(stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 2)),
		Input::PlaceStop(stop(acct(1), Side::Buy, StopKind::Limit, 51, 51, 1, 3)),
		Input::PlaceOrder(limit(acct(2), Side::Sell, 53, 1, 1)),
		Input::PlaceOrder(limit(acct(2), Side::Sell, 52, 1, 2)),
		Input::PlaceOrder(limit(acct(3), Side::Buy, 52, 1, 1)),
	];
	(inputs, [first + 1, first + 2, first])
}

#[test]
fn cascade_runs_one_record_per_stop_in_id_order() {
	let mut h = market();
	let (inputs, [a, b, c]) = cascade(&h);
	for input in inputs {
		h.apply(input);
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
	assert!(!h.engine.has_triggered());
	assert_eq!(h.engine.open_stops().count(), 0);
	// `b` and `c` rest as orders.
	assert_eq!(
		h.engine
			.open_orders()
			.map(|order| order.id)
			.collect::<Vec<_>>(),
		[c, b]
	);
}

#[test]
fn triggered_stop_limit_rests_as_gtc() {
	let mut h = market();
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
	let order = *h.engine.order(id).unwrap();
	assert_eq!(
		(order.tif, order.nonce, order.priority),
		(TimeInForce::Gtc, 7, seq)
	);
	assert_eq!((order.price_ticks, order.remaining_lots), (53, 2));
	assert!(h.engine.stop(id).is_none());
	assert_eq!(h.engine.open_stops().count(), 0);
	// The stop's lock is now the order's, and its cap slot is the order's: one, not two.
	assert_eq!(locked(&h, 1, QUOTE), lock);
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 1);
	// Cancel by the stop's nonce still finds it.
	let outputs = h.apply(cancel(acct(1), 0, CancelTarget::Nonce(7)));
	assert!(matches!(
		outputs.as_slice(),
		[Output::OrderCancelled { order_id, reason: CancelReason::User, .. }] if *order_id == id
	));
	assert_eq!(locked(&h, 1, QUOTE), 0);
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 0);
}

#[test]
fn triggered_stop_limit_buy_refunds_price_improvement() {
	let mut h = market();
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
		h.engine.balance(&acct(1), QUOTE),
		Balance {
			available: 1_000_000 - paid - rest,
			locked: rest
		}
	);
}

#[test]
fn triggered_stop_market_buy_capped_by_locked_quote_after_gap() {
	let mut h = market();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Market, 52, 0, 10, 1),
	);
	// Locked for 10 lots at 57, the top of the band around the trigger.
	let lock = quote_units(&config(), 57, 10).unwrap();
	assert_eq!(locked(&h, 1, QUOTE), lock);
	trade(&mut h, 52);
	// The band widens before the stop runs, and the only ask is past what it locked for.
	h.apply(Input::MarketUpdated {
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
		h.engine.balance(&acct(1), QUOTE),
		Balance {
			available: 1_000_000 - paid,
			locked: 0
		}
	);
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 0);
}

#[test]
fn triggered_stop_market_buy_stops_at_the_band() {
	let mut h = market();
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
		h.engine.balance(&acct(1), QUOTE),
		Balance {
			available: 1_000_000,
			locked: 0
		}
	);
}

#[test]
fn triggered_stop_failing_band_rejects_and_unlocks() {
	let mut h = market();
	// A sell stop whose limit is far below its trigger: out of the band when it runs.
	let id = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Limit, 48, 40, 2, 5),
	);
	assert_eq!(locked(&h, 1, BASE), 200);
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
	assert_eq!(locked(&h, 1, BASE), 0);
	assert!(h.engine.stop(id).is_none() && h.engine.order(id).is_none());
	assert!(!h.engine.has_triggered());
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 0);
	// Its nonce names nothing any more.
	let outputs = h.apply(cancel(acct(1), 0, CancelTarget::Nonce(5)));
	assert!(matches!(
		outputs.as_slice(),
		[Output::CancelRejected { .. }]
	));
}

#[test]
fn triggered_stop_applies_self_trade_prevention() {
	let mut h = market();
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
	let mut h = market();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 1),
	);
	trade(&mut h, 52);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	let before = h.engine.balance(&acct(1), QUOTE);
	assert_eq!(run(&mut h), vec![]);
	assert_eq!(queue_of(&h), [id]);
	assert!(h.engine.stop(id).is_some());
	assert_eq!(h.engine.balance(&acct(1), QUOTE), before);
	// The owner can still cancel it; here it waits instead.
	h.apply(Input::ModeChanged {
		mode: EngineMode::Active,
	});
	let outputs = run(&mut h);
	assert_eq!(outputs[0], Output::StopTriggered { stop_id: id });
	assert!(!h.engine.has_triggered());
	assert!(h.engine.order(id).is_some());
}

#[test]
fn run_triggered_on_empty_is_noop() {
	let mut h = market();
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 1),
	);
	let before = h.engine.clone();
	assert_eq!(run(&mut h), vec![]);
	assert_eq!(h.engine.stops, before.stops);
	assert_eq!(h.engine.balances(), before.balances());
	assert_eq!(h.engine.last_seq(), before.last_seq() + 1);
}

#[test]
fn replay_determinism_with_cascade() {
	let mut live = market();
	let (mut inputs, _) = cascade(&live);
	inputs.extend([
		Input::RunTriggeredStop,
		Input::RunTriggeredStop,
		Input::RunTriggeredStop,
		Input::RunTriggeredStop,
	]);
	let mut replay = market();
	let mut restored = market();
	for (i, input) in inputs.iter().enumerate() {
		let outputs = live.apply(input.clone());
		assert_eq!(replay.apply(input.clone()), outputs, "record {i}");
		// A snapshot taken anywhere in the cascade, queue included, resumes the same way.
		restored.engine = Engine::decode(&mut &restored.engine.encode()[..]).unwrap();
		assert_eq!(restored.apply(input.clone()), outputs, "record {i}");
		assert_eq!(live.engine.state_hash(), replay.engine.state_hash());
		assert_eq!(live.engine.state_hash(), restored.engine.state_hash());
	}
	assert!(!live.engine.has_triggered());
	assert_eq!(live.engine.open_orders().count(), 2);
}
