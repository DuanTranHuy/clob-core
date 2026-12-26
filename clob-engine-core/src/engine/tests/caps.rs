use super::*;
use crate::{CancelOrder, CancelTarget};
use scale_codec::{Decode, Encode};

const CAP: u32 = 2;

/// Market 0 capped at `CAP` resting orders per account; accounts 1 and 2 are funded.
fn capped() -> Harness {
	let mut h = Harness::listed();
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			max_open_orders: CAP,
			// These tests are about the cap; sells at 41 would be outside the band.
			band_up_bps: 0,
			band_down_bps: 0,
			..config()
		},
	});
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 100_000);
		h.deposit(acct(n), BASE, 100_000);
	}
	h
}

/// Fills the cap with two resting buys by account 1 at prices 40 and 41.
fn full(h: &mut Harness) {
	h.place(limit(acct(1), Side::Buy, 40, 1, 1));
	h.place(limit(acct(1), Side::Buy, 41, 1, 2));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), CAP);
}

#[test]
fn cap_frees_slot_after_fill_or_cancel() {
	let mut h = capped();
	let first = h.next_seq();
	full(&mut h);
	// Cancel frees one slot.
	h.apply(Input::CancelOrder(CancelOrder {
		account: acct(1),
		market: 0,
		target: CancelTarget::Id(first),
		signer: Signer::Account,
	}));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 1);
	h.place(limit(acct(1), Side::Buy, 39, 1, 3));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), CAP);
	// A full fill frees one too: account 2 sells into the best bid (41).
	h.place(limit(acct(2), Side::Sell, 41, 1, 1));
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 1);
	let outputs = h.place(limit(acct(1), Side::Buy, 38, 1, 4));
	assert!(matches!(outputs.last(), Some(Output::OrderRested { .. })));
}

#[test]
fn open_order_count_survives_snapshot_restore() {
	let mut h = capped();
	full(&mut h);
	let restored = Engine::decode(&mut &h.engine.encode()[..]).expect("decodes");
	assert_eq!(restored.open_order_count(&acct(1), 0), CAP);
	assert_eq!(restored.state_hash(), h.engine.state_hash());
}
