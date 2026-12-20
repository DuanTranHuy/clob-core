use super::*;
use crate::{input::EngineMode, Balance, CancelOrder, CancelTarget, ChainCursor, Record};
use scale_codec::{Decode, Encode};

#[test]
fn seqs_must_be_contiguous_from_one() {
	let mut engine = Engine::default();
	let record = |seq, timestamp| Record {
		seq,
		timestamp,
		input: Input::TreasurySet { account: TREASURY },
	};
	assert_eq!(
		engine.apply(&record(2, 5)),
		Err(CoreError::SeqGap {
			expected: 1,
			got: 2
		})
	);
	assert_eq!(engine.apply(&record(1, 5)), Ok(vec![]));
	assert_eq!(
		engine.apply(&record(2, 4)),
		Err(CoreError::TimeWentBack { last: 5, got: 4 })
	);
	assert_eq!(engine.apply(&record(2, 5)), Ok(vec![]));
	assert_eq!(engine.last_seq(), 2);
}

#[test]
fn market_created_credits_treasury_and_sets_reference_price() {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
	h.apply(Input::FeeAccountSet { account: FEES });
	h.apply(market_created(900, 4_500));
	assert_eq!(h.engine.treasury(), Some(TREASURY));
	assert_eq!(h.engine.fee_account(), Some(FEES));
	let market = h.engine.market(0).unwrap();
	assert_eq!(market.config, config());
	assert_eq!(market.reference_price_ticks, 50);
	assert!(market.book.is_empty());
	assert_eq!(
		h.engine.balance(&TREASURY, BASE),
		Balance {
			available: 900,
			locked: 0
		}
	);
	assert_eq!(h.engine.balance(&TREASURY, QUOTE).available, 4_500);
}

#[test]
fn market_created_rejects_inconsistent_events() {
	let mut h = Harness::new();
	assert_eq!(
		h.try_apply(market_created(1, 1)),
		Err(CoreError::TreasuryUnset)
	);
	h.apply(Input::TreasurySet { account: TREASURY });
	let over_credited = Input::MarketCreated {
		id: 0,
		config: config(),
		initial_price_ticks: 50,
		base_amount: 10,
		quote_amount: 10,
		base_credited: 11,
		quote_credited: 10,
	};
	assert_eq!(h.try_apply(over_credited), Err(CoreError::InvalidMarket(0)));
	let zero_price = Input::MarketCreated {
		id: 0,
		config: config(),
		initial_price_ticks: 0,
		base_amount: 10,
		quote_amount: 10,
		base_credited: 10,
		quote_credited: 10,
	};
	assert_eq!(h.try_apply(zero_price), Err(CoreError::InvalidMarket(0)));
	h.apply(market_created(1, 1));
	assert_eq!(
		h.try_apply(market_created(1, 1)),
		Err(CoreError::MarketExists(0))
	);
}

#[test]
fn market_updated_changes_fees_and_enabled_only() {
	let mut h = Harness::listed();
	let mut update = config();
	update.taker_fee_bps = 30;
	update.enabled = false;
	h.apply(Input::MarketUpdated {
		id: 0,
		config: update,
	});
	assert_eq!(h.engine.market(0).unwrap().config, update);
	let mut moved = update;
	moved.lot_size = 1;
	assert_eq!(
		h.try_apply(Input::MarketUpdated {
			id: 0,
			config: moved
		}),
		Err(CoreError::MarketChanged(0))
	);
	assert_eq!(
		h.try_apply(Input::MarketUpdated {
			id: 5,
			config: update
		}),
		Err(CoreError::UnknownMarket(5))
	);
}

#[test]
fn deposits_credit_available() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 70);
	h.deposit(acct(1), QUOTE, 30);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).available, 100);
	assert_eq!(h.engine.balances().total_of(QUOTE), Some(100));
}

#[test]
fn frozen_waits_for_unfrozen() {
	let mut h = Harness::listed();
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	assert_eq!(h.engine.mode(), EngineMode::Draining);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Frozen,
	});
	h.apply(Input::ModeChanged {
		mode: EngineMode::Active,
	});
	assert_eq!(h.engine.mode(), EngineMode::Frozen);
}

#[test]
fn state_hash_tracks_state_and_survives_a_codec_roundtrip() {
	let mut a = Harness::listed();
	let mut b = Harness::listed();
	assert_eq!(a.engine.state_hash(), b.engine.state_hash());
	a.deposit(acct(1), QUOTE, 5);
	assert_ne!(a.engine.state_hash(), b.engine.state_hash());
	b.deposit(acct(1), QUOTE, 5);
	assert_eq!(a.engine.state_hash(), b.engine.state_hash());
	let decoded = Engine::decode(&mut &a.engine.encode()[..]).unwrap();
	assert_eq!(decoded, a.engine);
	assert_eq!(decoded.state_hash(), a.engine.state_hash());
}

fn marker(number: u32, inputs: u32) -> Input {
	Input::ChainBlock {
		number,
		hash: [number as u8; 32],
		timestamp_ms: 6_000 * u64::from(number),
		inputs,
	}
}

fn cursor(h: &Harness) -> ChainCursor {
	h.engine.chain_cursor().expect("a marker set the cursor")
}

#[test]
fn chain_inputs_before_any_marker_are_not_counted() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 10_000);
	h.deposit(acct(2), BASE, 1_000);
	h.place(limit(acct(1), Side::Buy, 50, 2, 1));
	h.apply(Input::CancelOrder(CancelOrder {
		account: acct(1),
		market: 0,
		target: CancelTarget::Nonce(1),
		signer: Signer::Account,
	}));
	let outputs = h.apply(Input::WithdrawRequested {
		id: 0,
		who: acct(2),
		asset: BASE,
		amount: 400,
	});
	assert!(matches!(
		outputs.as_slice(),
		[Output::WithdrawAnswered { paid: 400, .. }]
	));
	h.apply(Input::Withdrawn { id: 0 });
	assert_eq!(h.engine.chain_cursor(), None);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).available, 10_000);
	assert_eq!(h.engine.balance(&acct(2), BASE).available, 600);
}

#[test]
fn marker_sets_cursor_and_inputs_count_up() {
	let mut h = Harness::listed();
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
	assert_eq!(h.engine.chain_cursor(), Some(start));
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
		Err(CoreError::ChainBlockIncomplete {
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
		Err(CoreError::ChainBlockOutOfOrder { last: 5, got: 5 })
	);
	assert_eq!(
		h.try_apply(marker(4, 1)),
		Err(CoreError::ChainBlockOutOfOrder { last: 5, got: 4 })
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
		Err(CoreError::UnexpectedChainInput { number: 5 })
	);
	// A marker with no inputs is complete at once: any chain input after it is unexpected.
	h.apply(marker(6, 0));
	assert_eq!(
		h.try_apply(Input::WithdrawRejected { id: 0 }),
		Err(CoreError::UnexpectedChainInput { number: 6 })
	);
}

#[test]
fn withdraw_rejected_and_batch_settled_are_no_ops() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 10_000);
	h.deposit(acct(2), BASE, 1_000);
	h.place(limit(acct(1), Side::Buy, 50, 2, 1));
	let balances = h.engine.balances().clone();
	let orders: Vec<_> = h.engine.open_orders().copied().collect();
	h.apply(marker(8, 2));
	assert_eq!(h.apply(Input::WithdrawRejected { id: 3 }), vec![]);
	assert_eq!(cursor(&h).seen, 1);
	assert_eq!(
		h.apply(Input::BatchSettled {
			epoch: 0,
			batch_id: 1,
			seq_end: 4
		}),
		vec![]
	);
	assert!(cursor(&h).is_complete());
	assert_eq!(h.engine.balances(), &balances);
	assert_eq!(h.engine.open_orders().copied().collect::<Vec<_>>(), orders);
	// Without a marker they apply the same way and count nothing.
	let mut plain = Harness::listed();
	assert_eq!(plain.apply(Input::WithdrawRejected { id: 3 }), vec![]);
	assert_eq!(
		plain.apply(Input::BatchSettled {
			epoch: 0,
			batch_id: 1,
			seq_end: 4
		}),
		vec![]
	);
	assert_eq!(plain.engine.chain_cursor(), None);
}

#[test]
fn markets_iterates_in_id_order() {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
	for id in [3, 0, 1] {
		h.apply(Input::MarketCreated {
			id,
			config: config(),
			initial_price_ticks: 40 + u64::from(id),
			base_amount: 0,
			quote_amount: 0,
			base_credited: 0,
			quote_credited: 0,
		});
	}
	let listed: Vec<_> = h
		.engine
		.markets()
		.map(|(id, market)| (id, market.reference_price_ticks))
		.collect();
	assert_eq!(listed, vec![(0, 40), (1, 41), (3, 43)]);
	for (id, market) in h.engine.markets() {
		assert_eq!(Some(market), h.engine.market(id));
	}
	assert_eq!(Engine::default().markets().count(), 0);
}

#[test]
fn last_timestamp_tracks_records() {
	let mut engine = Engine::default();
	assert_eq!(engine.last_timestamp(), 0);
	let record = |seq, timestamp| Record {
		seq,
		timestamp,
		input: Input::TreasurySet { account: TREASURY },
	};
	engine.apply(&record(1, 5)).unwrap();
	assert_eq!(engine.last_timestamp(), 5);
	engine.apply(&record(2, 5)).unwrap();
	assert_eq!(engine.last_timestamp(), 5);
	engine.apply(&record(3, 9)).unwrap();
	assert_eq!(engine.last_timestamp(), 9);
	// A rejected record leaves it alone.
	assert!(engine.apply(&record(4, 8)).is_err());
	assert_eq!(engine.last_timestamp(), 9);
}
