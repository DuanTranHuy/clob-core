//! What happens to the funds that come with a `Message::Amend`, which legs it closes, and the
//! amends that are errors.

use super::{
	amend::{amend, base, funded, placed, quote, reject_reason, resting},
	*,
};
use crate::{input::EngineMode, BalanceError, RejectReason};

#[test]
fn amend_sweeps_the_unused_asset_back() {
	let mut h = funded();
	placed(&mut h, limit(acct(1), Side::Buy, 48, 2, 1));
	placed(&mut h, limit(acct(2), Side::Sell, 52, 2, 1));

	// The buy needs only the difference in quote; the base comes back untouched.
	let applied = h.send_amend(amend(acct(1), 1, 49, 3, 2), base(3), quote(49, 3));
	assert_eq!(reject_reason(&applied.outputs), None);
	assert_eq!(
		applied.returns,
		[
			credit(acct(1), QUOTE, quote(48, 2)),
			credit(acct(1), BASE, base(3)),
		]
	);
	// The sell needs only base, and at the same size not even that.
	let applied = h.send_amend(amend(acct(2), 1, 53, 2, 2), base(2), quote(53, 2));
	assert_eq!(reject_reason(&applied.outputs), None);
	assert_eq!(
		applied.returns,
		[
			credit(acct(2), QUOTE, quote(53, 2)),
			credit(acct(2), BASE, base(2)),
		]
	);
	// A smaller order needs nothing, and what it frees joins the refund in one credit.
	let applied = h.send_amend(amend(acct(1), 1, 49, 1, 3), base(1), quote(49, 1));
	assert_eq!(reject_reason(&applied.outputs), None);
	assert_eq!(
		applied.returns,
		[
			credit(acct(1), QUOTE, quote(49, 3)),
			credit(acct(1), BASE, base(1)),
		]
	);
}

#[test]
fn rejected_amend_refunds_everything() {
	let mut h = funded();
	let post_only = PlaceOrder {
		tif: TimeInForce::PostOnly,
		..limit(acct(1), Side::Buy, 48, 2, 1)
	};
	let id = placed(&mut h, post_only);
	placed(&mut h, limit(acct(2), Side::Sell, 52, 1, 1));
	let ok = amend(acct(1), 1, 49, 3, 2);
	let check = |h: &Harness, amend: Amend, funds: (u128, u128), reason| {
		let mut h = h.clone();
		let before = h.balances();
		let applied = h.send_amend(amend, funds.0, funds.1);
		assert_eq!(
			applied.outputs,
			[Output::AmendRejected {
				account: acct(1),
				market: 0,
				order_nonce: amend.order_nonce,
				nonce: amend.nonce,
				reason,
			}]
		);
		// No leg closes, and an asset that did not come does not go back.
		let refunds: Vec<_> = [(QUOTE, funds.1), (BASE, funds.0)]
			.into_iter()
			.filter(|(_, amount)| *amount > 0)
			.map(|(asset, amount)| credit(acct(1), asset, amount))
			.collect();
		assert_eq!(applied.returns, refunds, "{amend:?}");
		assert_eq!(h.balances(), before, "{amend:?}");
		assert_eq!(resting(&h, id), Some((48, 2)), "{amend:?}");
	};
	let funds = (300, 1_470);
	for (amend, reason) in [
		(
			Amend {
				order_nonce: 9,
				..ok
			},
			RejectReason::UnknownOrder,
		),
		(Amend { qty_lots: 0, ..ok }, RejectReason::InvalidOrder),
		(
			Amend {
				price_ticks: 56,
				..ok
			},
			RejectReason::PriceOutOfBand,
		),
		(
			Amend {
				price_ticks: 52,
				..ok
			},
			RejectReason::WouldCross,
		),
	] {
		check(&h, amend, funds, reason);
	}
	// The order holds 960 quote and needs 1_470, so 510 must come with the amend.
	check(&h, ok, (300, 509), RejectReason::InsufficientBalance);
	check(&h, ok, (300, 0), RejectReason::InsufficientBalance);
	let applied = h.clone().send_amend(ok, 0, 510);
	assert_eq!(reject_reason(&applied.outputs), None);
	assert_eq!(applied.returns, []);

	// The ledger checked these too, but they may have changed in between.
	let mut other = h.clone();
	other.matcher.fee_account = None;
	check(&other, ok, funds, RejectReason::FeeAccountUnset);
	other.apply(MatcherInput::MarketUpdated {
		id: 0,
		config: MarketConfig {
			enabled: false,
			..config()
		},
	});
	check(&other, ok, funds, RejectReason::MarketDisabled);
	other.apply(MatcherInput::ModeChanged {
		mode: EngineMode::Draining,
	});
	check(&other, ok, funds, RejectReason::NotActive);
}

/// The harness checks after every record that the open legs are the resting orders; this pins
/// what the matcher reports.
#[test]
fn an_amend_closes_a_leg_only_when_an_order_is_gone() {
	let legs = |applied: &Applied| -> Vec<Return> {
		let closed = |returned: &&Return| matches!(returned, Return::Closed { .. });
		applied.returns.iter().filter(closed).copied().collect()
	};
	let mut h = funded();
	placed(&mut h, limit(acct(1), Side::Buy, 48, 5, 1));
	// In place, and off the book and back on it.
	for (price, qty, nonce) in [(48, 4, 2), (49, 4, 3)] {
		let applied = h.send_amend(amend(acct(1), 1, price, qty, nonce), 0, quote(price, qty));
		assert_eq!(legs(&applied), []);
	}
	// Half filled it rests again, so only the maker's leg closes.
	placed(&mut h, limit(acct(2), Side::Sell, 52, 2, 1));
	let applied = h.send_amend(amend(acct(1), 1, 52, 4, 4), 0, quote(52, 4));
	assert_eq!(legs(&applied), [closed(acct(2), 1)]);
	// Its own order in the way is cancelled, and it rests again.
	placed(&mut h, limit(acct(1), Side::Sell, 54, 1, 5));
	let applied = h.send_amend(amend(acct(1), 1, 54, 2, 6), 0, quote(54, 2));
	assert_eq!(legs(&applied), [closed(acct(1), 1)]);
	// Filled whole it is gone too.
	placed(&mut h, limit(acct(3), Side::Sell, 55, 2, 1));
	let applied = h.send_amend(amend(acct(1), 1, 55, 2, 7), 0, quote(55, 2));
	assert_eq!(legs(&applied), [closed(acct(1), 1), closed(acct(3), 1)]);
	assert_eq!(h.matcher.open_orders().count(), 0);
}

/// The message names no asset, so without the market nobody could say what to refund.
#[test]
fn an_amend_in_an_unlisted_market_is_an_error() {
	let mut h = funded();
	let amend = Amend {
		market: 7,
		..amend(acct(1), 1, 48, 1, 2)
	};
	let input = message(
		h.next_seq(),
		Message::Amend {
			amend,
			base: 1,
			quote: 1,
		},
	);
	assert_eq!(h.try_apply(input), Err(MatcherError::UnknownMarket(7)));
}

/// `try_apply` checks that an error changes nothing, so neither asset may stay behind when the
/// other does not fit.
#[test]
fn an_amend_attaches_both_assets_or_neither() {
	let mut h = funded();
	placed(&mut h, limit(acct(1), Side::Buy, 48, 1, 1));
	placed(&mut h, limit(acct(1), Side::Sell, 52, 1, 2));
	for (base, quote) in [(1, u128::MAX), (u128::MAX, 1)] {
		let amend = amend(acct(1), 1, 49, 1, 3);
		let input = message(h.next_seq(), Message::Amend { amend, base, quote });
		assert_eq!(
			h.try_apply(input),
			Err(MatcherError::Balance(BalanceError::Overflow))
		);
	}
}
