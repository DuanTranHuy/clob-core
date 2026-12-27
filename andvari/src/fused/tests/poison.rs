//! An error after the ledger applied the record leaves the halves apart. From then on the
//! exchange refuses everything.

use super::*;
use crate::encode_fused_snapshot;
use clob_engine_core::{BalanceError, MatcherError};

/// Market 0 with units of one, no fees, and no band.
fn plain() -> Harness {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
	h.apply(Input::FeeAccountSet { account: FEES });
	let rules = MarketConfig {
		band_up_bps: 0,
		band_down_bps: 0,
		tick_size: 1,
		lot_size: 1,
		maker_fee_bps: 0,
		taker_fee_bps: 0,
		..config()
	};
	h.apply(market_created(0, rules));
	h
}

/// `input` fails with `error` after the ledger applied it; then nothing goes on and nothing is
/// stored.
fn check_poisoned(h: &mut Harness, input: Input, error: FusedError) {
	let seq = h.next_seq();
	assert_eq!(h.fused.apply(&h.record(input)), Err(error));
	let left = h.fused.clone();
	let poisoned = FusedError::Poisoned(seq);
	let deposit = Input::Deposited {
		who: acct(9),
		asset: QUOTE,
		amount: 1,
	};
	let returns = Input::Returns(Returns {
		from: MATCHER_GROUP,
		first: seq,
		last: seq,
		credits: vec![],
		closed: vec![],
		released: vec![],
	});
	// The next record, the same one again, and one that is refused anyway.
	for (ahead, input) in [(1, deposit.clone()), (0, deposit), (1, returns)] {
		let record = Record {
			seq: seq + ahead,
			timestamp: h.now,
			input,
		};
		assert_eq!(h.fused.apply(&record), Err(poisoned.clone()));
		assert_eq!(h.fused, left);
	}
	assert_eq!(encode_fused_snapshot(&h.fused), Err(poisoned));
}

/// Account 1 is almost at the most that a balance can hold, so the ledger cannot take what the
/// matcher returns for its sell.
#[test]
fn returns_that_do_not_fit_poison_the_exchange() {
	let mut h = plain();
	h.deposit(acct(1), QUOTE, u128::MAX - 5);
	h.deposit(acct(1), BASE, 10);
	h.deposit(acct(2), QUOTE, 10);
	h.place(limit(acct(1), Side::Sell, 1, 10, 1));
	let overflow = LedgerError::Balance(BalanceError::Overflow);
	check_poisoned(
		&mut h,
		Input::PlaceOrder(limit(acct(2), Side::Buy, 1, 10, 1)),
		FusedError::Returns(overflow),
	);
}

/// Two accounts may each have 2^127 free, but the matcher cannot hold both.
#[test]
fn a_matcher_error_poisons_the_exchange() {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
	h.apply(Input::FeeAccountSet { account: FEES });
	let rules = MarketConfig {
		lot_size: 1 << 64,
		..config()
	};
	h.apply(market_created(0, rules));
	for n in [1, 2] {
		h.deposit(acct(n), BASE, 1 << 127);
	}
	h.place(limit(acct(1), Side::Sell, 50, 1 << 63, 1));
	check_poisoned(
		&mut h,
		Input::PlaceOrder(limit(acct(2), Side::Sell, 50, 1 << 63, 1)),
		FusedError::Matcher(MatcherError::Balance(BalanceError::Overflow)),
	);
}
