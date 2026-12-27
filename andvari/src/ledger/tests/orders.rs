//! `PlaceOrder`, `CancelOrder`, and `CancelAll`: the ledger's checks, the debit, and the
//! messages.

use super::{
	agents::{agent, approve, DAY_MS},
	*,
};
use crate::{ledger::nonces::MAX_WALLET_NONCE_LEAD_MS, Outbound};
use clob_engine_core::{
	CancelAll, CancelOrder, CancelTarget, EngineMode, Funds, Message, Output, RejectReason,
};

/// Market 0 listed; account 1 has 1_000 quote and 1_000 base.
pub(super) fn funded() -> Harness {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.deposit(acct(1), BASE, 1_000);
	h
}

fn market(side: Side, qty_lots: u64, nonce: u64) -> PlaceOrder {
	PlaceOrder {
		kind: OrderKind::Market,
		..limit(acct(1), side, 0, qty_lots, nonce)
	}
}

/// Exactly one `Place` to the only group, and no output.
fn placed(order: PlaceOrder, asset: AssetKind, amount: u128) -> Step {
	sent(Message::Place {
		order,
		funds: Funds { asset, amount },
	})
}

pub(super) fn sent(message: Message) -> Step {
	Step {
		outputs: vec![],
		messages: vec![Outbound { to: 1, message }],
	}
}

pub(super) fn answered(output: Output) -> Step {
	Step {
		outputs: vec![output],
		messages: vec![],
	}
}

fn rejected(order: &PlaceOrder, reason: RejectReason) -> Step {
	answered(Output::OrderRejected {
		account: order.account,
		nonce: order.nonce,
		reason,
	})
}

fn cancel(account: AccountId, market: MarketId, signer: Signer) -> CancelOrder {
	CancelOrder {
		account,
		market,
		target: CancelTarget::Nonce(1),
		signer,
	}
}

fn cancel_rejected(target: CancelTarget, reason: Option<RejectReason>) -> Step {
	answered(Output::CancelRejected {
		account: acct(1),
		target,
		reason,
	})
}

fn cancel_all(market: Option<MarketId>, nonce: u64, signer: Signer) -> CancelAll {
	CancelAll {
		account: acct(1),
		market,
		nonce,
		signer,
	}
}

#[test]
fn place_debits_the_lock_and_counts_a_leg() {
	let mut h = funded();
	// 2 lots at 50 ticks: 2 * 50 * 10 quote, which is all there is.
	let buy = limit(acct(1), Side::Buy, 50, 2, 1);
	assert_eq!(h.place(buy), placed(buy, QUOTE, 1_000));
	assert_eq!(h.ledger.available(&acct(1), QUOTE), 0);
	assert_eq!(h.ledger.available(&acct(1), BASE), 1_000);
	assert_eq!(h.ledger.open_legs(&acct(1), 0), 1);
	// 3 lots of 100 base, for a limit and for a market sell alike.
	let sell = limit(acct(1), Side::Sell, 50, 3, 2);
	assert_eq!(h.place(sell), placed(sell, BASE, 300));
	let sell = market(Side::Sell, 3, 3);
	assert_eq!(h.place(sell), placed(sell, BASE, 300));
	assert_eq!(h.ledger.available(&acct(1), BASE), 400);
	assert_eq!(h.ledger.open_legs(&acct(1), 0), 3);
	assert_eq!(h.ledger.open_legs(&acct(1), 1), 0);
	assert_eq!(h.ledger.open_legs(&acct(2), 0), 0);
}

#[test]
fn a_ledger_reject_sends_no_message() {
	let ok = limit(acct(1), Side::Buy, 50, 1, 1);
	let cases = [
		(PlaceOrder { market: 9, ..ok }, RejectReason::UnknownMarket),
		(PlaceOrder { qty_lots: 0, ..ok }, RejectReason::InvalidOrder),
		(
			PlaceOrder {
				price_ticks: 0,
				..ok
			},
			RejectReason::InvalidOrder,
		),
		(
			PlaceOrder {
				price_ticks: u64::MAX,
				qty_lots: u64::MAX,
				..ok
			},
			RejectReason::Overflow,
		),
		// 3 lots cost 1_500 quote or 11 lots 1_100 base; the account has 1_000 of each.
		(
			PlaceOrder { qty_lots: 3, ..ok },
			RejectReason::InsufficientBalance,
		),
		(
			limit(acct(1), Side::Sell, 50, 11, 1),
			RejectReason::InsufficientBalance,
		),
	];
	for (order, reason) in cases {
		let mut h = funded();
		let mut before = h.ledger.clone();
		assert_eq!(h.place(order), rejected(&order, reason), "{order:?}");
		// Only the nonce is spent.
		assert_eq!(h.place(ok), rejected(&ok, RejectReason::NonceReused));
		before
			.rows
			.change(&acct(1), |row| row.spend_nonce(order.nonce));
		let expected = Ledger {
			last_seq: h.ledger.last_seq,
			last_timestamp: h.ledger.last_timestamp,
			..before
		};
		assert_eq!(h.ledger, expected, "{order:?}");
	}
}

/// Each step breaks one more rule that is checked before all the ones broken so far, so each
/// answer shows that its check runs first.
#[test]
fn checks_run_in_the_order_of_the_engine() {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
	let mut order = limit(acct(1), Side::Buy, u64::MAX, u64::MAX, 0);
	let check = |h: &mut Harness, order: &mut PlaceOrder, reason| {
		order.nonce += 1;
		assert_eq!(h.place(*order), rejected(order, reason));
	};
	h.apply(Input::FeeAccountSet { account: FEES });
	h.apply(market_created(0, 0));
	check(&mut h, &mut order, RejectReason::Overflow);
	order.qty_lots = 0;
	check(&mut h, &mut order, RejectReason::InvalidOrder);
	h.ledger.fee_account = None;
	check(&mut h, &mut order, RejectReason::FeeAccountUnset);
	let disabled = MarketConfig {
		enabled: false,
		..config()
	};
	h.apply(Input::MarketUpdated {
		id: 0,
		config: disabled,
	});
	check(&mut h, &mut order, RejectReason::MarketDisabled);
	order.market = 9;
	check(&mut h, &mut order, RejectReason::UnknownMarket);
	for mode in [EngineMode::Draining, EngineMode::Frozen] {
		h.apply(Input::ModeChanged { mode });
		check(&mut h, &mut order, RejectReason::NotActive);
	}
	order.expiry = 0;
	check(&mut h, &mut order, RejectReason::Expired);
	// The nonce just used, then an unknown signer on top.
	assert_eq!(h.place(order), rejected(&order, RejectReason::NonceReused));
	order.signer = Signer::Agent(agent(7));
	assert_eq!(h.place(order), rejected(&order, RejectReason::UnknownAgent));
}

#[test]
fn an_order_expires_at_its_expiry() {
	let mut h = funded();
	let order = |expiry| PlaceOrder {
		expiry,
		..limit(acct(1), Side::Buy, 50, 1, expiry)
	};
	let live = order(h.now + 1);
	assert_eq!(h.place(live), placed(live, QUOTE, 500));
	let expired = PlaceOrder {
		nonce: 1,
		..order(h.now)
	};
	assert_eq!(h.place(expired), rejected(&expired, RejectReason::Expired));
}

#[test]
fn a_refused_signer_or_nonce_spends_nothing() {
	let h = funded();
	let order = limit(acct(1), Side::Buy, 50, 1, 1);
	let cases = [
		(
			PlaceOrder {
				signer: Signer::Agent(agent(7)),
				..order
			},
			RejectReason::UnknownAgent,
		),
		(
			PlaceOrder {
				nonce: h.now + MAX_WALLET_NONCE_LEAD_MS + 1,
				..order
			},
			RejectReason::NonceTooFar,
		),
	];
	for (order, reason) in cases {
		let mut after = h.clone();
		assert_eq!(after.place(order), rejected(&order, reason));
		assert_eq!(after.ledger, h.ledger_after_a_record());
	}
}

#[test]
fn a_live_agent_places_and_an_expired_one_does_not() {
	let mut h = funded();
	let grant = approve(&h, acct(1), agent(7), 2, 1);
	h.apply(grant);
	let by_agent = |nonce| PlaceOrder {
		signer: Signer::Agent(agent(7)),
		..limit(acct(1), Side::Buy, 50, 1, nonce)
	};
	assert_eq!(h.place(by_agent(2)), placed(by_agent(2), QUOTE, 500));
	assert_eq!(
		h.place(by_agent(3)),
		rejected(&by_agent(3), RejectReason::AgentExpired)
	);
}

#[test]
fn market_buy_attaches_the_whole_free_quote() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 30, 1, 1));
	let buy = market(Side::Buy, 1, 2);
	assert_eq!(h.place(buy), placed(buy, QUOTE, 700));
	assert_eq!(h.ledger.available(&acct(1), QUOTE), 0);
	assert_eq!(h.ledger.available(&acct(1), BASE), 1_000);
	assert_eq!(h.ledger.open_legs(&acct(1), 0), 2);
	// It needs some quote to start.
	let broke = market(Side::Buy, 1, 3);
	assert_eq!(
		h.place(broke),
		rejected(&broke, RejectReason::InsufficientBalance)
	);
	assert_eq!(h.ledger.open_legs(&acct(1), 0), 2);
}

#[test]
fn a_leg_count_that_overflows_is_fatal() {
	let mut h = funded();
	h.ledger
		.rows
		.change(&acct(1), |row| row.set_legs(0, u32::MAX));
	let before = h.ledger.clone();
	let order = limit(acct(1), Side::Buy, 50, 1, 1);
	assert_eq!(
		h.try_apply(Input::PlaceOrder(order)),
		Err(LedgerError::Overflow)
	);
	assert_eq!(
		h.ledger, before,
		"neither the nonce nor the funds are spent"
	);
}

#[test]
fn cancel_without_legs_is_answered_here() {
	let mut h = funded();
	h.list(1);
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	let mut unchanged = |cancel: CancelOrder, step: Step| {
		let expected = h.ledger_after_a_record();
		assert_eq!(h.apply(Input::CancelOrder(cancel)), step, "{cancel:?}");
		assert_eq!(h.ledger, expected, "{cancel:?}");
	};
	// No leg in market 1, or in a market nobody listed.
	for market in [1, 9] {
		let elsewhere = cancel(acct(1), market, Signer::Account);
		unchanged(elsewhere, cancel_rejected(elsewhere.target, None));
	}
	// The signer is checked first, with or without a leg.
	for market in [0, 1] {
		let unsigned = cancel(acct(1), market, Signer::Agent(agent(7)));
		let reason = Some(RejectReason::UnknownAgent);
		unchanged(unsigned, cancel_rejected(unsigned.target, reason));
	}
	// With a leg the matcher answers, whatever the target; the leg stays until it does.
	let known = cancel(acct(1), 0, Signer::Account);
	unchanged(known, sent(Message::Cancel { cancel: known }));
	let other = CancelOrder {
		target: CancelTarget::Id(99),
		..known
	};
	unchanged(other, sent(Message::Cancel { cancel: other }));
}

#[test]
fn cancel_all_sends_one_message_per_group_with_legs_in_scope() {
	let mut h = funded();
	h.list(1);
	h.list(2);
	h.place(limit(acct(1), Side::Buy, 10, 1, 1));
	h.place(PlaceOrder {
		market: 1,
		..limit(acct(1), Side::Buy, 10, 1, 2)
	});
	// Neighbours on both sides in the leg map are not in scope.
	for n in [0, 2] {
		h.deposit(acct(n), QUOTE, 1_000);
		h.place(PlaceOrder {
			market: 2,
			..limit(acct(n), Side::Buy, 10, 1, 1)
		});
	}
	for (nonce, market) in [(3, None), (4, Some(0)), (5, Some(1))] {
		let all = cancel_all(market, nonce, Signer::Account);
		assert_eq!(
			h.apply(Input::CancelAll(all)),
			sent(Message::CancelAll { cancel: all })
		);
	}
	assert_eq!(h.ledger.open_legs(&acct(1), 0), 1);
	assert_eq!(h.ledger.open_legs(&acct(1), 1), 1);
	let all = cancel_all(Some(2), 6, Signer::Account);
	assert_eq!(
		h.apply(Input::CancelAll(all)),
		answered(Output::CancelledAll {
			account: acct(1),
			market: Some(2),
			count: 0,
		})
	);
}

#[test]
fn cancel_all_spends_its_nonce_even_with_nothing_open() {
	let mut h = funded();
	let all = cancel_all(None, 1, Signer::Account);
	assert_eq!(
		h.apply(Input::CancelAll(all)),
		answered(Output::CancelledAll {
			account: acct(1),
			market: None,
			count: 0,
		})
	);
	assert_eq!(
		h.apply(Input::CancelAll(all)),
		cancel_rejected(CancelTarget::Nonce(1), None)
	);
	let order = limit(acct(1), Side::Buy, 50, 1, 1);
	assert_eq!(h.place(order), rejected(&order, RejectReason::NonceReused));
}

/// A gateway answers from the predictions without a record, so they must say what `apply` says.
#[test]
fn predictions_match_what_apply_answers() {
	let mut h = funded();
	let expiry = h.now + DAY_MS;
	let grant = approve(&h, acct(1), agent(7), DAY_MS, 1);
	h.apply(grant);
	h.place(limit(acct(1), Side::Buy, 50, 1, 2));
	let too_far = h.now + MAX_WALLET_NONCE_LEAD_MS + 1;
	let (known, unknown) = (Signer::Agent(agent(7)), Signer::Agent(agent(8)));
	let cases = [
		(cancel_all(None, 3, Signer::Account), None),
		(cancel_all(None, 3, known), None),
		(cancel_all(None, 2, Signer::Account), Some(None)),
		(
			cancel_all(None, too_far, Signer::Account),
			Some(Some(RejectReason::NonceTooFar)),
		),
		// The signer comes before the nonce.
		(
			cancel_all(None, 2, unknown),
			Some(Some(RejectReason::UnknownAgent)),
		),
	];
	for (all, refused) in cases {
		let predicted = h.ledger.cancel_all_rejection(h.now, &all);
		let mut after = h.clone();
		let step = after.apply(Input::CancelAll(all));
		match refused {
			Some(reason) => {
				let expected = cancel_rejected(CancelTarget::Nonce(all.nonce), reason);
				assert_eq!(step, expected, "{all:?}");
				assert_eq!(predicted.map(answered), Some(expected), "{all:?}");
				assert_eq!(after.ledger, h.ledger_after_a_record(), "{all:?}");
			}
			None => {
				assert_eq!(predicted, None, "{all:?}");
				assert_eq!(step, sent(Message::CancelAll { cancel: all }));
			}
		}
	}
	for (signer, now, reason) in [
		(Signer::Account, u64::MAX, None),
		(known, expiry - 1, None),
		(known, expiry, Some(RejectReason::AgentExpired)),
		(unknown, 0, Some(RejectReason::UnknownAgent)),
	] {
		assert_eq!(h.ledger.signer_rejection(&acct(1), &signer, now), reason);
	}
}

#[test]
fn check_nonce_answers_what_use_nonce_does() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 50, 1, 5));
	let far = h.now + MAX_WALLET_NONCE_LEAD_MS;
	for (nonce, expected) in [
		(4, Ok(())),
		(5, Err(RejectReason::NonceReused)),
		(far, Ok(())),
		(far + 1, Err(RejectReason::NonceTooFar)),
	] {
		let signer = Signer::Account;
		assert_eq!(
			h.ledger.check_nonce(&acct(1), &signer, nonce, h.now),
			expected
		);
		let mut after = h.clone();
		assert_eq!(
			after.ledger.use_nonce(&acct(1), &signer, nonce, h.now),
			expected
		);
	}
}

#[test]
fn open_legs_are_part_of_the_state_hash() {
	let h = funded();
	let mut other = h.clone();
	other.ledger.rows.change(&acct(1), |row| row.set_legs(0, 1));
	assert_ne!(h.ledger.state_hash(), other.ledger.state_hash());
}
