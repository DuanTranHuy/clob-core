//! `Message::Amend`: shrinking an order in place, sending it through the match loop again, and
//! what happens to the funds that came with it. `clob-ledger-core/src/fused/tests/amend.rs`
//! covers what the ledger checks.

use super::*;
use crate::{
	base_units, input::EngineMode, quote_units, BalanceError, CancelReason, Fill, OrderId,
	RejectReason, MAX_FILLS_PER_ORDER,
};

/// Market 0 (reference 50, band 10%); accounts 1 to 3 hold plenty of both assets.
fn funded() -> Harness {
	let mut h = Harness::listed();
	for n in [1, 2, 3] {
		h.deposit(acct(n), QUOTE, 10_000_000);
		h.deposit(acct(n), BASE, 10_000_000);
	}
	h
}

/// An amend of the order `account` placed with `order_nonce`.
fn amend(
	account: AccountId,
	order_nonce: u64,
	price_ticks: u64,
	qty_lots: u64,
	nonce: u64,
) -> Amend {
	Amend {
		account,
		market: 0,
		order_nonce,
		price_ticks,
		qty_lots,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	}
}

/// Places `order`, which must be accepted, and returns its id.
fn placed(h: &mut Harness, order: PlaceOrder) -> OrderId {
	match h.place(order).first() {
		Some(Output::OrderAccepted { order_id, .. }) => *order_id,
		other => panic!("not accepted: {other:?}"),
	}
}

fn fills(outputs: &[Output]) -> Vec<Fill> {
	outputs
		.iter()
		.filter_map(|o| match o {
			Output::Fill(fill) => Some(fill.clone()),
			_ => None,
		})
		.collect()
}

fn makers(outputs: &[Output]) -> Vec<(OrderId, u64)> {
	fills(outputs)
		.iter()
		.map(|fill| (fill.maker_order, fill.qty_lots))
		.collect()
}

fn reject_reason(outputs: &[Output]) -> Option<RejectReason> {
	match outputs {
		[Output::AmendRejected { reason, .. }] => Some(*reason),
		_ => None,
	}
}

fn quote(price_ticks: u64, lots: u64) -> u128 {
	quote_units(&config(), price_ticks, lots).expect("fits")
}

fn base(lots: u64) -> u128 {
	base_units(&config(), lots).expect("fits")
}

/// `(price, remaining)` of open order `id`.
fn resting(h: &Harness, id: OrderId) -> Option<(u64, u64)> {
	h.matcher
		.order(id)
		.map(|order| (order.price_ticks, order.remaining_lots))
}

#[test]
fn reduce_qty_same_price_keeps_priority() {
	let mut h = funded();
	let first = placed(&mut h, limit(acct(1), Side::Sell, 50, 5, 1));
	let second = placed(&mut h, limit(acct(2), Side::Sell, 50, 5, 1));

	let outputs = h.amend(amend(acct(1), 1, 50, 3, 2));

	assert_eq!(
		outputs,
		vec![Output::Amended {
			order_id: first,
			account: acct(1),
			market: 0,
			price_ticks: 50,
			qty_lots: 3,
			kept_priority: true,
		}]
	);
	assert_eq!(resting(&h, first), Some((50, 3)));
	// The later order at the same price still fills after it.
	let taken = h.place(limit(acct(3), Side::Buy, 50, 4, 1));
	assert_eq!(makers(&taken), vec![(first, 3), (second, 1)]);
}

#[test]
fn reduce_releases_lock_exactly() {
	let mut h = funded();
	let buy = placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));
	let sell = placed(&mut h, limit(acct(1), Side::Sell, 52, 5, 2));
	let quote_before = h.balance(acct(1), QUOTE);
	let base_before = h.balance(acct(1), BASE);
	assert_eq!(quote_before.locked, quote(48, 5));
	assert_eq!(base_before.locked, base(5));

	h.amend(amend(acct(1), 1, 48, 2, 3));
	h.amend(amend(acct(1), 2, 52, 1, 4));

	let quote_after = h.balance(acct(1), QUOTE);
	assert_eq!(quote_after.locked, quote(48, 2));
	assert_eq!(
		quote_after.available,
		quote_before.available + quote(48, 5) - quote(48, 2)
	);
	let base_after = h.balance(acct(1), BASE);
	assert_eq!(base_after.locked, base(1));
	assert_eq!(base_after.available, base_before.available + base(4));
	assert_eq!(resting(&h, buy), Some((48, 2)));
	assert_eq!(resting(&h, sell), Some((52, 1)));
}

#[test]
fn increase_qty_loses_priority() {
	let mut h = funded();
	let first = placed(&mut h, limit(acct(1), Side::Sell, 50, 2, 1));
	let second = placed(&mut h, limit(acct(2), Side::Sell, 50, 2, 1));

	let outputs = h.amend(amend(acct(1), 1, 50, 4, 2));

	assert_eq!(
		outputs,
		vec![
			Output::Amended {
				order_id: first,
				account: acct(1),
				market: 0,
				price_ticks: 50,
				qty_lots: 4,
				kept_priority: false,
			},
			Output::OrderRested {
				order_id: first,
				remaining_lots: 4,
			},
		]
	);
	assert_eq!(resting(&h, first), Some((50, 4)));
	assert_eq!(h.balance(acct(1), BASE).locked, base(4));
	// It kept its id but went behind the order that was placed after it.
	let taken = h.place(limit(acct(3), Side::Buy, 50, 3, 1));
	assert_eq!(makers(&taken), vec![(second, 2), (first, 1)]);
}

#[test]
fn same_price_and_quantity_requeues() {
	let mut h = funded();
	let first = placed(&mut h, limit(acct(1), Side::Sell, 50, 2, 1));
	let second = placed(&mut h, limit(acct(2), Side::Sell, 50, 2, 1));

	let outputs = h.amend(amend(acct(1), 1, 50, 2, 2));

	assert!(matches!(
		outputs.first(),
		Some(Output::Amended {
			kept_priority: false,
			..
		})
	));
	let taken = h.place(limit(acct(3), Side::Buy, 50, 3, 1));
	assert_eq!(makers(&taken), vec![(second, 2), (first, 1)]);
}

#[test]
fn price_change_moves_to_back_and_may_match() {
	let mut h = funded();
	let ask = placed(&mut h, limit(acct(2), Side::Sell, 52, 2, 1));
	let moved = placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));
	let later = placed(&mut h, limit(acct(3), Side::Buy, 51, 1, 1));
	assert!(moved < later);

	// To a level that does not cross: it rests behind the order already there.
	let outputs = h.amend(amend(acct(1), 1, 51, 5, 2));
	assert_eq!(
		outputs,
		vec![
			Output::Amended {
				order_id: moved,
				account: acct(1),
				market: 0,
				price_ticks: 51,
				qty_lots: 5,
				kept_priority: false,
			},
			Output::OrderRested {
				order_id: moved,
				remaining_lots: 5,
			},
		]
	);
	assert_eq!(h.balance(acct(1), QUOTE).locked, quote(51, 5));
	let taken = h.place(market(acct(2), Side::Sell, 1, 2));
	assert_eq!(makers(&taken), vec![(later, 1)]);

	// Across the spread: it trades as the taker at the maker's price, and the rest rests.
	let outputs = h.amend(amend(acct(1), 1, 53, 5, 3));
	let traded = fills(&outputs);
	assert_eq!(traded.len(), 1);
	assert_eq!((traded[0].maker_order, traded[0].taker_order), (ask, moved));
	assert_eq!((traded[0].maker, traded[0].taker), (acct(2), acct(1)));
	assert_eq!((traded[0].price_ticks, traded[0].qty_lots), (52, 2));
	assert_eq!(traded[0].taker_side, Side::Buy);
	assert!(matches!(
		outputs.first(),
		Some(Output::Amended {
			price_ticks: 53,
			qty_lots: 5,
			kept_priority: false,
			..
		})
	));
	assert_eq!(
		outputs.last(),
		Some(&Output::OrderRested {
			order_id: moved,
			remaining_lots: 3,
		})
	);
	assert_eq!(resting(&h, moved), Some((53, 3)));
	assert_eq!(h.matcher.order(ask), None);
	assert_eq!(h.balance(acct(1), QUOTE).locked, quote(53, 3));
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 1);
}

#[test]
fn amend_that_fills_whole_leaves_no_order() {
	let mut h = funded();
	placed(&mut h, limit(acct(2), Side::Sell, 52, 5, 1));
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));

	let outputs = h.amend(amend(acct(1), 1, 52, 3, 2));

	assert_eq!(outputs.len(), 2);
	assert_eq!(makers(&outputs).len(), 1);
	assert_eq!(h.matcher.order(id), None);
	assert_eq!(h.balance(acct(1), QUOTE).locked, 0);
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 0);
	// Nothing is left to amend or cancel under the original nonce.
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, 52, 1, 3))),
		Some(RejectReason::UnknownOrder)
	);
}

#[test]
fn amend_post_only_that_would_cross_rejects_unchanged() {
	let mut h = funded();
	placed(&mut h, limit(acct(2), Side::Sell, 52, 1, 1));
	let post_only = PlaceOrder {
		tif: TimeInForce::PostOnly,
		..limit(acct(1), Side::Buy, 48, 2, 1)
	};
	let id = placed(&mut h, post_only);
	let balance = h.balance(acct(1), QUOTE);

	let outputs = h.amend(amend(acct(1), 1, 52, 2, 2));

	assert_eq!(
		outputs,
		vec![Output::AmendRejected {
			account: acct(1),
			market: 0,
			order_nonce: 1,
			nonce: 2,
			reason: RejectReason::WouldCross,
		}]
	);
	assert_eq!(resting(&h, id), Some((48, 2)));
	assert_eq!(h.balance(acct(1), QUOTE), balance);
	assert_eq!(h.matcher.open_orders().count(), 2);

	// It stays post-only after an amend that does not cross.
	assert!(matches!(
		h.amend(amend(acct(1), 1, 51, 2, 3)).first(),
		Some(Output::Amended { .. })
	));
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, 52, 2, 4))),
		Some(RejectReason::WouldCross)
	);
	assert_eq!(resting(&h, id), Some((51, 2)));
}

#[test]
fn amend_respects_band() {
	let mut h = funded();
	let buy = placed(&mut h, limit(acct(1), Side::Buy, 50, 1, 1));
	let sell = placed(&mut h, limit(acct(2), Side::Sell, 51, 1, 1));
	let before = h.balance(acct(1), QUOTE);

	// Reference 50, band 10%: a buy may go up to 55, a sell down to 45.
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, 56, 1, 2))),
		Some(RejectReason::PriceOutOfBand)
	);
	assert_eq!(
		reject_reason(&h.amend(amend(acct(2), 1, 44, 1, 2))),
		Some(RejectReason::PriceOutOfBand)
	);
	assert_eq!(resting(&h, buy), Some((50, 1)));
	assert_eq!(resting(&h, sell), Some((51, 1)));
	assert_eq!(h.balance(acct(1), QUOTE), before);

	// Away from the market there is no bound.
	assert!(reject_reason(&h.amend(amend(acct(1), 1, 30, 1, 3))).is_none());
	assert!(reject_reason(&h.amend(amend(acct(2), 1, 70, 1, 3))).is_none());
	assert_eq!(resting(&h, buy), Some((30, 1)));
	assert_eq!(resting(&h, sell), Some((70, 1)));
}

#[test]
fn amend_unknown_or_foreign_order_rejects_unknown_order() {
	let mut h = funded();
	let other = MarketConfig {
		base: AssetKind::Asset(2),
		..config()
	};
	h.apply(market_created(1, other));
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 1));

	// No order was placed with nonce 9.
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 9, 48, 1, 2))),
		Some(RejectReason::UnknownOrder)
	);
	// Account 2 cannot name account 1's order.
	assert_eq!(
		reject_reason(&h.amend(amend(acct(2), 1, 48, 1, 2))),
		Some(RejectReason::UnknownOrder)
	);
	// The order is in market 0, not market 1.
	let other_market = Amend {
		market: 1,
		..amend(acct(1), 1, 48, 1, 3)
	};
	assert_eq!(
		reject_reason(&h.amend(other_market)),
		Some(RejectReason::UnknownOrder)
	);
	assert_eq!(resting(&h, id), Some((48, 2)));
}

#[test]
fn amend_filled_order_rejects_unknown_order() {
	let mut h = funded();
	placed(&mut h, limit(acct(1), Side::Buy, 50, 2, 1));
	h.place(market(acct(2), Side::Sell, 2, 1));
	assert_eq!(h.matcher.open_orders().count(), 0);
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, 50, 1, 2))),
		Some(RejectReason::UnknownOrder)
	);

	// A cancelled order is gone too.
	placed(&mut h, limit(acct(1), Side::Buy, 50, 2, 3));
	h.cancel(cancel_order(acct(1), 0, CancelTarget::Nonce(3)));
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 3, 50, 1, 4))),
		Some(RejectReason::UnknownOrder)
	);
}

#[test]
fn amend_rejects_zero_price_or_quantity() {
	let mut h = funded();
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 1));
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, 48, 0, 2))),
		Some(RejectReason::InvalidOrder)
	);
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 1, 0, 2, 3))),
		Some(RejectReason::InvalidOrder)
	);
	// The target is looked up first.
	assert_eq!(
		reject_reason(&h.amend(amend(acct(1), 9, 0, 0, 4))),
		Some(RejectReason::UnknownOrder)
	);
	assert_eq!(resting(&h, id), Some((48, 2)));
}

#[test]
fn amend_stp_cancels_own_maker() {
	let mut h = funded();
	let own_ask = placed(&mut h, limit(acct(1), Side::Sell, 52, 1, 1));
	let bid = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 2));

	let outputs = h.amend(amend(acct(1), 2, 52, 2, 3));

	assert_eq!(
		outputs,
		vec![
			Output::Amended {
				order_id: bid,
				account: acct(1),
				market: 0,
				price_ticks: 52,
				qty_lots: 2,
				kept_priority: false,
			},
			Output::OrderCancelled {
				order_id: own_ask,
				account: acct(1),
				market: 0,
				remaining_lots: 1,
				reason: CancelReason::SelfTrade,
			},
			Output::OrderRested {
				order_id: bid,
				remaining_lots: 2,
			},
		]
	);
	assert_eq!(resting(&h, bid), Some((52, 2)));
	assert_eq!(h.balance(acct(1), BASE).locked, 0);
	assert_eq!(h.balance(acct(1), QUOTE).locked, quote(52, 2));
	// No trade happened, so the reference price did not move.
	assert_eq!(
		h.matcher.market(0).expect("listed").reference_price_ticks,
		50
	);
}

#[test]
fn cancel_by_original_nonce_after_amend() {
	let mut h = funded();
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 1));
	h.amend(amend(acct(1), 1, 49, 3, 2));
	// A second amend still names the order by the nonce it was placed with.
	assert!(reject_reason(&h.amend(amend(acct(1), 1, 47, 3, 3))).is_none());
	assert_eq!(resting(&h, id), Some((47, 3)));
	assert_eq!(h.matcher.order(id).map(|order| order.nonce), Some(1));

	let cancel = |target| cancel_order(acct(1), 0, target);
	// The amends' own nonces name nothing.
	assert!(matches!(
		h.cancel(cancel(CancelTarget::Nonce(2))).outputs.as_slice(),
		[Output::CancelRejected { .. }]
	));
	assert_eq!(
		h.cancel(cancel(CancelTarget::Nonce(1))).outputs,
		vec![Output::OrderCancelled {
			order_id: id,
			account: acct(1),
			market: 0,
			remaining_lots: 3,
			reason: CancelReason::User,
		}]
	);
	assert_eq!(h.balance(acct(1), QUOTE).locked, 0);

	// By id works as well.
	let other = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 4));
	h.amend(amend(acct(1), 4, 49, 2, 5));
	assert!(matches!(
		h.cancel(cancel(CancelTarget::Id(other))).outputs.as_slice(),
		[Output::OrderCancelled { .. }]
	));
	assert_eq!(h.matcher.open_orders().count(), 0);
}

#[test]
fn amend_keeps_its_slot_at_the_cap() {
	let mut h = funded();
	h.apply(MatcherInput::MarketUpdated {
		id: 0,
		config: MarketConfig {
			max_open_orders: 1,
			..config()
		},
	});
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 1));
	assert!(reject_reason(&h.amend(amend(acct(1), 1, 49, 3, 2))).is_none());
	assert_eq!(resting(&h, id), Some((49, 3)));
	assert_eq!(h.matcher.open_order_count(&acct(1), 0), 1);
}

#[test]
fn amend_at_the_fill_limit_cancels_the_rest() {
	let mut h = funded();
	h.apply(MatcherInput::MarketUpdated {
		id: 0,
		config: MarketConfig {
			max_open_orders: 2_000,
			..config()
		},
	});
	let asks = MAX_FILLS_PER_ORDER as u64 + 1;
	for nonce in 1..=asks {
		h.place(limit(acct(2), Side::Sell, 50, 1, nonce));
	}
	let id = placed(&mut h, limit(acct(1), Side::Buy, 45, asks + 5, 1));

	let outputs = h.amend(amend(acct(1), 1, 50, asks + 5, 2));

	assert_eq!(fills(&outputs).len(), MAX_FILLS_PER_ORDER);
	assert_eq!(
		outputs.last(),
		Some(&Output::OrderCancelled {
			order_id: id,
			account: acct(1),
			market: 0,
			remaining_lots: 6,
			reason: CancelReason::FillLimit,
		})
	);
	assert_eq!(h.matcher.order(id), None);
	assert_eq!(h.balance(acct(1), QUOTE).locked, 0);
}

#[test]
fn amend_sweeps_the_unused_asset_back() {
	let mut h = funded();
	placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 1));
	placed(&mut h, limit(acct(2), Side::Sell, 52, 2, 1));

	// The buy needs only the difference in quote; the base comes back untouched.
	let applied = h.send_amend(amend(acct(1), 1, 49, 3, 2), base(3), quote(49, 3));
	assert_eq!(reject_reason(&applied.outputs), None);
	assert_eq!(
		applied.returns,
		[
			credit(acct(1), QUOTE, quote(48, 2)),
			credit(acct(1), BASE, base(3)),
		]
	);
	// The sell needs only base, and at the same size not even that.
	let applied = h.send_amend(amend(acct(2), 1, 53, 2, 2), base(2), quote(53, 2));
	assert_eq!(reject_reason(&applied.outputs), None);
	assert_eq!(
		applied.returns,
		[
			credit(acct(2), QUOTE, quote(53, 2)),
			credit(acct(2), BASE, base(2)),
		]
	);
	// A smaller order needs nothing, and what it frees joins the refund in one credit.
	let applied = h.send_amend(amend(acct(1), 1, 49, 1, 3), base(1), quote(49, 1));
	assert_eq!(reject_reason(&applied.outputs), None);
	assert_eq!(
		applied.returns,
		[
			credit(acct(1), QUOTE, quote(49, 3)),
			credit(acct(1), BASE, base(1)),
		]
	);
}

#[test]
fn rejected_amend_refunds_everything() {
	let mut h = funded();
	let post_only = PlaceOrder {
		tif: TimeInForce::PostOnly,
		..limit(acct(1), Side::Buy, 48, 2, 1)
	};
	let id = placed(&mut h, post_only);
	placed(&mut h, limit(acct(2), Side::Sell, 52, 1, 1));
	let ok = amend(acct(1), 1, 49, 3, 2);
	let check = |h: &Harness, amend: Amend, funds: (u128, u128), reason| {
		let mut h = h.clone();
		let before = h.balances();
		let applied = h.send_amend(amend, funds.0, funds.1);
		assert_eq!(
			applied.outputs,
			[Output::AmendRejected {
				account: acct(1),
				market: 0,
				order_nonce: amend.order_nonce,
				nonce: amend.nonce,
				reason,
			}]
		);
		// No leg closes, and an asset that did not come does not go back.
		let refunds: Vec<_> = [(QUOTE, funds.1), (BASE, funds.0)]
			.into_iter()
			.filter(|(_, amount)| *amount > 0)
			.map(|(asset, amount)| credit(acct(1), asset, amount))
			.collect();
		assert_eq!(applied.returns, refunds, "{amend:?}");
		assert_eq!(h.balances(), before, "{amend:?}");
		assert_eq!(resting(&h, id), Some((48, 2)), "{amend:?}");
	};
	let funds = (300, 1_470);
	for (amend, reason) in [
		(
			Amend {
				order_nonce: 9,
				..ok
			},
			RejectReason::UnknownOrder,
		),
		(Amend { qty_lots: 0, ..ok }, RejectReason::InvalidOrder),
		(
			Amend {
				price_ticks: 56,
				..ok
			},
			RejectReason::PriceOutOfBand,
		),
		(
			Amend {
				price_ticks: 52,
				..ok
			},
			RejectReason::WouldCross,
		),
	] {
		check(&h, amend, funds, reason);
	}
	// The order holds 960 quote and needs 1_470, so 510 must come with the amend.
	check(&h, ok, (300, 509), RejectReason::InsufficientBalance);
	check(&h, ok, (300, 0), RejectReason::InsufficientBalance);
	let applied = h.clone().send_amend(ok, 0, 510);
	assert_eq!(reject_reason(&applied.outputs), None);
	assert_eq!(applied.returns, []);

	// The ledger checked these too, but they may have changed in between.
	let mut other = h.clone();
	other.matcher.fee_account = None;
	check(&other, ok, funds, RejectReason::FeeAccountUnset);
	other.apply(MatcherInput::MarketUpdated {
		id: 0,
		config: MarketConfig {
			enabled: false,
			..config()
		},
	});
	check(&other, ok, funds, RejectReason::MarketDisabled);
	other.apply(MatcherInput::ModeChanged {
		mode: EngineMode::Draining,
	});
	check(&other, ok, funds, RejectReason::NotActive);
}

/// The harness checks after every record that the open legs are the resting orders; this pins
/// what the matcher reports.
#[test]
fn an_amend_closes_a_leg_only_when_an_order_is_gone() {
	let legs = |applied: &Applied| -> Vec<Return> {
		let closed = |returned: &&Return| matches!(returned, Return::Closed { .. });
		applied.returns.iter().filter(closed).copied().collect()
	};
	let mut h = funded();
	placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));
	// In place, and off the book and back on it.
	for (price, qty, nonce) in [(48, 4, 2), (49, 4, 3)] {
		let applied = h.send_amend(amend(acct(1), 1, price, qty, nonce), 0, quote(price, qty));
		assert_eq!(legs(&applied), []);
	}
	// Half filled it rests again, so only the maker's leg closes.
	placed(&mut h, limit(acct(2), Side::Sell, 52, 2, 1));
	let applied = h.send_amend(amend(acct(1), 1, 52, 4, 4), 0, quote(52, 4));
	assert_eq!(legs(&applied), [closed(acct(2), 1)]);
	// Its own order in the way is cancelled, and it rests again.
	placed(&mut h, limit(acct(1), Side::Sell, 54, 1, 5));
	let applied = h.send_amend(amend(acct(1), 1, 54, 2, 6), 0, quote(54, 2));
	assert_eq!(legs(&applied), [closed(acct(1), 1)]);
	// Filled whole it is gone too.
	placed(&mut h, limit(acct(3), Side::Sell, 55, 2, 1));
	let applied = h.send_amend(amend(acct(1), 1, 55, 2, 7), 0, quote(55, 2));
	assert_eq!(legs(&applied), [closed(acct(1), 1), closed(acct(3), 1)]);
	assert_eq!(h.matcher.open_orders().count(), 0);
}

/// The message names no asset, so without the market nobody could say what to refund.
#[test]
fn an_amend_in_an_unlisted_market_is_an_error() {
	let mut h = funded();
	let amend = Amend {
		market: 7,
		..amend(acct(1), 1, 48, 1, 2)
	};
	let input = message(
		h.next_seq(),
		Message::Amend {
			amend,
			base: 1,
			quote: 1,
		},
	);
	assert_eq!(h.try_apply(input), Err(MatcherError::UnknownMarket(7)));
}

/// `try_apply` checks that an error changes nothing, so neither asset may stay behind when the
/// other does not fit.
#[test]
fn an_amend_attaches_both_assets_or_neither() {
	let mut h = funded();
	placed(&mut h, limit(acct(1), Side::Buy, 48, 1, 1));
	placed(&mut h, limit(acct(1), Side::Sell, 52, 1, 2));
	for (base, quote) in [(1, u128::MAX), (u128::MAX, 1)] {
		let amend = amend(acct(1), 1, 49, 1, 3);
		let input = message(h.next_seq(), Message::Amend { amend, base, quote });
		assert_eq!(
			h.try_apply(input),
			Err(MatcherError::Balance(BalanceError::Overflow))
		);
	}
}
