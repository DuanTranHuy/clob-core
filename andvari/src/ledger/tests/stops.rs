//! `PlaceStop`: the ledger's checks, the debit, and the message.

use super::{
	agents::agent,
	orders::{answered, funded, sent},
	*,
};
use crate::ledger::nonces::MAX_WALLET_NONCE_LEAD_MS;
use clob_engine_core::{EngineMode, Funds, Message, Output, PlaceStop, RejectReason, StopKind};

/// A stop of account 1 in market 0 that never expires.
fn stop(side: Side, kind: StopKind, trigger_ticks: u64, price_ticks: u64, nonce: u64) -> PlaceStop {
	PlaceStop {
		account: acct(1),
		market: 0,
		side,
		kind,
		trigger_ticks,
		price_ticks,
		qty_lots: 1,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	}
}

fn buy(nonce: u64) -> PlaceStop {
	stop(Side::Buy, StopKind::Limit, 55, 56, nonce)
}

fn placed(stop: PlaceStop, asset: AssetKind, amount: u128) -> Step {
	sent(Message::PlaceStop {
		stop,
		funds: Funds { asset, amount },
	})
}

fn rejected(stop: &PlaceStop, reason: RejectReason) -> Step {
	answered(Output::OrderRejected {
		account: stop.account,
		nonce: stop.nonce,
		reason,
	})
}

#[test]
fn a_stop_debits_its_lock_and_counts_a_leg() {
	let mut h = funded();
	let cases = [
		(buy(1), QUOTE, 560),
		// A stop-market buy locks at the top of the band around its trigger, 44 here.
		(stop(Side::Buy, StopKind::Market, 40, 0, 2), QUOTE, 440),
		(stop(Side::Sell, StopKind::Limit, 45, 44, 3), BASE, 100),
		(stop(Side::Sell, StopKind::Market, 45, 0, 4), BASE, 100),
	];
	for (legs, (stop, asset, amount)) in (1u32..).zip(cases) {
		let free = h.ledger.available(&acct(1), asset);
		let step = h.apply(Input::PlaceStop(stop));
		assert_eq!(step, placed(stop, asset, amount));
		assert_eq!(h.ledger.available(&acct(1), asset), free - amount);
		assert_eq!(h.ledger.open_legs(&acct(1), 0), legs);
	}
	// That was every last unit of quote.
	assert_eq!(h.ledger.available(&acct(1), QUOTE), 0);
}

#[test]
fn a_refused_stop_spends_only_its_nonce() {
	let ok = buy(1);
	for (stop, reason) in [
		(PlaceStop { market: 9, ..ok }, RejectReason::UnknownMarket),
		(PlaceStop { qty_lots: 0, ..ok }, RejectReason::InvalidOrder),
		(
			PlaceStop {
				price_ticks: u64::MAX,
				qty_lots: u64::MAX,
				..ok
			},
			RejectReason::Overflow,
		),
		// 1_010 quote; the account has 1_000.
		(
			PlaceStop {
				price_ticks: 101,
				..ok
			},
			RejectReason::InsufficientBalance,
		),
	] {
		let mut h = funded();
		let mut expected = h.ledger_after_a_record();
		let step = h.apply(Input::PlaceStop(stop));
		assert_eq!(step, rejected(&stop, reason), "{stop:?}");
		expected
			.rows
			.change(&acct(1), |row| row.spend_nonce(stop.nonce));
		assert_eq!(h.ledger, expected, "{stop:?}");
		let again = h.apply(Input::PlaceStop(ok));
		assert_eq!(again, rejected(&ok, RejectReason::NonceReused));
	}
}

#[test]
fn an_expired_stop_is_refused_by_the_ledger() {
	let mut h = funded();
	let expired = PlaceStop {
		expiry: h.now,
		..buy(1)
	};
	assert_eq!(
		h.apply(Input::PlaceStop(expired)),
		rejected(&expired, RejectReason::Expired)
	);
	assert_eq!(h.ledger.available(&acct(1), QUOTE), 1_000);
	assert_eq!(h.ledger.open_legs(&acct(1), 0), 0);
	// One millisecond before its expiry it is live.
	let live = PlaceStop {
		expiry: h.now + 1,
		..buy(2)
	};
	assert_eq!(h.apply(Input::PlaceStop(live)), placed(live, QUOTE, 560));
}

/// Each step breaks one more rule that is checked before all the ones broken so far, so each
/// answer shows that its check runs first.
#[test]
fn checks_run_in_the_order_of_the_engine() {
	let mut h = funded();
	let mut stop = PlaceStop {
		price_ticks: 101,
		..buy(1)
	};
	let check = |h: &mut Harness, stop: &mut PlaceStop, reason| {
		stop.nonce += 1;
		assert_eq!(h.apply(Input::PlaceStop(*stop)), rejected(stop, reason));
	};
	check(&mut h, &mut stop, RejectReason::InsufficientBalance);
	(stop.price_ticks, stop.qty_lots) = (u64::MAX, u64::MAX);
	check(&mut h, &mut stop, RejectReason::Overflow);
	stop.qty_lots = 0;
	check(&mut h, &mut stop, RejectReason::InvalidOrder);
	h.ledger.fee_account = None;
	check(&mut h, &mut stop, RejectReason::FeeAccountUnset);
	let disabled = MarketConfig {
		enabled: false,
		..config()
	};
	h.apply(Input::MarketUpdated {
		id: 0,
		config: disabled,
	});
	check(&mut h, &mut stop, RejectReason::MarketDisabled);
	stop.market = 9;
	check(&mut h, &mut stop, RejectReason::UnknownMarket);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	check(&mut h, &mut stop, RejectReason::NotActive);
	stop.expiry = 0;
	check(&mut h, &mut stop, RejectReason::Expired);
	// The nonce just used, then an unknown signer on top.
	assert_eq!(
		h.apply(Input::PlaceStop(stop)),
		rejected(&stop, RejectReason::NonceReused)
	);
	stop.signer = Signer::Agent(agent(7));
	assert_eq!(
		h.apply(Input::PlaceStop(stop)),
		rejected(&stop, RejectReason::UnknownAgent)
	);
}

#[test]
fn a_refused_signer_or_nonce_spends_nothing() {
	let h = funded();
	for (stop, reason) in [
		(
			PlaceStop {
				signer: Signer::Agent(agent(7)),
				..buy(1)
			},
			RejectReason::UnknownAgent,
		),
		(
			buy(h.now + MAX_WALLET_NONCE_LEAD_MS + 1),
			RejectReason::NonceTooFar,
		),
	] {
		let mut after = h.clone();
		let step = after.apply(Input::PlaceStop(stop));
		assert_eq!(step, rejected(&stop, reason));
		assert_eq!(after.ledger, h.ledger_after_a_record());
	}
}

/// `try_apply` checks that the error changes nothing.
#[test]
fn a_leg_count_that_overflows_is_fatal() {
	let mut h = funded();
	h.ledger
		.rows
		.change(&acct(1), |row| row.set_legs(0, u32::MAX));
	assert_eq!(
		h.try_apply(Input::PlaceStop(buy(1))),
		Err(LedgerError::Overflow)
	);
}

/// It names no account, and only the matcher knows which stops triggered.
#[test]
fn running_a_triggered_stop_only_moves_seq_and_time() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	let before = h.ledger.clone();
	assert_eq!(h.apply(Input::RunTriggeredStop), Step::default());
	assert_eq!(h.ledger.last_seq(), before.last_seq() + 1);
	assert!(h.ledger.last_timestamp() > before.last_timestamp());
	let expected = Ledger {
		last_seq: h.ledger.last_seq,
		last_timestamp: h.ledger.last_timestamp,
		..before
	};
	assert_eq!(h.ledger, expected);
}
