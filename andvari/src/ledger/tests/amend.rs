//! `Amend`: the ledger's checks, the debit of both assets, and the message.

use super::{
	agents::agent,
	orders::{answered, funded, sent},
	*,
};
use crate::ledger::{nonces::MAX_WALLET_NONCE_LEAD_MS, orders::amend_funds};
use clob_engine_core::{Amend, EngineMode, Message, Output, RejectReason};

/// An amend of the order account 1 placed with nonce 1.
fn amend(price_ticks: u64, qty_lots: u64, nonce: u64) -> Amend {
	Amend {
		account: acct(1),
		market: 0,
		order_nonce: 1,
		price_ticks,
		qty_lots,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	}
}

fn rejected(amend: &Amend, reason: RejectReason) -> Step {
	answered(Output::AmendRejected {
		account: amend.account,
		market: amend.market,
		order_nonce: amend.order_nonce,
		nonce: amend.nonce,
		reason,
	})
}

/// `funded`, with one lot at 48 ticks sent under nonce 1: 520 quote and 1_000 base are free.
fn with_order() -> Harness {
	let mut h = funded();
	h.place(limit(acct(1), Side::Buy, 48, 1, 1));
	h
}

fn free(h: &Harness) -> (u128, u128) {
	let of = |asset| h.ledger.available(&acct(1), asset);
	(of(BASE), of(QUOTE))
}

#[test]
fn an_amend_carries_what_either_side_would_lock() {
	let mut h = with_order();
	// One lot at 50 ticks: 100 base for a sell, 500 quote for a buy.
	let first = amend(50, 1, 2);
	let message = Message::Amend {
		amend: first,
		base: 100,
		quote: 500,
	};
	assert_eq!(h.apply(Input::Amend(first)), sent(message));
	assert_eq!(free(&h), (900, 20));
	assert_eq!(h.ledger.open_legs(&acct(1), 0), 1, "an amend opens no leg");
	// 10 lots would lock 1_000 base and 5_000 quote: it takes what there is, and then nothing.
	for (nonce, base, quote) in [(3, 900, 20), (4, 0, 0)] {
		let amend = amend(50, 10, nonce);
		let message = Message::Amend { amend, base, quote };
		assert_eq!(h.apply(Input::Amend(amend)), sent(message));
		assert_eq!(free(&h), (0, 0));
	}
}

/// The ledger does not know the order's side, so it cannot say whether that lock matters.
#[test]
fn a_lock_that_does_not_fit_attaches_all_that_is_free() {
	let funds =
		|config: &MarketConfig, price, qty| amend_funds(config, &amend(price, qty, 1), 1_000, 700);
	assert_eq!(funds(&config(), 50, 1), (100, 500));
	assert_eq!(funds(&config(), u64::MAX, u64::MAX), (1_000, 700));
	let huge_tick = MarketConfig {
		tick_size: u128::MAX,
		..config()
	};
	assert_eq!(funds(&huge_tick, 2, 1), (100, 700));
	let huge_lot = MarketConfig {
		lot_size: u128::MAX,
		..config()
	};
	assert_eq!(funds(&huge_lot, 50, 2), (1_000, 700));
	// Nonsense locks nothing; the matcher refuses it.
	assert_eq!(funds(&config(), 0, 1), (100, 0));
	assert_eq!(funds(&config(), 50, 0), (0, 0));
}

#[test]
fn an_expired_amend_is_refused_by_the_ledger() {
	let mut h = with_order();
	let expired = Amend {
		expiry: h.now,
		..amend(50, 1, 2)
	};
	assert_eq!(
		h.apply(Input::Amend(expired)),
		rejected(&expired, RejectReason::Expired)
	);
	assert_eq!(free(&h), (1_000, 520));
	// Its nonce is spent, so the same amend cannot come back with a later expiry.
	let again = amend(50, 1, 2);
	assert_eq!(
		h.apply(Input::Amend(again)),
		rejected(&again, RejectReason::NonceReused)
	);
	// One millisecond before its expiry it is live.
	let live = Amend {
		expiry: h.now + 1,
		..amend(50, 1, 3)
	};
	assert_eq!(h.apply(Input::Amend(live)).messages.len(), 1);
}

/// Each step breaks one more rule that is checked before all the ones broken so far, so each
/// answer shows that its check runs first.
#[test]
fn checks_run_in_the_order_of_the_engine() {
	let mut h = funded();
	// Its price and quantity are wrong too, but only the matcher looks at those.
	let mut amend = amend(0, 0, 1);
	let check = |h: &mut Harness, amend: &mut Amend, reason| {
		amend.nonce += 1;
		assert_eq!(h.apply(Input::Amend(*amend)), rejected(amend, reason));
		assert_eq!(free(h), (1_000, 1_000));
	};
	check(&mut h, &mut amend, RejectReason::UnknownOrder);
	h.ledger.fee_account = None;
	check(&mut h, &mut amend, RejectReason::FeeAccountUnset);
	let disabled = MarketConfig {
		enabled: false,
		..config()
	};
	h.apply(Input::MarketUpdated {
		id: 0,
		config: disabled,
	});
	check(&mut h, &mut amend, RejectReason::MarketDisabled);
	amend.market = 9;
	check(&mut h, &mut amend, RejectReason::UnknownMarket);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	check(&mut h, &mut amend, RejectReason::NotActive);
	amend.expiry = 0;
	check(&mut h, &mut amend, RejectReason::Expired);
	// The nonce just used, then an unknown signer on top.
	assert_eq!(
		h.apply(Input::Amend(amend)),
		rejected(&amend, RejectReason::NonceReused)
	);
	amend.signer = Signer::Agent(agent(7));
	assert_eq!(
		h.apply(Input::Amend(amend)),
		rejected(&amend, RejectReason::UnknownAgent)
	);
}

#[test]
fn an_amend_needs_a_leg_in_its_market() {
	let mut h = with_order();
	h.list(1);
	let elsewhere = Amend {
		market: 1,
		..amend(50, 1, 2)
	};
	assert_eq!(
		h.apply(Input::Amend(elsewhere)),
		rejected(&elsewhere, RejectReason::UnknownOrder)
	);
	// With a leg the matcher answers, whatever order the amend names.
	let unknown = Amend {
		order_nonce: 99,
		..amend(50, 1, 3)
	};
	assert_eq!(h.apply(Input::Amend(unknown)).messages.len(), 1);
}

#[test]
fn a_refused_signer_or_nonce_spends_nothing() {
	let h = with_order();
	let ok = amend(50, 1, 2);
	for (amend, reason) in [
		(
			Amend {
				signer: Signer::Agent(agent(7)),
				..ok
			},
			RejectReason::UnknownAgent,
		),
		(
			Amend {
				nonce: h.now + MAX_WALLET_NONCE_LEAD_MS + 1,
				..ok
			},
			RejectReason::NonceTooFar,
		),
	] {
		let mut after = h.clone();
		assert_eq!(after.apply(Input::Amend(amend)), rejected(&amend, reason));
		assert_eq!(after.ledger, h.ledger_after_a_record());
	}
}
