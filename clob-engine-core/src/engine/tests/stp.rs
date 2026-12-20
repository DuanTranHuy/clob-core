use super::*;
use crate::{
	BatchBuilder, BatchLimits, CancelReason, Fill, PlaceOrder, RejectReason, TimeInForce,
	MAX_FILLS_PER_ORDER,
};

/// Market 0 (reference 50, band 10%, cap 2_000); accounts 1 and 2 hold plenty of both assets.
fn funded() -> Harness {
	let mut h = Harness::listed();
	h.apply(Input::MarketUpdated {
		id: 0,
		config: MarketConfig {
			max_open_orders: 2_000,
			..config()
		},
	});
	for n in [1, 2] {
		h.deposit(acct(n), QUOTE, 10_000_000);
		h.deposit(acct(n), BASE, 10_000_000);
	}
	h
}

fn fills(outputs: &[Output]) -> Vec<Fill> {
	outputs
		.iter()
		.filter_map(|o| match o {
			Output::Fill(fill) => Some(fill.clone()),
			_ => None,
		})
		.collect()
}

fn self_cancels(outputs: &[Output]) -> Vec<u64> {
	outputs
		.iter()
		.filter_map(|o| match o {
			Output::OrderCancelled {
				order_id,
				reason: CancelReason::SelfTrade,
				..
			} => Some(*order_id),
			_ => None,
		})
		.collect()
}

fn reference(h: &Harness) -> u64 {
	h.engine.market(0).expect("market 0").reference_price_ticks
}

#[test]
fn stp_cancels_resting_own_order_and_continues() {
	let mut h = funded();
	let own = h.place(limit(acct(1), Side::Sell, 50, 2, 1));
	let Some(Output::OrderAccepted {
		order_id: own_id, ..
	}) = own.first()
	else {
		panic!("accepted");
	};
	let own_id = *own_id;
	h.place(limit(acct(2), Side::Sell, 51, 2, 1));
	let base_before = h.engine.balance(&acct(1), BASE);
	assert_eq!(base_before.locked, 200);
	let fees_before = h.engine.balance(&FEES, BASE);

	let outputs = h.place(limit(acct(1), Side::Buy, 51, 2, 2));

	assert_eq!(self_cancels(&outputs), vec![own_id]);
	// The own maker's cancel is the normal cancel output, before any fill.
	assert!(matches!(
		outputs.get(1),
		Some(Output::OrderCancelled {
			remaining_lots: 2,
			market: 0,
			..
		})
	));
	let traded = fills(&outputs);
	assert_eq!(traded.len(), 1);
	assert_eq!(traded[0].maker, acct(2));
	assert_eq!(traded[0].taker, acct(1));
	assert_eq!(traded[0].price_ticks, 51);
	// The maker lock is released: nothing locked on the base side, the lots are back.
	let base_after = h.engine.balance(&acct(1), BASE);
	assert_eq!(base_after.locked, 0);
	// Bought 2 lots (200 base, less the 20 bps taker fee in base) and got the 200 lock back.
	assert_eq!(
		base_after.available,
		10_000_000 + 200 - traded[0].buyer_fee()
	);
	// The self-cancel itself paid no fee.
	assert_eq!(
		h.engine.balance(&FEES, BASE).available - fees_before.available,
		traded[0].buyer_fee()
	);
	assert_eq!(h.engine.open_orders().count(), 0);
}

#[test]
fn stp_not_counted_in_fill_limit() {
	let mut h = funded();
	let own = MAX_FILLS_PER_ORDER as u64 + 76;
	for nonce in 1..=own {
		h.place(limit(acct(1), Side::Sell, 50, 1, nonce));
	}
	for nonce in 1..=MAX_FILLS_PER_ORDER as u64 {
		h.place(limit(acct(2), Side::Sell, 51, 1, nonce));
	}
	let outputs = h.place(limit(
		acct(1),
		Side::Buy,
		51,
		MAX_FILLS_PER_ORDER as u64,
		own + 1,
	));
	assert_eq!(self_cancels(&outputs).len() as u64, own);
	assert_eq!(fills(&outputs).len(), MAX_FILLS_PER_ORDER);
	assert!(!outputs.iter().any(|o| matches!(
		o,
		Output::OrderCancelled {
			reason: CancelReason::FillLimit,
			..
		}
	)));
	assert_eq!(h.engine.open_orders().count(), 0);
}

#[test]
fn stp_does_not_move_reference_price() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 52, 1, 1));
	assert_eq!(reference(&h), 50);
	let outputs = h.place(limit(acct(1), Side::Buy, 52, 1, 2));
	assert_eq!(self_cancels(&outputs).len(), 1);
	assert!(fills(&outputs).is_empty());
	assert_eq!(reference(&h), 50);
	// The taker then rests, since nothing was filled.
	assert!(matches!(outputs.last(), Some(Output::OrderRested { .. })));
}

#[test]
fn post_only_crossing_own_order_rejected_would_cross() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 50, 1, 1));
	let post = PlaceOrder {
		tif: TimeInForce::PostOnly,
		..limit(acct(1), Side::Buy, 50, 1, 2)
	};
	let outputs = h.place(post);
	assert!(matches!(
		outputs.as_slice(),
		[Output::OrderRejected {
			reason: RejectReason::WouldCross,
			..
		}]
	));
	// The account's own order stays.
	assert_eq!(h.engine.open_order_count(&acct(1), 0), 1);
}

#[test]
fn stp_market_order_against_only_own_orders_unfilled() {
	let mut h = funded();
	h.place(limit(acct(1), Side::Sell, 50, 2, 1));
	let outputs = h.place(market(acct(1), Side::Buy, 2, 2));
	assert_eq!(self_cancels(&outputs).len(), 1);
	assert!(fills(&outputs).is_empty());
	assert!(matches!(
		outputs.last(),
		Some(Output::OrderCancelled {
			remaining_lots: 2,
			reason: CancelReason::Unfilled,
			..
		})
	));
	assert_eq!(h.engine.open_orders().count(), 0);
	assert_eq!(h.engine.balance(&acct(1), BASE).locked, 0);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).locked, 0);
}

#[test]
fn batch_builder_sees_no_delta_for_a_self_cancel() {
	let mut h = funded();
	let mut builder = BatchBuilder::new(0, 0, h.seq);
	let placed = h.place(limit(acct(1), Side::Sell, 50, 1, 1));
	let crossed = h.place(limit(acct(1), Side::Buy, 50, 1, 2));
	assert_eq!(self_cancels(&crossed).len(), 1);
	for (offset, outputs) in [placed, crossed].iter().enumerate() {
		let seq = builder.next_seq() + offset as u64;
		let record = Record {
			seq,
			timestamp: 0,
			input: Input::TreasurySet { account: TREASURY },
		};
		builder.observe(&record, outputs).expect("observed");
	}
	let batches = builder
		.build(BatchLimits {
			max_deltas: 10_000,
			max_withdrawals: 256,
		})
		.expect("built");
	assert!(batches.iter().all(|b| b.deltas.is_empty()));
}
