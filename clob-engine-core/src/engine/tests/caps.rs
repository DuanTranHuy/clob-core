use super::*;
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
fn open_order_count_survives_snapshot_restore() {
	let mut h = capped();
	full(&mut h);
	let restored = Engine::decode(&mut &h.engine.encode()[..]).expect("decodes");
	assert_eq!(restored.open_order_count(&acct(1), 0), CAP);
	assert_eq!(restored.state_hash(), h.engine.state_hash());
}
