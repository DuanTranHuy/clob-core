//! What the tests of stop orders in `stops_lifecycle` share. Everything else about stops is
//! covered in `matcher/tests/`.

use super::*;
use crate::{OrderId, PlaceStop, StopKind};

/// A stop on market 0 that never expires.
pub(super) fn stop(
	account: AccountId,
	side: Side,
	kind: StopKind,
	trigger_ticks: u64,
	price_ticks: u64,
	qty_lots: u64,
	nonce: u64,
) -> PlaceStop {
	PlaceStop {
		account,
		market: 0,
		side,
		kind,
		trigger_ticks,
		price_ticks,
		qty_lots,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	}
}

/// Market 0 at reference price 50; accounts 1 and 2 hold base and quote.
pub(super) fn funded() -> Harness {
	let mut h = Harness::listed();
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 1_000_000);
		h.deposit(acct(n), BASE, 100_000);
	}
	h
}

/// Places `stop` and returns its id. Panics unless it was placed.
pub(super) fn placed(h: &mut Harness, stop: PlaceStop) -> OrderId {
	let id = h.next_seq();
	let outputs = h.apply(Input::PlaceStop(stop));
	assert!(
		matches!(outputs.as_slice(), [Output::StopPlaced { stop }] if stop.id == id),
		"{outputs:?}"
	);
	id
}

/// Moves a pending stop to the triggered queue, as the trigger pass does.
pub(super) fn queue(h: &mut Harness, id: OrderId) {
	let stop = h.engine.stops[&id];
	let key = (stop.market, stop.side, stop.trigger_ticks, id);
	assert!(h.engine.stops_by_trigger.remove(&key).is_some());
	h.engine.triggered.push_back(id);
}

pub(super) fn locked(h: &Harness, n: u8, asset: AssetKind) -> u128 {
	h.engine.balance(&acct(n), asset).locked
}
