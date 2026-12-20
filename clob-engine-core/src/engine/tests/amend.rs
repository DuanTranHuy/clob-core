use super::*;
use crate::{
	base_units, quote_units, AgentId, Amend, ApproveAgent, CancelOrder, CancelReason, CancelTarget,
	Fill, OrderId, PlaceOrder, RejectReason, Signer, TimeInForce, MAX_FILLS_PER_ORDER,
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

/// An amend of the order `account` placed with `order_nonce`, signed by the wallet, that
/// never expires.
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

fn send(h: &mut Harness, amend: Amend) -> Vec<Output> {
	h.apply(Input::Amend(amend))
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
	h.engine
		.order(id)
		.map(|order| (order.price_ticks, order.remaining_lots))
}

#[test]
fn reduce_qty_same_price_keeps_priority() {
	let mut h = funded();
	let first = placed(&mut h, limit(acct(1), Side::Sell, 50, 5, 1));
	let second = placed(&mut h, limit(acct(2), Side::Sell, 50, 5, 1));

	let outputs = send(&mut h, amend(acct(1), 1, 50, 3, 2));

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
	let quote_before = h.engine.balance(&acct(1), QUOTE);
	let base_before = h.engine.balance(&acct(1), BASE);
	assert_eq!(quote_before.locked, quote(48, 5));
	assert_eq!(base_before.locked, base(5));

	send(&mut h, amend(acct(1), 1, 48, 2, 3));
	send(&mut h, amend(acct(1), 2, 52, 1, 4));

	let quote_after = h.engine.balance(&acct(1), QUOTE);
	assert_eq!(quote_after.locked, quote(48, 2));
	assert_eq!(
		quote_after.available,
		quote_before.available + quote(48, 5) - quote(48, 2)
	);
	let base_after = h.engine.balance(&acct(1), BASE);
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

	let outputs = send(&mut h, amend(acct(1), 1, 50, 4, 2));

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
	assert_eq!(h.engine.balance(&acct(1), BASE).locked, base(4));
	// It kept its id but went behind the order that was placed after it.
	let taken = h.place(limit(acct(3), Side::Buy, 50, 3, 1));
	assert_eq!(makers(&taken), vec![(second, 2), (first, 1)]);
}

#[test]
fn same_price_and_quantity_requeues() {
	let mut h = funded();
	let first = placed(&mut h, limit(acct(1), Side::Sell, 50, 2, 1));
	let second = placed(&mut h, limit(acct(2), Side::Sell, 50, 2, 1));

	let outputs = send(&mut h, amend(acct(1), 1, 50, 2, 2));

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
	let outputs = send(&mut h, amend(acct(1), 1, 51, 5, 2));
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
	assert_eq!(h.engine.balance(&acct(1), QUOTE).locked, quote(51, 5));
	let taken = h.place(market(acct(2), Side::Sell, 1, 2));
	assert_eq!(makers(&taken), vec![(later, 1)]);

	// Across the spread: it trades as the taker at the maker's price, and the rest rests.
	let outputs = send(&mut h, amend(acct(1), 1, 53, 5, 3));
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
	assert_eq!(h.engine.order(ask), None);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).locked, quote(53, 3));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 1);
}

#[test]
fn amend_that_fills_whole_leaves_no_order() {
	let mut h = funded();
	placed(&mut h, limit(acct(2), Side::Sell, 52, 5, 1));
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));

	let outputs = send(&mut h, amend(acct(1), 1, 52, 3, 2));

	assert_eq!(outputs.len(), 2);
	assert_eq!(makers(&outputs).len(), 1);
	assert_eq!(h.engine.order(id), None);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).locked, 0);
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 0);
	// Nothing is left to amend or cancel under the original nonce.
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 1, 52, 1, 3))),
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
	let balance = h.engine.balance(&acct(1), QUOTE);

	let outputs = send(&mut h, amend(acct(1), 1, 52, 2, 2));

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
	assert_eq!(h.engine.balance(&acct(1), QUOTE), balance);
	assert_eq!(h.engine.open_orders().count(), 2);

	// It stays post-only after an amend that does not cross.
	assert!(matches!(
		send(&mut h, amend(acct(1), 1, 51, 2, 3)).first(),
		Some(Output::Amended { .. })
	));
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 1, 52, 2, 4))),
		Some(RejectReason::WouldCross)
	);
	assert_eq!(resting(&h, id), Some((51, 2)));
}

#[test]
fn amend_respects_band() {
	let mut h = funded();
	let buy = placed(&mut h, limit(acct(1), Side::Buy, 50, 1, 1));
	let sell = placed(&mut h, limit(acct(2), Side::Sell, 51, 1, 1));
	let before = h.engine.balance(&acct(1), QUOTE);

	// Reference 50, band 10%: a buy may go up to 55, a sell down to 45.
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 1, 56, 1, 2))),
		Some(RejectReason::PriceOutOfBand)
	);
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(2), 1, 44, 1, 2))),
		Some(RejectReason::PriceOutOfBand)
	);
	assert_eq!(resting(&h, buy), Some((50, 1)));
	assert_eq!(resting(&h, sell), Some((51, 1)));
	assert_eq!(h.engine.balance(&acct(1), QUOTE), before);

	// Away from the market there is no bound.
	assert!(reject_reason(&send(&mut h, amend(acct(1), 1, 30, 1, 3))).is_none());
	assert!(reject_reason(&send(&mut h, amend(acct(2), 1, 70, 1, 3))).is_none());
	assert_eq!(resting(&h, buy), Some((30, 1)));
	assert_eq!(resting(&h, sell), Some((70, 1)));
}

#[test]
fn amend_increase_needs_balance_insufficient_unchanged() {
	let mut h = Harness::listed();
	h.deposit(acct(4), QUOTE, quote(50, 2));
	let id = placed(&mut h, limit(acct(4), Side::Buy, 50, 2, 1));
	let locked = h.engine.balance(&acct(4), QUOTE);
	assert_eq!((locked.available, locked.locked), (0, quote(50, 2)));

	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(4), 1, 50, 3, 2))),
		Some(RejectReason::InsufficientBalance)
	);
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(4), 1, 51, 2, 3))),
		Some(RejectReason::InsufficientBalance)
	);
	assert_eq!(resting(&h, id), Some((50, 2)));
	assert_eq!(h.engine.balance(&acct(4), QUOTE), locked);

	// The new lock is paid from what the order already locks plus `available`: a cheaper
	// order always fits, and so does moving back to exactly the old cost.
	assert!(reject_reason(&send(&mut h, amend(acct(4), 1, 45, 2, 4))).is_none());
	let cheaper = h.engine.balance(&acct(4), QUOTE);
	assert_eq!(
		(cheaper.available, cheaper.locked),
		(quote(50, 2) - quote(45, 2), quote(45, 2))
	);
	assert!(reject_reason(&send(&mut h, amend(acct(4), 1, 50, 2, 5))).is_none());
	assert_eq!(h.engine.balance(&acct(4), QUOTE), locked);
	assert_eq!(resting(&h, id), Some((50, 2)));
}

#[test]
fn amend_unknown_or_foreign_order_rejects_unknown_order() {
	let mut h = funded();
	h.apply(Input::MarketCreated {
		id: 1,
		config: MarketConfig {
			base: AssetKind::Asset(2),
			..config()
		},
		initial_price_ticks: 50,
		base_amount: 1,
		quote_amount: 1,
		base_credited: 0,
		quote_credited: 0,
	});
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 1));

	// No order was placed with nonce 9.
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 9, 48, 1, 2))),
		Some(RejectReason::UnknownOrder)
	);
	// Account 2 cannot name account 1's order.
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(2), 1, 48, 1, 2))),
		Some(RejectReason::UnknownOrder)
	);
	// The order is in market 0, not market 1.
	let other_market = Amend {
		market: 1,
		..amend(acct(1), 1, 48, 1, 3)
	};
	assert_eq!(
		reject_reason(&send(&mut h, other_market)),
		Some(RejectReason::UnknownOrder)
	);
	let unlisted = Amend {
		market: 7,
		..amend(acct(1), 1, 48, 1, 4)
	};
	assert_eq!(
		reject_reason(&send(&mut h, unlisted)),
		Some(RejectReason::UnknownMarket)
	);
	assert_eq!(resting(&h, id), Some((48, 2)));
}

#[test]
fn amend_filled_order_rejects_unknown_order() {
	let mut h = funded();
	placed(&mut h, limit(acct(1), Side::Buy, 50, 2, 1));
	h.place(market(acct(2), Side::Sell, 2, 1));
	assert_eq!(h.engine.open_orders().count(), 0);
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 1, 50, 1, 2))),
		Some(RejectReason::UnknownOrder)
	);

	// A cancelled order is gone too.
	placed(&mut h, limit(acct(1), Side::Buy, 50, 2, 3));
	h.apply(Input::CancelOrder(CancelOrder {
		account: acct(1),
		market: 0,
		target: CancelTarget::Nonce(3),
		signer: Signer::Account,
	}));
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 3, 50, 1, 4))),
		Some(RejectReason::UnknownOrder)
	);
}

#[test]
fn amend_rejects_zero_price_or_quantity() {
	let mut h = funded();
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 1));
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 1, 48, 0, 2))),
		Some(RejectReason::InvalidOrder)
	);
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 1, 0, 2, 3))),
		Some(RejectReason::InvalidOrder)
	);
	// The target is looked up first.
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 9, 0, 0, 4))),
		Some(RejectReason::UnknownOrder)
	);
	assert_eq!(resting(&h, id), Some((48, 2)));
}

#[test]
fn amend_consumes_nonce() {
	let mut h = funded();
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));

	assert!(reject_reason(&send(&mut h, amend(acct(1), 1, 48, 4, 2))).is_none());
	// The amend's nonce is spent: neither an amend nor an order may use it again.
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 1, 48, 3, 2))),
		Some(RejectReason::NonceReused)
	);
	assert!(matches!(
		h.place(limit(acct(1), Side::Buy, 47, 1, 2)).as_slice(),
		[Output::OrderRejected {
			reason: RejectReason::NonceReused,
			..
		}]
	));
	// An order's nonce is spent for amends too.
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 1, 48, 3, 1))),
		Some(RejectReason::NonceReused)
	);
	// A rejected amend spends its nonce as well.
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 9, 48, 3, 3))),
		Some(RejectReason::UnknownOrder)
	);
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 1, 48, 3, 3))),
		Some(RejectReason::NonceReused)
	);
	assert_eq!(resting(&h, id), Some((48, 4)));
}

#[test]
fn amend_checks_expiry_and_mode() {
	let mut h = funded();
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));
	let expired = Amend {
		expiry: h.now,
		..amend(acct(1), 1, 48, 4, 2)
	};
	assert_eq!(
		reject_reason(&send(&mut h, expired)),
		Some(RejectReason::Expired)
	);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	assert_eq!(
		reject_reason(&send(&mut h, amend(acct(1), 1, 48, 4, 3))),
		Some(RejectReason::NotActive)
	);
	assert_eq!(resting(&h, id), Some((48, 5)));
}

#[test]
fn amend_with_agent_needs_grant() {
	let mut h = funded();
	let agent: AgentId = [7; 32];
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));
	let by_agent = |nonce, qty| Amend {
		signer: Signer::Agent(agent),
		..amend(acct(1), 1, 48, qty, nonce)
	};

	assert_eq!(
		reject_reason(&send(&mut h, by_agent(2, 4))),
		Some(RejectReason::UnknownAgent)
	);
	assert_eq!(resting(&h, id), Some((48, 5)));

	h.apply(Input::ApproveAgent(ApproveAgent {
		account: acct(1),
		key_type: 1,
		agent_id: agent,
		expiry: h.now + 10,
		nonce: 3,
		agent_key: [7; 65],
	}));
	// The refused amend spent nothing, so nonce 2 is still fresh.
	assert!(reject_reason(&send(&mut h, by_agent(2, 4))).is_none());
	assert_eq!(resting(&h, id), Some((48, 4)));
	// A grant from account 1 does not let the agent act for account 2.
	placed(&mut h, limit(acct(2), Side::Buy, 48, 5, 1));
	let foreign = Amend {
		signer: Signer::Agent(agent),
		..amend(acct(2), 1, 48, 4, 2)
	};
	assert_eq!(
		reject_reason(&send(&mut h, foreign)),
		Some(RejectReason::UnknownAgent)
	);

	h.now += 10;
	assert_eq!(
		reject_reason(&send(&mut h, by_agent(4, 3))),
		Some(RejectReason::AgentExpired)
	);
	assert_eq!(resting(&h, id), Some((48, 4)));
}

#[test]
fn amend_stp_cancels_own_maker() {
	let mut h = funded();
	let own_ask = placed(&mut h, limit(acct(1), Side::Sell, 52, 1, 1));
	let bid = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 2));

	let outputs = send(&mut h, amend(acct(1), 2, 52, 2, 3));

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
	assert_eq!(h.engine.balance(&acct(1), BASE).locked, 0);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).locked, quote(52, 2));
	// No trade happened, so the reference price did not move.
	assert_eq!(
		h.engine.market(0).expect("listed").reference_price_ticks,
		50
	);
}

#[test]
fn cancel_by_original_nonce_after_amend() {
	let mut h = funded();
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 1));
	send(&mut h, amend(acct(1), 1, 49, 3, 2));
	// A second amend still names the order by the nonce it was placed with.
	assert!(reject_reason(&send(&mut h, amend(acct(1), 1, 47, 3, 3))).is_none());
	assert_eq!(resting(&h, id), Some((47, 3)));
	assert_eq!(h.engine.order(id).map(|order| order.nonce), Some(1));

	let cancel = |target| {
		Input::CancelOrder(CancelOrder {
			account: acct(1),
			market: 0,
			target,
			signer: Signer::Account,
		})
	};
	// The amends' own nonces name nothing.
	assert!(matches!(
		h.apply(cancel(CancelTarget::Nonce(2))).as_slice(),
		[Output::CancelRejected { .. }]
	));
	assert_eq!(
		h.apply(cancel(CancelTarget::Nonce(1))),
		vec![Output::OrderCancelled {
			order_id: id,
			account: acct(1),
			market: 0,
			remaining_lots: 3,
			reason: CancelReason::User,
		}]
	);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).locked, 0);

	// By id works as well.
	let other = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 4));
	send(&mut h, amend(acct(1), 4, 49, 2, 5));
	assert!(matches!(
		h.apply(cancel(CancelTarget::Id(other))).as_slice(),
		[Output::OrderCancelled { .. }]
	));
	assert_eq!(h.engine.open_orders().count(), 0);
}

#[test]
fn amend_keeps_its_slot_at_the_cap() {
	let mut h = funded();
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			max_open_orders: 1,
			..config()
		},
	});
	let id = placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 1));
	assert!(reject_reason(&send(&mut h, amend(acct(1), 1, 49, 3, 2))).is_none());
	assert_eq!(resting(&h, id), Some((49, 3)));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 1);
}

#[test]
fn amend_at_the_fill_limit_cancels_the_rest() {
	let mut h = funded();
	h.apply(Input::MarketUpdated {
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

	let outputs = send(&mut h, amend(acct(1), 1, 50, asks + 5, 2));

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
	assert_eq!(h.engine.order(id), None);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).locked, 0);
}

#[test]
fn amended_book_survives_an_encode_roundtrip() {
	use scale_codec::{Decode, Encode};

	let mut h = funded();
	let first = placed(&mut h, limit(acct(1), Side::Sell, 50, 2, 1));
	let second = placed(&mut h, limit(acct(2), Side::Sell, 50, 2, 1));
	send(&mut h, amend(acct(1), 1, 50, 4, 2));

	let restored = Engine::decode(&mut &h.engine.encode()[..]).expect("decodes");
	assert_eq!(restored, h.engine);
	h.engine = restored;
	let taken = h.place(limit(acct(3), Side::Buy, 50, 3, 1));
	assert_eq!(makers(&taken), vec![(second, 2), (first, 1)]);
}
