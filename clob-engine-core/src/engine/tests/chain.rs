use super::*;
use crate::{CancelOrder, CancelTarget, ChainCursor};
use scale_codec::{Decode, Encode};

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
