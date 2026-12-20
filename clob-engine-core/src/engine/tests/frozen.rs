use super::*;
use crate::{Balance, CancelReason, RejectReason};

#[test]
fn emergency_withdraw_needs_frozen_and_zeroes_the_asset() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.deposit(acct(1), BASE, 500);
	let buy = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	h.place(limit(acct(1), Side::Sell, 90, 1, 2));
	let emergency = Input::EmergencyWithdrawn {
		who: acct(1),
		asset: QUOTE,
		amount: 1_000,
	};
	assert_eq!(h.try_apply(emergency.clone()), Err(CoreError::NotFrozen));
	h.freeze();
	let outputs = h.apply(emergency);
	assert_eq!(
		outputs,
		vec![Output::OrderCancelled {
			order_id: buy,
			account: acct(1),
			market: 0,
			remaining_lots: 1,
			reason: CancelReason::Emergency
		}]
	);
	assert_eq!(h.engine.balance(&acct(1), QUOTE), Balance::default());
	assert_eq!(h.engine.balance(&acct(1), BASE).locked, 100);
}

#[test]
fn orders_are_not_active_while_frozen() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.freeze();
	// The pallet's `ModeChanged { Active }` before `Unfrozen` changes nothing.
	h.apply(Input::ModeChanged {
		mode: EngineMode::Active,
	});
	assert!(matches!(
		h.place(limit(acct(1), Side::Buy, 50, 1, 1)).as_slice(),
		[Output::OrderRejected {
			reason: RejectReason::NotActive,
			..
		}]
	));
	assert_eq!(h.engine.open_orders().count(), 0);
	assert_eq!(h.engine.balance(&acct(1), QUOTE).locked, 0);
}

#[test]
fn unfrozen_checks_mode_epoch_and_ledger_order() {
	let mut h = Harness::listed();
	let ledger = vec![(acct(1), QUOTE, 5)];
	assert_eq!(
		h.try_apply(Input::Unfrozen {
			epoch: 1,
			ledger: ledger.clone()
		}),
		Err(CoreError::NotFrozen)
	);
	h.freeze();
	assert_eq!(
		h.try_apply(Input::Unfrozen {
			epoch: 2,
			ledger: ledger.clone()
		}),
		Err(CoreError::WrongEpoch {
			expected: 1,
			got: 2
		})
	);
	let unsorted = vec![(acct(2), QUOTE, 5), (acct(1), QUOTE, 5)];
	assert_eq!(
		h.try_apply(Input::Unfrozen {
			epoch: 1,
			ledger: unsorted
		}),
		Err(CoreError::InvalidLedger)
	);
	let duplicate = vec![(acct(1), QUOTE, 5), (acct(1), QUOTE, 6)];
	assert_eq!(
		h.try_apply(Input::Unfrozen {
			epoch: 1,
			ledger: duplicate
		}),
		Err(CoreError::InvalidLedger)
	);
}

#[test]
fn unfrozen_resets_orders_and_rebuilds_balances_from_the_ledger() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	h.apply(Input::WithdrawRequested {
		id: 1,
		who: acct(1),
		asset: QUOTE,
		amount: 100,
	});
	h.freeze();
	let outputs = h.apply(Input::Unfrozen {
		epoch: 1,
		ledger: vec![(acct(1), QUOTE, 700), (acct(2), BASE, 3)],
	});
	assert_eq!(outputs, vec![Output::EpochReset { epoch: 1 }]);
	assert_eq!(h.engine.epoch(), 1);
	assert_eq!(h.engine.mode(), EngineMode::Active);
	assert_eq!(h.engine.open_orders().count(), 0);
	assert!(h.engine.market(0).unwrap().book.is_empty());
	assert_eq!(h.engine.payout(1), None);
	assert_eq!(
		h.engine.balance(&acct(1), QUOTE),
		Balance {
			available: 700,
			locked: 0
		}
	);
	assert_eq!(h.engine.balance(&acct(2), BASE).available, 3);
	assert_eq!(h.engine.balances().iter().count(), 2);
	// Markets survive, and so does replay protection.
	assert_eq!(h.engine.market(0).unwrap().config, config());
	let replay = h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	assert!(matches!(
		replay[0],
		Output::OrderRejected {
			reason: RejectReason::NonceReused,
			..
		}
	));
}

/// `unfreeze` makes the pallet active at once, so a `deposit` or a `create_market` can run
/// later in the same block. Their events follow `Unfrozen`, and the core applies them on top
/// of its `ledger`. So `ledger` must be the `Ledger` as of the `Unfrozen` event:
/// an end-of-block `Ledger` would already hold them, and they would count twice.
#[test]
fn events_after_unfrozen_in_its_block_apply_on_top_of_its_ledger() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 700);
	h.freeze();
	// One block: `unfreeze`, then account 1 deposits 50 and the treasury lists market 1,
	// which credits it 10 base and 20 quote. As of `Unfrozen`, the `Ledger` holds 700
	// for account 1 and nothing for the treasury.
	h.apply(Input::Unfrozen {
		epoch: 1,
		ledger: vec![(acct(1), QUOTE, 700)],
	});
	h.deposit(acct(1), QUOTE, 50);
	h.apply(Input::MarketCreated {
		id: 1,
		config: config(),
		initial_price_ticks: 50,
		base_amount: 10,
		quote_amount: 20,
		base_credited: 10,
		quote_credited: 20,
	});
	// The engine now holds exactly the `Ledger` at the end of the block.
	let held: Vec<_> = h
		.engine
		.balances()
		.iter()
		.map(|((account, asset), balance)| (*account, *asset, balance.total().unwrap()))
		.collect();
	assert_eq!(
		held,
		vec![
			(acct(1), QUOTE, 750),
			(TREASURY, QUOTE, 20),
			(TREASURY, BASE, 10),
		]
	);
}
