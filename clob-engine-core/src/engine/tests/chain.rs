use super::*;
use crate::{input::EngineMode, CancelOrder, CancelTarget, ChainCursor};
use scale_codec::{Decode, Encode};

#[test]
fn market_created_sets_reference_price() {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
	h.apply(market_created(900, 4_500));
	let market = h.engine.market(0).unwrap();
	assert_eq!(market.config, config());
	assert_eq!(market.reference_price_ticks, 50);
	assert!(market.book.is_empty());
}

#[test]
fn market_created_rejects_inconsistent_events() {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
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
