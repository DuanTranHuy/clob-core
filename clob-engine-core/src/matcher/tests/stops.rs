//! Stop orders: placement checks, what they lock, and the cap. Cancelling is in
//! `stops_cancel`; a disabled market is in `stops_lifecycle`. What the ledger checks is in
//! `clob-ledger-core/src/fused/tests/stops.rs`.

use super::*;
use crate::{base_units, input::EngineMode, quote_units, OrderId, RejectReason, Stop, StopKind};

/// A stop on market 0.
pub(super) fn stop(
	account: AccountId,
	side: Side,
	kind: StopKind,
	trigger_ticks: u64,
	price_ticks: u64,
	qty_lots: u64,
	nonce: u64,
) -> PlaceStop {
	PlaceStop {
		account,
		market: 0,
		side,
		kind,
		trigger_ticks,
		price_ticks,
		qty_lots,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	}
}

/// Places `stop` and returns its id. Panics unless it was placed.
pub(super) fn placed(h: &mut Harness, stop: PlaceStop) -> OrderId {
	let id = h.next_seq();
	let outputs = h.place_stop(stop);
	assert!(
		matches!(outputs.as_slice(), [Output::StopPlaced { stop }] if stop.id == id),
		"{outputs:?}"
	);
	id
}

pub(super) fn open_stop_ids(h: &Harness) -> Vec<OrderId> {
	h.matcher.open_stops().map(|stop| stop.id).collect()
}

fn update(h: &mut Harness, config: MarketConfig) {
	h.apply(MatcherInput::MarketUpdated { id: 0, config });
}

/// Sends `stop` with `funds` and checks that it is refused for `reason`, that everything it
/// brought goes back, and that its leg closes.
fn assert_refused(h: &mut Harness, stop: PlaceStop, funds: Funds, reason: RejectReason) {
	let before = (h.balances(), open_stop_ids(h));
	let applied = h.send_stop(stop, funds);
	assert_eq!(
		applied.outputs,
		[Output::OrderRejected {
			account: stop.account,
			nonce: stop.nonce,
			reason,
		}],
		"{stop:?}"
	);
	let refund = (funds.amount > 0).then(|| credit(stop.account, funds.asset, funds.amount));
	let mut returns = Vec::from_iter(refund);
	returns.push(Return::Closed {
		account: stop.account,
		market: stop.market,
		legs: 1,
	});
	assert_eq!(applied.returns, returns, "{stop:?}");
	assert_eq!((h.balances(), open_stop_ids(h)), before, "{stop:?}");
}

#[test]
fn stop_limit_buy_locks_quote_at_limit() {
	let mut h = funded();
	let id = h.next_seq();
	let lock = quote_units(&config(), 56, 2).unwrap();
	let buy = stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 2, 7);
	let applied = h.send_stop(buy, quote(lock));
	let expected = Stop {
		id,
		account: acct(1),
		market: 0,
		side: Side::Buy,
		kind: StopKind::Limit,
		trigger_ticks: 55,
		price_ticks: 56,
		qty_lots: 2,
		nonce: 7,
		locked: lock,
	};
	assert_eq!(applied.outputs, [Output::StopPlaced { stop: expected }]);
	// Its leg stays open and its funds stay here.
	assert_eq!(applied.returns, []);
	assert_eq!(h.matcher.stop(id), Some(&expected));
	assert_eq!(
		h.balance(acct(1), QUOTE),
		Balance {
			available: 100_000 - lock,
			locked: lock
		}
	);
	assert_eq!(h.held(acct(1), BASE), 0);
	// A pending stop is not an order and not on the book.
	assert_eq!(h.matcher.open_orders().count(), 0);
	assert!(h.matcher.market(0).unwrap().book.is_empty());
	assert_eq!(open_stop_ids(&h), [id]);
}

#[test]
fn stop_market_buy_locks_at_band_max_of_trigger() {
	let mut h = funded();
	let max_buy = config().band_bounds(60).0.unwrap();
	assert_eq!(max_buy, 66);
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Market, 60, 0, 3, 1),
	);
	let lock = quote_units(&config(), max_buy, 3).unwrap();
	assert_eq!(h.matcher.stop(id).unwrap().locked, lock);
	assert_eq!(h.matcher.stop(id).unwrap().price_ticks, 0);
	assert_eq!(h.held(acct(1), QUOTE), lock);
}

#[test]
fn stop_market_buy_without_band_rejects_invalid() {
	let mut h = funded();
	update(
		&mut h,
		MarketConfig {
			band_up_bps: 0,
			..config()
		},
	);
	let buy = stop(acct(1), Side::Buy, StopKind::Market, 60, 0, 1, 1);
	assert_refused(&mut h, buy, quote(660), RejectReason::InvalidOrder);
	// A stop-limit buy and a stop-market sell need no upper band.
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 60, 61, 1, 2),
	);
	placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 40, 0, 1, 3),
	);
}

#[test]
fn stop_market_sell_without_band_rejects_invalid() {
	let mut h = funded();
	update(
		&mut h,
		MarketConfig {
			band_down_bps: 0,
			..config()
		},
	);
	// Without a lower band nothing bounds the price it would sell down to when it runs.
	let sell = stop(acct(1), Side::Sell, StopKind::Market, 40, 0, 1, 1);
	assert_refused(&mut h, sell, base(100), RejectReason::InvalidOrder);
	// A stop-limit sell and a stop-market buy need no lower band.
	placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Limit, 40, 39, 1, 2),
	);
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Market, 60, 0, 1, 3),
	);
}

#[test]
fn stop_sell_locks_base() {
	let mut h = funded();
	let limit_id = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Limit, 45, 44, 2, 1),
	);
	let market_id = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 3, 2),
	);
	assert_eq!(
		h.matcher.stop(limit_id).unwrap().locked,
		base_units(&config(), 2).unwrap()
	);
	assert_eq!(
		h.matcher.stop(market_id).unwrap().locked,
		base_units(&config(), 3).unwrap()
	);
	assert_eq!(h.held(acct(1), BASE), base_units(&config(), 5).unwrap());
	assert_eq!(h.held(acct(1), QUOTE), 0);
}

#[test]
fn stop_that_would_trigger_now_rejects() {
	let mut h = funded();
	assert_eq!(h.matcher.market(0).unwrap().reference_price_ticks, 50);
	for (already, funds) in [
		(
			stop(acct(1), Side::Buy, StopKind::Limit, 50, 51, 1, 1),
			quote(510),
		),
		(
			stop(acct(1), Side::Buy, StopKind::Market, 49, 0, 1, 2),
			quote(530),
		),
		(
			stop(acct(1), Side::Sell, StopKind::Limit, 50, 49, 1, 3),
			base(100),
		),
		(
			stop(acct(1), Side::Sell, StopKind::Market, 51, 0, 1, 4),
			base(100),
		),
	] {
		assert_refused(&mut h, already, funds, RejectReason::StopWouldTrigger);
	}
	// One tick past the reference is pending.
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 51, 51, 1, 5),
	);
	placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Limit, 49, 49, 1, 6),
	);
}

#[test]
fn stop_shape_is_checked() {
	let mut h = funded();
	for malformed in [
		// No quantity, no trigger, a stop-limit without a price, a stop-market with one.
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 0, 1),
		stop(acct(1), Side::Buy, StopKind::Limit, 0, 56, 1, 2),
		stop(acct(1), Side::Sell, StopKind::Limit, 45, 0, 1, 3),
		stop(acct(1), Side::Sell, StopKind::Market, 45, 44, 1, 4),
	] {
		assert_refused(&mut h, malformed, quote(560), RejectReason::InvalidOrder);
	}
}

fn base(amount: u128) -> Funds {
	Funds {
		asset: BASE,
		amount,
	}
}

/// Each step breaks one more rule that is checked before all the ones broken so far, so each
/// answer shows that its check runs first. The ledger ran some of them too, but a market or
/// the mode may have changed in between.
#[test]
fn checks_run_in_the_order_of_the_engine() {
	let mut h = funded();
	// One lot at 56 ticks locks 560 quote. Short funds and the wrong asset do not pay for it.
	let mut buy = stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 1);
	for funds in [quote(559), quote(0), base(560)] {
		assert_refused(&mut h, buy, funds, RejectReason::InsufficientBalance);
	}
	(buy.price_ticks, buy.qty_lots) = (u64::MAX, u64::MAX);
	assert_refused(&mut h, buy, quote(5), RejectReason::Overflow);
	h.place(limit(acct(1), Side::Buy, 45, 1, 9));
	let mut rules = MarketConfig {
		max_open_orders: 1,
		..config()
	};
	update(&mut h, rules);
	assert_refused(&mut h, buy, quote(5), RejectReason::TooManyOpenOrders);
	buy.trigger_ticks = 50;
	assert_refused(&mut h, buy, quote(5), RejectReason::StopWouldTrigger);
	buy.qty_lots = 0;
	assert_refused(&mut h, buy, quote(5), RejectReason::InvalidOrder);
	h.matcher.fee_account = None;
	assert_refused(&mut h, buy, quote(5), RejectReason::FeeAccountUnset);
	rules.enabled = false;
	update(&mut h, rules);
	assert_refused(&mut h, buy, quote(5), RejectReason::MarketDisabled);
	// Unlike an amend, a stop names the asset of its funds, so it can be refunded.
	buy.market = 9;
	assert_refused(&mut h, buy, quote(5), RejectReason::UnknownMarket);
	h.apply(MatcherInput::ModeChanged {
		mode: EngineMode::Draining,
	});
	assert_refused(&mut h, buy, quote(5), RejectReason::NotActive);
}

/// More than the lock may come with a stop. The rest goes back at once.
#[test]
fn a_stop_sweeps_what_it_does_not_lock() {
	let mut h = funded();
	let buy = stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 1);
	let applied = h.send_stop(buy, quote(600));
	assert!(matches!(applied.outputs[..], [Output::StopPlaced { .. }]));
	assert_eq!(applied.returns, [credit(acct(1), QUOTE, 40)]);
	assert_eq!(h.held(acct(1), QUOTE), 560);
}

#[test]
fn stop_and_order_share_ids() {
	let mut h = funded();
	let order_id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 45, 1, 1));
	let stop_id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2),
	);
	assert_eq!(stop_id, order_id + 1);
	assert!(h.matcher.order(stop_id).is_none() && h.matcher.stop(order_id).is_none());
}

#[test]
fn stop_counts_toward_cap() {
	let mut h = funded();
	update(
		&mut h,
		MarketConfig {
			max_open_orders: 2,
			..config()
		},
	);
	h.place(limit(acct(1), Side::Buy, 45, 1, 1));
	let stop_id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2),
	);
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 2);
	let sell = stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 1, 3);
	assert_refused(&mut h, sell, base(100), RejectReason::TooManyOpenOrders);
	// A pending stop also takes a slot from resting orders.
	let before = h.balances();
	let outputs = h.place(limit(acct(1), Side::Buy, 46, 1, 4));
	assert!(matches!(
		outputs[..],
		[Output::OrderRejected {
			reason: RejectReason::TooManyOpenOrders,
			..
		}]
	));
	assert_eq!(h.balances(), before);
	// Another account has its own count, and a cancelled stop frees the slot.
	assert_eq!(h.matcher.open_order_count(&acct(2), 0), 0);
	h.cancel(cancel_order(acct(1), 0, CancelTarget::Id(stop_id)));
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 1);
	placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 1, 5),
	);
}

#[test]
fn amend_does_not_find_a_stop() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 2, 1),
	);
	let before = *h.matcher.stop(id).unwrap();
	let outputs = h.amend(Amend {
		account: acct(1),
		market: 0,
		order_nonce: 1,
		price_ticks: 54,
		qty_lots: 1,
		nonce: 2,
		expiry: u64::MAX,
		signer: Signer::Account,
	});
	assert!(matches!(
		outputs.as_slice(),
		[Output::AmendRejected {
			reason: RejectReason::UnknownOrder,
			..
		}]
	));
	assert_eq!(h.matcher.stop(id), Some(&before));
}

#[test]
fn pending_stops_do_not_trade() {
	let mut h = funded();
	let id = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 51, 52, 1, 1),
	);
	let outputs = h.place(limit(acct(2), Side::Sell, 45, 1, 1));
	assert!(
		matches!(
			outputs.as_slice(),
			[Output::OrderAccepted { .. }, Output::OrderRested { .. }]
		),
		"{outputs:?}"
	);
	assert!(h.matcher.stop(id).is_some());
}

/// Accounts 2 and 3 can trade next at 49, 50, 51, or 52, and account 1 has a stop on each side
/// of 50.
fn between_stops() -> Harness {
	let mut h = funded();
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 1),
	);
	placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 49, 0, 1, 2),
	);
	h
}

/// Running a triggered stop is not supported, so the record that reaches one is refused.
/// `try_apply` checks that this changes nothing, fills included.
#[test]
fn a_fill_that_reaches_a_trigger_is_unsupported() {
	for (price, reaches) in [(49, true), (50, false), (51, false), (52, true)] {
		for maker_side in [Side::Sell, Side::Buy] {
			let mut h = between_stops();
			h.place(limit(acct(2), maker_side, price, 1, 1));
			let taker = limit(acct(3), maker_side.opposite(), price, 1, 1);
			if reaches {
				let seq = h.next_seq();
				let place = Message::Place {
					order: taker,
					funds: h.funds_of(&taker),
				};
				let applied = h.try_apply(message(seq, place));
				assert_eq!(applied, Err(MatcherError::Unsupported(seq)), "{price}");
			} else {
				let outputs = h.place(taker);
				assert!(matches!(outputs[1], Output::Fill(_)), "{outputs:?}");
				assert_eq!(h.matcher.open_stops().count(), 2);
			}
		}
	}
}

/// Every fill counts, not only the last one, and an amend that trades counts too.
#[test]
fn a_fill_in_the_middle_or_of_an_amend_reaches_a_trigger() {
	let mut h = between_stops();
	h.place(limit(acct(2), Side::Sell, 49, 1, 1));
	h.place(limit(acct(2), Side::Sell, 50, 1, 2));
	let seq = h.next_seq();
	let taker = limit(acct(3), Side::Buy, 50, 2, 1);
	let place = Message::Place {
		order: taker,
		funds: h.funds_of(&taker),
	};
	assert_eq!(
		h.try_apply(message(seq, place)),
		Err(MatcherError::Unsupported(seq))
	);

	h.place(limit(acct(3), Side::Buy, 48, 1, 2));
	let seq = h.next_seq();
	let amend = Message::Amend {
		amend: Amend {
			account: acct(3),
			market: 0,
			order_nonce: 2,
			price_ticks: 49,
			qty_lots: 1,
			nonce: 3,
			expiry: u64::MAX,
			signer: Signer::Account,
		},
		base: 0,
		quote: 10,
	};
	assert_eq!(
		h.try_apply(message(seq, amend)),
		Err(MatcherError::Unsupported(seq))
	);
}

/// A trade in one market does not reach the stops of another.
#[test]
fn a_fill_reaches_only_stops_of_its_market() {
	let mut h = between_stops();
	h.apply(market_created(1, config()));
	let elsewhere = |account, side| PlaceOrder {
		market: 1,
		..limit(account, side, 52, 1, 1)
	};
	h.place(elsewhere(acct(2), Side::Sell));
	let outputs = h.place(elsewhere(acct(3), Side::Buy));
	assert!(matches!(outputs[1], Output::Fill(_)), "{outputs:?}");
	assert_eq!(h.matcher.open_stops().count(), 2);
}

#[test]
fn stops_are_part_of_the_state_hash() {
	let mut h = funded();
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
	);
	let mut without = h.matcher.clone();
	without.stops.clear();
	assert_ne!(without.state_hash(), h.matcher.state_hash());
}
