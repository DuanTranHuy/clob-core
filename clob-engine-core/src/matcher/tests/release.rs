//! `Message::ReleaseFor`: which orders and stops it cancels, where it stops, and what it returns.

use super::{
	stops::{open_stop_ids, placed, stop},
	triggers::{queue, queue_of},
	*,
};
use crate::{input::EngineMode, CancelReason, OrderId, StopKind};

const WITHDRAWAL: u64 = 9;
const RELEASED: Return = Return::Released {
	withdraw_id: WITHDRAWAL,
};

impl Harness {
	fn release(&mut self, account: AccountId, asset: AssetKind, need: u128) -> Applied {
		let release = Message::ReleaseFor {
			withdraw_id: WITHDRAWAL,
			account,
			asset,
			need,
		};
		self.apply(message(self.seq + 1, release))
	}

	/// Places a limit order and returns its id.
	fn rest(&mut self, order: PlaceOrder) -> OrderId {
		let id = self.next_seq();
		self.place(order);
		assert!(self.matcher.order(id).is_some(), "{order:?} rests");
		id
	}

	fn open_ids(&self) -> Vec<OrderId> {
		self.matcher.open_orders().map(|order| order.id).collect()
	}
}

fn order_cancelled(order_id: OrderId, market: MarketId, remaining_lots: u64) -> Output {
	Output::OrderCancelled {
		order_id,
		account: acct(1),
		market,
		remaining_lots,
		reason: CancelReason::Withdraw,
	}
}

fn stop_cancelled(stop_id: OrderId) -> Output {
	Output::StopCancelled {
		stop_id,
		account: acct(1),
		market: 0,
		reason: CancelReason::Withdraw,
	}
}

#[test]
fn a_release_stops_at_the_order_that_covers_the_need() {
	// Newest first the buys lock 470, 480, and 490.
	for (need, cancelled, freed) in [
		(0, 0, 0),
		(1, 1, 470),
		(470, 1, 470),
		(471, 2, 950),
		(950, 2, 950),
		(951, 3, 1_440),
		(1_440, 3, 1_440),
		(1_441, 3, 1_440),
		(u128::MAX, 3, 1_440),
	] {
		let mut h = funded();
		let ids = [49, 48, 47].map(|price| h.rest(limit(acct(1), Side::Buy, price, 1, price)));
		// Neither locks quote of account 1.
		let sell = h.rest(limit(acct(1), Side::Sell, 53, 1, 1));
		let other = h.rest(limit(acct(2), Side::Buy, 46, 1, 1));
		let applied = h.release(acct(1), QUOTE, need);
		let newest_first = ids.iter().rev().take(cancelled);
		let expected: Vec<_> = newest_first.map(|id| order_cancelled(*id, 0, 1)).collect();
		assert_eq!(applied.outputs, expected, "{need}");
		let mut returns = vec![];
		if cancelled > 0 {
			returns.push(credit(acct(1), QUOTE, freed));
			returns.push(closed(acct(1), cancelled as u32));
		}
		returns.push(RELEASED);
		assert_eq!(applied.returns, returns, "{need}");
		let mut left = ids[..3 - cancelled].to_vec();
		left.extend([sell, other]);
		assert_eq!(h.open_ids(), left, "{need}");
	}
}

#[test]
fn a_release_finds_the_asset_on_either_side_of_every_market() {
	let mut h = funded();
	// Market 1 sells asset 2 for BASE, so its buys lock what the sells of market 0 lock.
	let config = MarketConfig {
		base: AssetKind::Asset(2),
		quote: BASE,
		..config()
	};
	h.apply(market_created(1, config));
	h.deposit(acct(1), AssetKind::Asset(2), 100);
	let sell = h.rest(limit(acct(1), Side::Sell, 53, 1, 1));
	h.rest(limit(acct(1), Side::Buy, 47, 1, 2));
	let in_market_1 = |side, price, nonce| PlaceOrder {
		market: 1,
		..limit(acct(1), side, price, 2, nonce)
	};
	let buy = h.rest(in_market_1(Side::Buy, 47, 3));
	h.rest(PlaceOrder {
		qty_lots: 1,
		..in_market_1(Side::Sell, 53, 4)
	});
	let applied = h.release(acct(1), BASE, 941);
	assert_eq!(
		applied.outputs,
		[order_cancelled(buy, 1, 2), order_cancelled(sell, 0, 1)]
	);
	let in_1 = Return::Closed {
		account: acct(1),
		market: 1,
		legs: 1,
	};
	assert_eq!(
		applied.returns,
		[
			credit(acct(1), BASE, 1_040),
			closed(acct(1), 1),
			in_1,
			RELEASED
		]
	);
	assert_eq!(h.held(acct(1), BASE), 0);
	assert_eq!(h.matcher.open_orders().count(), 2);
}

#[test]
fn a_release_takes_pending_and_queued_stops_too() {
	let mut h = funded();
	let sell_stop =
		|n, price, nonce| stop(acct(n), Side::Sell, StopKind::Limit, price, price, 1, nonce);
	let oldest = placed(&mut h, sell_stop(1, 45, 1));
	let queued = placed(&mut h, sell_stop(1, 46, 2));
	let others = placed(&mut h, sell_stop(2, 46, 1));
	queue(&mut h, queued);
	queue(&mut h, others);
	let order = h.rest(limit(acct(1), Side::Sell, 53, 1, 3));
	let pending = placed(&mut h, sell_stop(1, 44, 4));
	let applied = h.release(acct(1), BASE, 300);
	assert_eq!(
		applied.outputs,
		[
			stop_cancelled(pending),
			order_cancelled(order, 0, 1),
			stop_cancelled(queued)
		]
	);
	assert_eq!(
		applied.returns,
		[credit(acct(1), BASE, 300), closed(acct(1), 3), RELEASED]
	);
	assert_eq!(open_stop_ids(&h), [oldest, others]);
	assert_eq!(queue_of(&h), [others]);
}

#[test]
fn a_release_with_nothing_to_cancel_still_answers() {
	let mut h = funded();
	h.rest(limit(acct(1), Side::Buy, 47, 1, 1));
	for (account, asset) in [
		(acct(1), BASE),
		(acct(2), QUOTE),
		(acct(1), AssetKind::Asset(9)),
	] {
		let applied = h.release(account, asset, 1);
		assert_eq!(applied.outputs, []);
		assert_eq!(applied.returns, [RELEASED]);
	}
	assert_eq!(h.matcher.open_orders().count(), 1);
}

/// The fees that are due leave with the same record. They are not part of what was released,
/// even if the fee account is the one that withdraws.
#[test]
fn a_release_frees_what_is_left_of_an_order_and_counts_no_fees() {
	let mut h = funded();
	h.deposit(FEES, QUOTE, 940);
	let of_fees = h.rest(limit(FEES, Side::Buy, 47, 1, 1));
	let newer = h.rest(limit(FEES, Side::Buy, 47, 1, 2));
	let sell = h.rest(limit(acct(1), Side::Sell, 50, 3, 1));
	h.place(limit(acct(2), Side::Buy, 50, 2, 1));
	let accrued = h.matcher.accrued(&FEES, QUOTE);
	assert!(accrued > 0);
	let applied = h.release(acct(1), BASE, 1);
	assert_eq!(applied.outputs, [order_cancelled(sell, 0, 1)]);
	assert_eq!(
		applied.returns,
		[credit(acct(1), BASE, 100), closed(acct(1), 1), RELEASED]
	);
	// The next interval pays the fees out.
	h.now += 1_000;
	let applied = h.release(FEES, QUOTE, 470 + accrued);
	let ids: Vec<_> = applied
		.outputs
		.iter()
		.map(|output| match output {
			Output::OrderCancelled { order_id, .. } => *order_id,
			other => panic!("{other:?}"),
		})
		.collect();
	assert_eq!(ids, [newer, of_fees]);
	assert!(applied
		.returns
		.contains(&credit(FEES, QUOTE, 940 + accrued)));
	assert_eq!(applied.returns.last(), Some(&RELEASED));
}

#[test]
fn a_release_works_in_every_mode() {
	for mode in [EngineMode::Active, EngineMode::Draining, EngineMode::Frozen] {
		let mut h = funded();
		let id = h.rest(limit(acct(1), Side::Buy, 47, 1, 1));
		h.apply(MatcherInput::ModeChanged { mode });
		let applied = h.release(acct(1), QUOTE, 1);
		assert_eq!(applied.outputs, [order_cancelled(id, 0, 1)], "{mode:?}");
	}
}
