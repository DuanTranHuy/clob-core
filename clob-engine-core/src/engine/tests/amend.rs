//! What `matcher/tests/amend.rs` cannot check yet: decoding a book that an amend reordered.

use super::*;
use crate::{Amend, Fill, OrderId};

/// Market 0 (reference 50, band 10%); accounts 1 to 3 hold plenty of both assets.
fn funded() -> Harness {
	let mut h = Harness::listed();
	for n in [1, 2, 3] {
		h.deposit(acct(n), QUOTE, 10_000_000);
		h.deposit(acct(n), BASE, 10_000_000);
	}
	h
}

/// Places `order`, which must be accepted, and returns its id.
fn placed(h: &mut Harness, order: PlaceOrder) -> OrderId {
	match h.place(order).first() {
		Some(Output::OrderAccepted { order_id, .. }) => *order_id,
		other => panic!("not accepted: {other:?}"),
	}
}

fn makers(outputs: &[Output]) -> Vec<(OrderId, u64)> {
	outputs
		.iter()
		.filter_map(|o| match o {
			Output::Fill(Fill {
				maker_order,
				qty_lots,
				..
			}) => Some((*maker_order, *qty_lots)),
			_ => None,
		})
		.collect()
}

#[test]
fn amended_book_survives_an_encode_roundtrip() {
	use scale_codec::{Decode, Encode};

	let mut h = funded();
	let first = placed(&mut h, limit(acct(1), Side::Sell, 50, 2, 1));
	let second = placed(&mut h, limit(acct(2), Side::Sell, 50, 2, 1));
	h.apply(Input::Amend(Amend {
		account: acct(1),
		market: 0,
		order_nonce: 1,
		price_ticks: 50,
		qty_lots: 4,
		nonce: 2,
		expiry: u64::MAX,
		signer: Signer::Account,
	}));

	let restored = Engine::decode(&mut &h.engine.encode()[..]).expect("decodes");
	assert_eq!(restored, h.engine);
	h.engine = restored;
	let taken = h.place(limit(acct(3), Side::Buy, 50, 3, 1));
	assert_eq!(makers(&taken), vec![(second, 2), (first, 1)]);
}
