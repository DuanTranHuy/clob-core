//! Stop orders on the paths where the engine cancels on its own initiative, and in the
//! snapshot.

use super::{
	stops::{funded, locked, placed, queue, stop},
	*,
};
use crate::{
	decode_snapshot, encode_snapshot, Balance, CancelOrder, CancelReason, CancelTarget,
	RejectReason, StopKind,
};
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
fn emergency_withdraw_cancels_stops_locking_asset() {
	let mut h = funded();
	let buy = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
	);
	let sell = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 1, 2),
	);
	let queued = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Market, 60, 0, 1, 3),
	);
	queue(&mut h, queued);
	let other = placed(
		&mut h,
		stop(acct(2), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
	);
	let order = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 45, 1, 4));
	h.freeze();
	let outputs = h.apply(Input::EmergencyWithdrawn {
		who: acct(1),
		asset: QUOTE,
		amount: 1_000_000,
	});
	// Everything of the account that locks quote, newest first; the base stop stays.
	assert_eq!(
		outputs,
		vec![
			Output::OrderCancelled {
				order_id: order,
				account: acct(1),
				market: 0,
				remaining_lots: 1,
				reason: CancelReason::Emergency
			},
			stop_cancelled(queued, 1, CancelReason::Emergency),
			stop_cancelled(buy, 1, CancelReason::Emergency),
		]
	);
	assert_eq!(h.engine.balance(&acct(1), QUOTE), Balance::default());
	assert_eq!(locked(&h, 1, BASE), 100);
	assert!(h.engine.triggered.is_empty());
	assert_eq!(
		h.engine.open_stops().map(|s| s.id).collect::<Vec<_>>(),
		[sell, other]
	);
	assert!(locked(&h, 2, QUOTE) > 0);
}

#[test]
fn withdraw_cancels_stops_to_free_funds() {
	let mut h = Harness::listed();
	h.deposit(acct(1), BASE, 300);
	let old = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Market, 45, 0, 1, 1),
	);
	let new = placed(
		&mut h,
		stop(acct(1), Side::Sell, StopKind::Limit, 44, 43, 2, 2),
	);
	assert_eq!(locked(&h, 1, BASE), 300);
	// 200 short: the newest stop frees it, the older one stays.
	let outputs = h.apply(Input::WithdrawRequested {
		id: 1,
		who: acct(1),
		asset: BASE,
		amount: 200,
	});
	assert_eq!(
		outputs,
		vec![
			stop_cancelled(new, 1, CancelReason::Withdraw),
			Output::WithdrawAnswered {
				id: 1,
				account: acct(1),
				asset: BASE,
				requested: 200,
				paid: 200
			},
		]
	);
	assert_eq!(
		h.engine.balance(&acct(1), BASE),
		Balance {
			available: 0,
			locked: 100
		}
	);
	assert!(h.engine.stop(old).is_some());
}

#[test]
fn unfreeze_cancels_stops() {
	let mut h = funded();
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
	);
	let queued = placed(
		&mut h,
		stop(acct(2), Side::Sell, StopKind::Market, 45, 0, 1, 1),
	);
	queue(&mut h, queued);
	h.freeze();
	// Frozen: the stops wait, still holding their locks.
	assert_eq!(h.engine.open_stops().count(), 2);
	let outputs = h.apply(Input::Unfrozen {
		epoch: 1,
		ledger: vec![(acct(1), QUOTE, 5_000)],
	});
	assert_eq!(outputs, vec![Output::EpochReset { epoch: 1 }]);
	assert_eq!(h.engine.open_stops().count(), 0);
	assert!(h.engine.stops_by_trigger.is_empty());
	assert!(h.engine.triggered.is_empty());
	assert!(h.engine.by_account.is_empty() && h.engine.by_nonce.is_empty());
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 0);
	assert_eq!(
		h.engine.balance(&acct(1), QUOTE),
		Balance {
			available: 5_000,
			locked: 0
		}
	);
	assert_eq!(h.engine.balance(&acct(2), BASE), Balance::default());
	// The old stop is gone, and the new epoch takes stops again.
	let outputs = h.apply(Input::CancelOrder(CancelOrder {
		account: acct(1),
		market: 0,
		target: CancelTarget::Nonce(1),
		signer: Signer::Account,
	}));
	assert!(matches!(
		outputs.as_slice(),
		[Output::CancelRejected { .. }]
	));
	placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2),
	);
}

#[test]
fn disabled_market_cancels_stops() {
	let mut h = funded();
	let order = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 45, 1, 1));
	let pending = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2),
	);
	let queued = placed(
		&mut h,
		stop(acct(2), Side::Sell, StopKind::Market, 45, 0, 1, 1),
	);
	queue(&mut h, queued);
	// An update that leaves the market enabled touches nothing.
	let outputs = h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			taker_fee_bps: 30,
			..config()
		},
	});
	assert!(outputs.is_empty());
	assert_eq!(h.engine.open_stops().count(), 2);
	let disabled = MarketConfig {
		enabled: false,
		..config()
	};
	let outputs = h.apply(Input::MarketUpdated {
		id: 0,
		config: disabled,
	});
	let rejected = |stop_id, n| Output::StopRejected {
		stop_id,
		account: acct(n),
		market: 0,
		reason: RejectReason::MarketDisabled,
	};
	assert_eq!(outputs, vec![rejected(pending, 1), rejected(queued, 2)]);
	assert_eq!(h.engine.open_stops().count(), 0);
	assert!(h.engine.stops_by_trigger.is_empty() && h.engine.triggered.is_empty());
	assert_eq!(locked(&h, 2, BASE), 0);
	// The resting order stays, as before, with its lock.
	assert!(h.engine.order(order).is_some());
	assert_eq!(locked(&h, 1, QUOTE), 450);
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 1);
	// Disabled again: nothing left to cancel.
	let outputs = h.apply(Input::MarketUpdated {
		id: 0,
		config: disabled,
	});
	assert!(outputs.is_empty());
	// No new stop on a disabled market.
	let outputs = h.apply(Input::PlaceStop(stop(
		acct(1),
		Side::Buy,
		StopKind::Limit,
		55,
		56,
		1,
		3,
	)));
	assert!(matches!(
		outputs.as_slice(),
		[Output::OrderRejected {
			reason: RejectReason::MarketDisabled,
			..
		}]
	));
}

#[test]
fn disabling_one_market_leaves_the_others_stops() {
	let mut h = funded();
	h.apply(Input::MarketCreated {
		id: 1,
		config: config(),
		initial_price_ticks: 50,
		base_amount: 0,
		quote_amount: 0,
		base_credited: 0,
		quote_credited: 0,
	});
	let here = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
	);
	let there = placed(
		&mut h,
		PlaceStop {
			market: 1,
			..stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 2)
		},
	);
	let outputs = h.apply(Input::MarketUpdated {
		id: 1,
		config: MarketConfig {
			enabled: false,
			..config()
		},
	});
	assert!(matches!(
		outputs.as_slice(),
		[Output::StopRejected { stop_id, market: 1, .. }] if *stop_id == there
	));
	assert!(h.engine.stop(here).is_some());
	assert_eq!(locked(&h, 1, QUOTE), h.engine.stop(here).unwrap().locked);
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
