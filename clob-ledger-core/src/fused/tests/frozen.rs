//! Frozen mode and the epoch that ends it, through both halves.

use super::{
	stops::{placed, stop},
	*,
};
use clob_engine_core::{CancelOrder, CancelTarget, OrderId};

impl Harness {
	/// Moves to `Draining`, then `Frozen`, as the pallet does.
	fn freeze(&mut self) {
		for mode in [EngineMode::Draining, EngineMode::Frozen] {
			self.apply(Input::ModeChanged { mode });
		}
	}

	/// What account `n` has free, and what the matcher holds for it.
	fn has(&self, n: u8, asset: AssetKind) -> (u128, u128) {
		let free = self.fused.ledger().available(&acct(n), asset);
		(free, self.fused.matcher().held(&acct(n), asset))
	}

	/// Every balance as `(account, asset, free, held)`.
	fn all(&self) -> Vec<(AccountId, AssetKind, u128, u128)> {
		self.fused.balances().collect()
	}
}

fn emergency(n: u8, asset: AssetKind) -> Input {
	Input::EmergencyWithdrawn {
		who: acct(n),
		asset,
		// Not read: the pallet pays out all there is.
		amount: 1,
	}
}

/// Accounts 3 and 4, funded here, trade one lot at `price_ticks`.
fn trade_at(h: &mut Harness, price_ticks: u64, nonce: u64) {
	h.deposit(acct(3), QUOTE, 10_000);
	h.deposit(acct(4), BASE, 100);
	h.place(limit(acct(3), Side::Buy, price_ticks, 1, nonce));
	let outputs = h.place(limit(acct(4), Side::Sell, price_ticks, 1, nonce));
	assert!(outputs
		.iter()
		.any(|output| matches!(output, Output::Fill(fill) if fill.price_ticks == price_ticks)));
}

/// 0.2.1 also cancelled what locked the asset. Here that waits for the epoch reset, which drops
/// it anyway, a stop that was already triggered included.
#[test]
fn emergency_withdraw_needs_frozen_and_zeroes_only_the_free_balance() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 3_000);
	h.deposit(acct(1), BASE, 500);
	h.deposit(acct(2), QUOTE, 70);
	let buy = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 48, 1, 1));
	let sell = h.next_seq();
	h.place(limit(acct(1), Side::Sell, 55, 1, 2));
	let waits = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 3),
	);
	let queued = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 52, 53, 1, 4),
	);
	trade_at(&mut h, 52, 1);
	assert!(h.fused.is_triggered(queued));
	assert_eq!(
		h.try_apply(emergency(1, QUOTE)),
		Err(LedgerError::NotFrozen.into())
	);
	h.apply(Input::ModeChanged {
		mode: EngineMode::Draining,
	});
	assert_eq!(
		h.try_apply(emergency(1, QUOTE)),
		Err(LedgerError::NotFrozen.into())
	);
	h.freeze();
	assert_eq!(h.has(1, QUOTE), (3_000 - 1_570, 480 + 560 + 530));
	assert_eq!(h.apply(emergency(1, QUOTE)), []);
	assert_eq!(h.has(1, QUOTE), (0, 1_570));
	assert_eq!(h.has(1, BASE), (400, 100));
	assert_eq!(h.has(2, QUOTE), (70, 0));
	assert_eq!(h.open_ids(), [buy, sell]);
	assert!(h.fused.stop(waits).is_some());
	// The triggered stop still waits, and a turn does not run it.
	assert_eq!(h.apply(Input::RunTriggeredStop), []);
	assert!(h.fused.is_triggered(queued));
	assert_eq!(h.fused.triggered_len(), 1);
	assert_eq!(h.fused.ledger().open_legs(&acct(1), 0), 4);
	// Again, with nothing left.
	assert_eq!(h.apply(emergency(1, QUOTE)), []);
	assert_eq!(h.has(1, QUOTE), (0, 1_570));
	h.apply(Input::Unfrozen {
		epoch: 1,
		ledger: vec![(acct(1), BASE, 500), (acct(2), QUOTE, 70)],
	});
	assert_eq!(
		h.all(),
		[(acct(1), BASE, 500, 0), (acct(2), QUOTE, 70, 0)],
		"the reset takes what the orders held"
	);
	assert_eq!(h.fused.ledger().open_legs(&acct(1), 0), 0);
}

/// A cancel frees what an order held although the chain paid that money out, and a request then
/// gets some of it. Neither outlives the freeze.
#[test]
fn what_a_cancel_frees_after_an_emergency_withdrawal_ends_with_the_epoch() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 3_000);
	h.deposit(acct(1), BASE, 500);
	h.deposit(acct(2), QUOTE, 70);
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	h.freeze();
	h.apply(emergency(1, QUOTE));
	assert_eq!(h.has(1, QUOTE), (0, 500));
	let outputs = h.apply(Input::CancelOrder(CancelOrder {
		account: acct(1),
		market: 0,
		target: CancelTarget::Nonce(1),
		signer: Signer::Account,
	}));
	assert!(matches!(
		outputs.as_slice(),
		[Output::OrderCancelled { .. }]
	));
	assert_eq!(h.has(1, QUOTE), (500, 0));
	let outputs = h.apply(Input::WithdrawRequested {
		id: 9,
		who: acct(1),
		asset: QUOTE,
		amount: 200,
	});
	assert!(matches!(
		outputs.as_slice(),
		[Output::WithdrawAnswered { paid: 200, .. }]
	));
	assert!(h.fused.ledger().payout(9).is_some());
	assert_eq!(h.has(1, QUOTE), (300, 0));
	h.apply(Input::Unfrozen {
		epoch: 1,
		ledger: vec![(acct(1), BASE, 500), (acct(2), QUOTE, 70)],
	});
	assert_eq!(
		h.all(),
		[(acct(1), BASE, 500, 0), (acct(2), QUOTE, 70, 0)],
		"exactly the chain's entries"
	);
	assert_eq!(h.fused.ledger().payout(9), None);
}

/// After an emergency withdrawal the chain no longer has the money that the account's order
/// holds. No mode change may let the order trade.
#[test]
fn an_order_whose_money_left_never_trades() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 500);
	h.deposit(acct(2), BASE, 100);
	let old = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	h.freeze();
	h.apply(emergency(1, QUOTE));
	for mode in [EngineMode::Draining, EngineMode::Active] {
		h.apply(Input::ModeChanged { mode });
		assert_eq!(h.fused.ledger().mode(), EngineMode::Frozen);
		assert_eq!(h.fused.matcher().mode(), EngineMode::Frozen);
	}
	let outputs = h.place(limit(acct(2), Side::Sell, 50, 1, 1));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::NotActive));
	assert_eq!(h.open_ids(), [old]);
	assert_eq!(h.has(2, BASE), (100, 0));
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
	let outputs = h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	assert_eq!(reject_reason(&outputs), Some(RejectReason::NotActive));
	assert_eq!(h.fused.matcher().open_orders().count(), 0);
	assert_eq!(h.has(1, QUOTE), (1_000, 0));
}

/// `try_apply` checks that each refusal changes nothing.
#[test]
fn unfrozen_checks_mode_epoch_and_ledger_order() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	let unsorted = vec![(acct(2), QUOTE, 5), (acct(1), QUOTE, 5)];
	let duplicate = vec![(acct(1), QUOTE, 5), (acct(1), QUOTE, 6)];
	let refused = |h: &mut Harness, epoch, ledger: &Vec<_>, error: LedgerError| {
		let ledger = ledger.clone();
		assert_eq!(
			h.try_apply(Input::Unfrozen { epoch, ledger }),
			Err(error.into())
		);
	};
	// The mode comes first, then the epoch, then the order.
	refused(&mut h, 2, &unsorted, LedgerError::NotFrozen);
	h.freeze();
	for got in [0, 2] {
		let wrong = LedgerError::WrongEpoch { expected: 1, got };
		refused(&mut h, got, &unsorted, wrong);
	}
	refused(&mut h, 1, &unsorted, LedgerError::InvalidLedger);
	refused(&mut h, 1, &duplicate, LedgerError::InvalidLedger);
	assert_eq!(h.fused.ledger().epoch(), 0);
	assert_eq!(h.fused.ledger().mode(), EngineMode::Frozen);
	// The next epoch is one more again.
	for epoch in [1, 2] {
		h.apply(Input::Unfrozen {
			epoch,
			ledger: vec![],
		});
		h.freeze();
	}
	let wrong = LedgerError::WrongEpoch {
		expected: 3,
		got: 2,
	};
	refused(&mut h, 2, &vec![], wrong);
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
	assert!(h.fused.ledger().payout(1).is_some());
	h.freeze();
	let outputs = h.apply(Input::Unfrozen {
		epoch: 1,
		// The chain lists no zero; one would not be kept.
		ledger: vec![
			(acct(1), QUOTE, 700),
			(acct(2), QUOTE, 0),
			(acct(2), BASE, 3),
		],
	});
	assert_eq!(outputs, vec![Output::EpochReset { epoch: 1 }]);
	assert_eq!(h.fused.ledger().epoch(), 1);
	assert_eq!(h.fused.ledger().mode(), EngineMode::Active);
	assert_eq!(h.fused.matcher().open_orders().count(), 0);
	assert!(h.fused.matcher().market(0).unwrap().book.is_empty());
	assert_eq!(h.fused.ledger().payout(1), None);
	assert_eq!(h.fused.ledger().open_legs(&acct(1), 0), 0);
	assert_eq!(h.all(), [(acct(1), QUOTE, 700, 0), (acct(2), BASE, 3, 0)]);
	// Both halves trade again.
	let id = h.next_seq();
	h.place(limit(acct(1), Side::Buy, 50, 1, 2));
	assert_eq!(h.open_ids(), [id]);
	assert_eq!(h.has(1, QUOTE), (200, 500));
}

#[test]
fn unfrozen_drops_stops_and_the_queue() {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.deposit(acct(2), BASE, 100);
	let pending = placed(
		&mut h,
		stop(acct(1), Side::Buy, StopKind::Limit, 55, 56, 1, 1),
	);
	let queued = placed(
		&mut h,
		stop(acct(2), Side::Sell, StopKind::Market, 45, 0, 1, 1),
	);
	trade_at(&mut h, 45, 1);
	assert!(h.fused.is_triggered(queued));
	h.freeze();
	// Frozen: the stops wait, still holding their locks, and no turn runs one.
	assert_eq!(h.apply(Input::RunTriggeredStop), []);
	let waiting: Vec<OrderId> = h.fused.open_stops().map(|stop| stop.id).collect();
	assert_eq!(waiting, [pending, queued]);
	let outputs = h.apply(Input::Unfrozen {
		epoch: 1,
		ledger: vec![(acct(1), QUOTE, 5_000)],
	});
	assert_eq!(outputs, vec![Output::EpochReset { epoch: 1 }]);
	assert_eq!(h.fused.open_stops().count(), 0);
	assert_eq!(
		(h.fused.has_triggered(), h.fused.triggered_len()),
		(false, 0)
	);
	assert_eq!(h.fused.matcher().open_order_count(&acct(1), 0), 0);
	assert_eq!(h.all(), [(acct(1), QUOTE, 5_000, 0)]);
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
fn markets_reference_prices_and_nonce_windows_survive() {
	let mut h = Harness::listed();
	trade_at(&mut h, 52, 1);
	let agent_id = [7; 32];
	h.apply(Input::ApproveAgent(crate::ApproveAgent {
		account: acct(3),
		key_type: 1,
		agent_id,
		expiry: 1_000_000,
		nonce: 2,
		agent_key: [7; 65],
	}));
	h.freeze();
	h.apply(Input::Unfrozen {
		epoch: 1,
		ledger: vec![(acct(3), QUOTE, 9_000), (acct(4), BASE, 200)],
	});
	let market = h.fused.matcher().market(0).unwrap();
	assert_eq!(
		(market.config, market.reference_price_ticks),
		(config(), 52)
	);
	assert_eq!(h.fused.ledger().market(0), Some(&config()));
	assert_eq!(h.fused.ledger().treasury(), Some(TREASURY));
	// Replay protection outlives the epoch.
	let replay = h.place(limit(acct(3), Side::Buy, 50, 1, 1));
	assert_eq!(reject_reason(&replay), Some(RejectReason::NonceReused));
	// So do the grants, and the band is still around 52: a buy at 57 is inside it only there.
	let by_agent = PlaceOrder {
		signer: Signer::Agent(agent_id),
		..limit(acct(3), Side::Buy, 57, 1, 3)
	};
	let id = h.next_seq();
	h.place(by_agent);
	assert_eq!(h.open_ids(), [id]);
	// The fee account still gets the fees.
	h.place(limit(acct(4), Side::Sell, 57, 1, 2));
	assert_eq!(h.fused.total(&FEES, QUOTE), Some(2));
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
	// The split now holds exactly the `Ledger` at the end of the block.
	assert_eq!(
		h.all(),
		[
			(acct(1), QUOTE, 750, 0),
			(TREASURY, QUOTE, 20, 0),
			(TREASURY, BASE, 10, 0),
		]
	);
}
