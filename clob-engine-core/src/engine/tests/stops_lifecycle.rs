//! Stop orders in the snapshot.

use super::{
	stops::{funded, placed, queue, stop},
	*,
};
use crate::{decode_snapshot, encode_snapshot, CancelOrder, CancelReason, CancelTarget, StopKind};
use scale_codec::{Decode, Encode};

fn stop_cancelled(stop_id: u64, n: u8, reason: CancelReason) -> Output {
	Output::StopCancelled {
		stop_id,
		account: acct(n),
		market: 0,
		reason,
	}
}

#[test]
fn snapshot_roundtrip_keeps_stops_and_triggered() {
	let mut h = funded();
	let pending = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Market, 60, 0, 2, 1),
	);
	let queued = placed(
		&mut h,
		stop(acct(2), Side::Sell, StopKind::Limit, 45, 44, 1, 1),
	);
	queue(&mut h, queued);
	h.place(limit(acct(1), Side::Buy, 45, 1, 2));

	let decoded = Engine::decode(&mut &h.engine.encode()[..]).unwrap();
	assert_eq!(decoded, h.engine);

	let bytes = encode_snapshot(&h.engine);
	let snapshot = decode_snapshot(&bytes, h.engine.last_seq()).unwrap();
	let mut restored = snapshot.engine;
	assert_eq!(restored, h.engine);
	assert_eq!(restored.state_hash(), h.engine.state_hash());
	assert_eq!(restored.stop(pending), h.engine.stop(pending));
	assert_eq!(
		restored.triggered.iter().copied().collect::<Vec<_>>(),
		[queued]
	);
	assert_eq!(restored.stops_by_trigger.len(), 1);
	assert_eq!(restored.open_order_count(&acct(1), 0), 2);
	// The restored engine carries on exactly like the live one.
	let record = Record {
		seq: h.next_seq(),
		timestamp: h.now,
		input: Input::CancelOrder(CancelOrder {
			account: acct(2),
			market: 0,
			target: CancelTarget::Id(queued),
			signer: Signer::Account,
		}),
	};
	let outputs = restored.apply(&record).unwrap();
	assert_eq!(outputs, h.engine.clone().apply(&record).unwrap());
	assert_eq!(outputs, vec![stop_cancelled(queued, 2, CancelReason::User)]);
	assert!(restored.triggered.is_empty());

	// The state hash covers stops and the queue.
	let mut without_queue = h.engine.clone();
	without_queue.triggered.clear();
	assert_ne!(without_queue.state_hash(), h.engine.state_hash());
}
