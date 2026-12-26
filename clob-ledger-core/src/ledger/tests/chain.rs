use super::*;
use crate::{ChainCursor, LedgerConfig, Routes};
use clob_engine_core::{BalanceError, CancelOrder, CancelTarget, EngineMode};

fn treasury_set(seq: Seq, timestamp: Timestamp) -> Record {
	Record {
		seq,
		timestamp,
		input: Input::TreasurySet { account: TREASURY },
	}
}

#[test]
fn seqs_must_be_contiguous_from_one() {
	let mut ledger = Ledger::default();
	assert_eq!(
		ledger.apply(&treasury_set(2, 5)),
		Err(LedgerError::SeqGap {
			expected: 1,
			got: 2
		})
	);
	assert_eq!(ledger.apply(&treasury_set(1, 5)), Ok(Step::default()));
	assert_eq!(
		ledger.apply(&treasury_set(2, 4)),
		Err(LedgerError::TimeWentBack { last: 5, got: 4 })
	);
	assert_eq!(ledger.apply(&treasury_set(2, 5)), Ok(Step::default()));
	assert_eq!(ledger.last_seq(), 2);
}

#[test]
fn last_timestamp_tracks_records() {
	let mut ledger = Ledger::default();
	assert_eq!(ledger.last_timestamp(), 0);
	ledger.apply(&treasury_set(1, 5)).unwrap();
	assert_eq!(ledger.last_timestamp(), 5);
	ledger.apply(&treasury_set(2, 5)).unwrap();
	assert_eq!(ledger.last_timestamp(), 5);
	ledger.apply(&treasury_set(3, 9)).unwrap();
	assert_eq!(ledger.last_timestamp(), 9);
	// A rejected record leaves it alone.
	assert!(ledger.apply(&treasury_set(4, 8)).is_err());
	assert_eq!(ledger.last_timestamp(), 9);
}

#[test]
fn config_defaults_and_is_not_state() {
	let default = LedgerConfig::default();
	assert_eq!(default.routes, Routes::single(1));
	assert_eq!(default.withdraw_blocks, 20);
	assert_eq!(default.withdraw_answers, 64);
	let config = LedgerConfig {
		routes: Routes::single(8),
		withdraw_blocks: 9,
		withdraw_answers: 5,
	};
	let ledger = Ledger::default().with_config(config.clone());
	assert_eq!(ledger.config(), &config);
	assert_eq!(ledger.state_hash(), Ledger::default().state_hash());
}

#[test]
fn market_created_credits_the_treasury_and_keeps_the_config() {
	let mut h = Harness::new();
	assert_eq!(h.ledger.treasury(), None);
	h.apply(Input::TreasurySet { account: TREASURY });
	h.apply(Input::FeeAccountSet { account: FEES });
	assert_eq!(h.ledger.market(0), None);
	assert_eq!(h.apply(market_created(900, 4_500)), Step::default());
	assert_eq!(h.ledger.treasury(), Some(TREASURY));
	assert_eq!(h.ledger.fee_account, Some(FEES));
	assert_eq!(h.ledger.market(0), Some(&config()));
	assert_eq!(h.ledger.available(&TREASURY, BASE), 900);
	assert_eq!(h.ledger.available(&TREASURY, QUOTE), 4_500);
}

#[test]
fn market_created_rejects_inconsistent_events() {
	let created = |initial_price_ticks, base_credited, quote_credited| Input::MarketCreated {
		id: 0,
		config: config(),
		initial_price_ticks,
		base_amount: 10,
		quote_amount: 10,
		base_credited,
		quote_credited,
	};
	let mut h = Harness::new();
	assert_eq!(
		h.try_apply(created(50, 1, 1)),
		Err(LedgerError::TreasuryUnset)
	);
	h.apply(Input::TreasurySet { account: TREASURY });
	for bad in [created(50, 11, 10), created(50, 10, 11), created(0, 10, 10)] {
		assert_eq!(h.try_apply(bad), Err(LedgerError::InvalidMarket(0)));
	}
	let mut same_asset = config();
	same_asset.base = same_asset.quote;
	assert_eq!(
		h.try_apply(Input::MarketCreated {
			id: 0,
			config: same_asset,
			initial_price_ticks: 50,
			base_amount: 0,
			quote_amount: 0,
			base_credited: 0,
			quote_credited: 0,
		}),
		Err(LedgerError::InvalidMarket(0))
	);
	h.apply(created(50, 1, 1));
	assert_eq!(
		h.try_apply(created(50, 1, 1)),
		Err(LedgerError::MarketExists(0))
	);
}

/// The harness checks that the base credit is not kept when the quote credit overflows.
#[test]
fn market_created_credits_both_assets_or_none() {
	for full in [BASE, QUOTE] {
		let mut h = Harness::new();
		h.apply(Input::TreasurySet { account: TREASURY });
		h.deposit(TREASURY, full, u128::MAX);
		assert_eq!(
			h.try_apply(market_created(1, 1)),
			Err(LedgerError::Balance(BalanceError::Overflow))
		);
	}
}

#[test]
fn the_markets_and_the_fee_account_can_be_read() {
	let mut h = Harness::new();
	assert_eq!(h.ledger.fee_account(), None);
	assert_eq!(h.ledger.markets().count(), 0);
	h.apply(Input::TreasurySet { account: TREASURY });
	h.apply(Input::FeeAccountSet { account: FEES });
	h.list(3);
	h.list(0);
	assert_eq!(h.ledger.fee_account(), Some(FEES));
	assert!(h.ledger.markets().eq([(0, &config()), (3, &config())]));
}

#[test]
fn market_updated_changes_the_rules_but_not_the_units() {
	let mut h = Harness::listed();
	let mut update = config();
	update.taker_fee_bps = 30;
	update.enabled = false;
	let updated = |id, config| Input::MarketUpdated { id, config };
	assert_eq!(h.apply(updated(0, update)), Step::default());
	assert_eq!(h.ledger.market(0), Some(&update));
	let moved = [
		MarketConfig {
			base: AssetKind::Asset(2),
			..update
		},
		MarketConfig {
			quote: AssetKind::Asset(2),
			..update
		},
		MarketConfig {
			tick_size: 1,
			..update
		},
		MarketConfig {
			lot_size: 1,
			..update
		},
	];
	for config in moved {
		assert_eq!(
			h.try_apply(updated(0, config)),
			Err(LedgerError::MarketChanged(0))
		);
	}
	let invalid = MarketConfig {
		max_open_orders: 0,
		..update
	};
	assert_eq!(
		h.try_apply(updated(0, invalid)),
		Err(LedgerError::InvalidMarket(0))
	);
	assert_eq!(
		h.try_apply(updated(5, update)),
		Err(LedgerError::UnknownMarket(5))
	);
}

#[test]
fn deposits_credit_available() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 70);
	h.deposit(acct(1), QUOTE, 30);
	assert_eq!(h.ledger.available(&acct(1), QUOTE), 100);
	assert_eq!(h.ledger.available(&acct(1), BASE), 0);
	assert_eq!(h.ledger.available(&acct(2), QUOTE), 0);
}

#[test]
fn frozen_ends_only_with_a_new_epoch() {
	let mut h = Harness::listed();
	assert_eq!(h.ledger.epoch(), 0);
	assert_eq!(h.ledger.mode(), EngineMode::Active);
	for (mode, after) in [
		(EngineMode::Draining, EngineMode::Draining),
		(EngineMode::Active, EngineMode::Active),
		(EngineMode::Frozen, EngineMode::Frozen),
		(EngineMode::Active, EngineMode::Frozen),
		(EngineMode::Draining, EngineMode::Frozen),
		(EngineMode::Active, EngineMode::Frozen),
		(EngineMode::Frozen, EngineMode::Frozen),
	] {
		h.apply(Input::ModeChanged { mode });
		assert_eq!(h.ledger.mode(), after);
	}
	h.apply(Input::Unfrozen {
		epoch: 1,
		ledger: vec![],
	});
	assert_eq!(h.ledger.mode(), EngineMode::Active);
}

#[test]
fn state_hash_tracks_state() {
	let mut a = Harness::listed();
	let mut b = Harness::listed();
	assert_eq!(a.ledger.state_hash(), b.ledger.state_hash());
	a.deposit(acct(1), QUOTE, 5);
	b.deposit(acct(1), QUOTE, 6);
	assert_ne!(a.ledger.state_hash(), b.ledger.state_hash());
	b = Harness::listed();
	b.deposit(acct(1), QUOTE, 5);
	assert_eq!(a.ledger.state_hash(), b.ledger.state_hash());
}

pub(super) fn marker(number: u32, inputs: u32) -> Input {
	Input::ChainBlock {
		number,
		hash: [number as u8; 32],
		timestamp_ms: 6_000 * u64::from(number),
		inputs,
	}
}

fn cursor(h: &Harness) -> ChainCursor {
	h.ledger.chain_cursor().expect("a marker set the cursor")
}

#[test]
fn marker_sets_cursor_and_inputs_count_up() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 10);
	// Before the first marker nothing is counted.
	assert_eq!(h.ledger.chain_cursor(), None);
	h.apply(Input::ChainBlock {
		number: 5,
		hash: [7; 32],
		timestamp_ms: 30_000,
		inputs: 2,
	});
	let start = ChainCursor {
		number: 5,
		hash: [7; 32],
		timestamp_ms: 30_000,
		expected: 2,
		seen: 0,
	};
	assert_eq!(h.ledger.chain_cursor(), Some(start));
	assert!(!start.is_complete());
	h.deposit(acct(1), QUOTE, 10);
	assert_eq!(cursor(&h).seen, 1);
	assert!(!cursor(&h).is_complete());
	h.apply(Input::TreasurySet { account: TREASURY });
	assert_eq!(cursor(&h), ChainCursor { seen: 2, ..start });
	assert!(cursor(&h).is_complete());
}

#[test]
fn user_records_do_not_count() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 10_000);
	h.apply(marker(3, 2));
	h.deposit(acct(1), QUOTE, 1);
	assert_eq!(cursor(&h).seen, 1);
	h.place(limit(acct(1), Side::Buy, 50, 2, 1));
	h.apply(Input::CancelOrder(CancelOrder {
		account: acct(1),
		market: 0,
		target: CancelTarget::Nonce(1),
		signer: Signer::Account,
	}));
	assert_eq!(cursor(&h).seen, 1);
	h.deposit(acct(1), QUOTE, 1);
	assert!(cursor(&h).is_complete());
}

#[test]
fn next_marker_requires_complete_cursor() {
	let mut h = Harness::listed();
	h.apply(marker(5, 2));
	h.deposit(acct(1), QUOTE, 1);
	assert_eq!(
		h.try_apply(marker(6, 0)),
		Err(LedgerError::ChainBlockIncomplete {
			number: 5,
			expected: 2,
			seen: 1
		})
	);
	h.deposit(acct(1), QUOTE, 1);
	h.apply(marker(6, 0));
	assert_eq!(cursor(&h).number, 6);
}

#[test]
fn marker_numbers_strictly_increase() {
	let mut h = Harness::listed();
	h.apply(marker(5, 0));
	assert!(cursor(&h).is_complete());
	assert_eq!(
		h.try_apply(marker(5, 0)),
		Err(LedgerError::ChainBlockOutOfOrder { last: 5, got: 5 })
	);
	assert_eq!(
		h.try_apply(marker(4, 1)),
		Err(LedgerError::ChainBlockOutOfOrder { last: 5, got: 4 })
	);
	h.apply(marker(9, 1));
	assert_eq!(
		cursor(&h),
		ChainCursor {
			number: 9,
			hash: [9; 32],
			timestamp_ms: 54_000,
			expected: 1,
			seen: 0
		}
	);
}

#[test]
fn extra_chain_input_is_unexpected() {
	let mut h = Harness::listed();
	h.apply(marker(5, 2));
	h.deposit(acct(1), QUOTE, 1);
	h.apply(Input::FeeAccountSet { account: FEES });
	assert_eq!(
		h.try_apply(Input::Deposited {
			who: acct(1),
			asset: QUOTE,
			amount: 1
		}),
		Err(LedgerError::UnexpectedChainInput { number: 5 })
	);
	// A marker with no inputs is complete at once: any chain input after it is unexpected.
	h.apply(marker(6, 0));
	assert_eq!(
		h.try_apply(Input::WithdrawRejected { id: 0 }),
		Err(LedgerError::UnexpectedChainInput { number: 6 })
	);
}

#[test]
fn a_failed_chain_input_is_not_counted() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, u128::MAX);
	h.apply(marker(5, 1));
	assert_eq!(
		h.try_apply(Input::Deposited {
			who: acct(1),
			asset: QUOTE,
			amount: 1
		}),
		Err(LedgerError::Balance(BalanceError::Overflow))
	);
	assert_eq!(cursor(&h).seen, 0);
}

#[test]
fn withdraw_rejected_and_batch_settled_only_move_the_cursor() {
	let settled = Input::BatchSettled {
		epoch: 0,
		batch_id: 1,
		seq_end: 4,
	};
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 10_000);
	let available = h.ledger.available.clone();
	h.apply(marker(8, 2));
	assert_eq!(h.apply(Input::WithdrawRejected { id: 3 }), Step::default());
	assert_eq!(cursor(&h).seen, 1);
	assert_eq!(h.apply(settled.clone()), Step::default());
	assert!(cursor(&h).is_complete());
	assert_eq!(h.ledger.available, available);
	// Without a marker they apply the same way and count nothing.
	let mut plain = Harness::listed();
	assert_eq!(
		plain.apply(Input::WithdrawRejected { id: 3 }),
		Step::default()
	);
	assert_eq!(plain.apply(settled), Step::default());
	assert_eq!(plain.ledger.chain_cursor(), None);
}

#[test]
fn an_input_that_needs_a_freeze_is_refused_without_one() {
	let who = acct(1);
	let inputs = [
		Input::EmergencyWithdrawn {
			who,
			asset: QUOTE,
			amount: 1,
		},
		Input::Unfrozen {
			epoch: 1,
			ledger: vec![],
		},
	];
	let mut h = Harness::listed();
	h.deposit(who, QUOTE, 10_000);
	h.apply(marker(1, 1));
	let seq = h.ledger.last_seq() + 1;
	for input in inputs {
		assert_eq!(
			h.try_apply(input.clone()),
			Err(LedgerError::NotFrozen),
			"{input:?}"
		);
	}
	// None of them took the seq or counted as the block's input.
	h.deposit(who, QUOTE, 1);
	assert_eq!(h.ledger.last_seq(), seq);
	assert!(cursor(&h).is_complete());
}
