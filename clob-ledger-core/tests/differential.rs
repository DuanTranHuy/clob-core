//! The ledger and the matcher joined, against the published engine 0.2.1. Any difference
//! outside the one `common/ops.rs` excludes, the one `same_answer` accepts, and the one
//! `common/skips.rs` bounds, which lasts from an emergency withdrawal to the next epoch, is a bug in
//! the split.

mod common;

use clob_engine_core::{
	lock::stop_lock, AccountId, BatchBuilder, BatchLimits, FeeInterval, FillCap, Output, PlaceStop,
	RejectReason, Side, Signer, StopKind,
};
use clob_engine_core_v02 as v02;
use clob_ledger_core::{
	decode_fused_snapshot, encode_fused_snapshot, observe, Fused, FusedError, Input, Payout,
	Record, RevokeAgent,
};
use clob_primitives::{AssetKind, MarketConfig, MarketId, WithdrawId};
use common::{
	acct, assert_locks_match_orders, config, market_created,
	op::Case,
	ops::{
		accounts, amend_case, any_case, epoch_case, prompt_fee_amend_case, prompt_fee_case,
		prompt_fee_epoch_case, prompt_fee_stop_case, prompt_fee_withdraw_case, stop_case,
		withdraw_case, MARKETS,
	},
	oracle::Oracle,
	skips::Skips,
	FEES, QUOTE, TREASURY,
};
use proptest::prelude::*;
use scale_codec::Encode;
use std::collections::{BTreeMap, BTreeSet};

/// Random journals per property.
const CASES: u32 = 256;
/// Every this many records [`compare`] goes on from a snapshot. The journals are random, so the
/// states it falls on are too.
const RESTORE_EVERY: u64 = 7;
/// `withdraw_blocks` of every run.
const WITHDRAW_BLOCKS: u32 = 20;

/// `(free, held)` by account and asset.
type Balances = BTreeMap<(AccountId, AssetKind), (u128, u128)>;

fn settings(case: &Case) -> (FillCap, FeeInterval) {
	(
		FillCap::new(case.fill_cap).expect("a valid cap"),
		FeeInterval::new(case.fee_interval_ms).expect("a valid interval"),
	)
}

fn new_fused(case: &Case) -> Fused {
	let (cap, interval) = settings(case);
	Fused::new(cap, interval, WITHDRAW_BLOCKS)
}

/// `fused` read back from a snapshot.
fn restored(case: &Case, fused: &Fused) -> Result<Fused, TestCaseError> {
	let (bytes, seq) = (
		encode_fused_snapshot(fused).expect("whole"),
		fused.ledger().last_seq(),
	);
	let (cap, interval) = settings(case);
	decode_fused_snapshot(&bytes, seq, cap, interval, WITHDRAW_BLOCKS).map_err(TestCaseError::fail)
}

fn balances(fused: &Fused) -> Balances {
	fused
		.balances()
		.map(|(account, asset, available, held)| ((account, asset), (available, held)))
		.collect()
}

/// Checks `cancel_rejection` and `cancel_all_rejection` against what `record` did to `before`:
/// they give the rejection it answers, or `None` when it does not reject. A rejected cancel
/// changes nothing, so it leaves what a record that does nothing leaves.
fn check_prediction(
	before: &Fused,
	after: &Fused,
	record: &Record,
	answer: &Result<Vec<Output>, FusedError>,
) -> Result<(), TestCaseError> {
	let predicted = match &record.input {
		Input::CancelOrder(cancel) => before.cancel_rejection(record.timestamp, cancel),
		Input::CancelAll(cancel) => before.cancel_all_rejection(record.timestamp, cancel),
		_ => return Ok(()),
	};
	let Some(rejection) = predicted else {
		let rejected = answer.as_ref().is_ok_and(|outputs| {
			let rejects = |output: &Output| matches!(output, Output::CancelRejected { .. });
			outputs.iter().any(rejects)
		});
		prop_assert!(!rejected, "not predicted: {:?} at {:?}", answer, record);
		return Ok(());
	};
	prop_assert_eq!(answer, &Ok(vec![rejection]), "{:?}", record);
	// An agent without a grant may do nothing, but time moves on and may pay out fees.
	let nothing = Record {
		input: Input::RevokeAgent(RevokeAgent {
			account: acct(0),
			agent_id: [0; 32],
			nonce: 0,
			signer: Signer::Agent([u8::MAX; 32]),
		}),
		..*record
	};
	let mut idle = before.clone();
	prop_assert!(idle.apply(&nothing).is_ok());
	prop_assert!(after.ledger() == idle.ledger(), "{:?}", record);
	prop_assert!(after.balances().eq(idle.balances()), "{:?}", record);
	let (ours, theirs) = (after.matcher().open_orders(), idle.matcher().open_orders());
	prop_assert!(ours.eq(theirs), "{:?}", record);
	prop_assert!(after.open_stops().eq(idle.open_stops()), "{:?}", record);
	Ok(())
}

/// An answer that refuses `stop` for `reason`.
fn refusal(stop: &PlaceStop, reason: RejectReason) -> Result<String, String> {
	let refused = Output::OrderRejected {
		account: stop.account,
		nonce: stop.nonce,
		reason,
	};
	Ok(format!("{:?}", [refused]))
}

/// What is wrong with the lock of the stop that `record` places, if anything, on 0.2.1's state
/// from before the record: it does not fit `u128`, or the free balance does not cover it.
fn lock_fault(before: &Oracle, record: &Record) -> Option<RejectReason> {
	let Input::PlaceStop(stop) = &record.input else {
		return None;
	};
	let config = before.market_config(stop.market)?;
	let Some((asset, lock)) = stop_lock(&config, stop) else {
		return Some(RejectReason::Overflow);
	};
	let short = lock > before.available(&stop.account, asset);
	short.then_some(RejectReason::InsufficientBalance)
}

/// Whether the split's answer to `record` is right, given 0.2.1's. They must be equal, but for
/// a stop that fails the trigger or the cap check and whose lock fails too, for `lock_fault`:
/// 0.2.1 names the first and the split the second, since its ledger checks the lock before the
/// matcher sees the stop.
fn same_answer(
	record: &Record,
	lock_fault: Option<RejectReason>,
	ours: &Result<String, String>,
	theirs: &Result<String, String>,
) -> bool {
	let (Input::PlaceStop(stop), Some(fault)) = (&record.input, lock_fault) else {
		return ours == theirs;
	};
	let first = [
		RejectReason::StopWouldTrigger,
		RejectReason::TooManyOpenOrders,
	];
	ours == theirs
		|| first.map(|reason| refusal(stop, reason)).contains(theirs)
			&& *ours == refusal(stop, fault)
}

/// Checks that the same stops wait to run on both sides. That they run in the same order shows
/// in the outputs.
fn check_triggered(
	fused: &Fused,
	oracle: &Oracle,
	skips: &Skips,
	record: &Record,
) -> Result<(), TestCaseError> {
	if skips.is_empty() {
		let (has, len) = (oracle.has_triggered(), oracle.triggered_len());
		prop_assert_eq!(fused.has_triggered(), has, "after {:?}", record);
		prop_assert_eq!(fused.triggered_len(), len, "after {:?}", record);
	}
	let ours = fused
		.open_stops()
		.filter(|stop| fused.is_triggered(stop.id) && !skips.account(&stop.account))
		.map(|stop| (stop.id, stop.account));
	let mut theirs = oracle.queued();
	theirs.retain(|(_, account)| !skips.account(account));
	prop_assert_eq!(ours.collect::<Vec<_>>(), theirs, "after {:?}", record);
	Ok(())
}

/// Checks that the same payouts are open on both sides, but for the skipped requests, and that no
/// request at all waits: the release is part of the record that asked for it.
fn check_withdrawals(
	fused: &Fused,
	oracle: &Oracle,
	requests: &BTreeSet<WithdrawId>,
	skips: &Skips,
	record: &Record,
) -> Result<(), TestCaseError> {
	for id in requests {
		prop_assert_eq!(fused.ledger().waiting(*id), None, "after {:?}", record);
		if !skips.request(*id) {
			let ours = fused.ledger().payout(*id).copied();
			prop_assert_eq!(ours, oracle.payout(*id), "{} after {:?}", id, record);
		}
	}
	Ok(())
}

/// Applies `record`. A refusal must come from the ledger and change nothing, and the answer to
/// a cancel must be the one predicted.
fn apply(fused: &mut Fused, record: &Record) -> Result<Result<Vec<Output>, String>, TestCaseError> {
	let before = fused.clone();
	let answer = fused.apply(record);
	check_prediction(&before, fused, record, &answer)?;
	match answer {
		Ok(outputs) => Ok(Ok(outputs)),
		Err(FusedError::Ledger(error)) => {
			prop_assert!(*fused == before, "{:?} changed something", record);
			Ok(Err(format!("{error:?}")))
		}
		Err(error) => Err(TestCaseError::fail(format!("{error:?} at {record:?}"))),
	}
}

/// Runs both sides and compares answers and totals after every record, but for what an emergency
/// withdrawal lets differ until the next epoch ([`Skips`]). Now and then our side goes on from a
/// snapshot. `also` compares the
/// balances further, ours first.
fn compare(case: &Case, also: impl Fn(&Balances, &Balances) -> bool) -> Result<(), TestCaseError> {
	let mut fused = new_fused(case);
	let mut oracle = Oracle::new(case.fill_cap);
	let mut requests = BTreeSet::new();
	let mut skips = Skips::default();
	case.play(|record| {
		let answer = apply(&mut fused, record)?;
		if answer.is_ok() {
			skips.note(record);
		}
		let answer = answer.map(|outputs| skips.text(&outputs));
		let fault = lock_fault(&oracle, record);
		let expected = oracle.apply_except(record, &skips);
		prop_assert!(
			same_answer(record, fault, &answer, &expected),
			"ours: {:?}\n0.2.1: {:?}\n{:?}",
			answer,
			expected,
			record
		);
		check_triggered(&fused, &oracle, &skips, record)?;
		if let Input::WithdrawRequested { id, .. } = record.input {
			requests.insert(id);
		}
		check_withdrawals(&fused, &oracle, &requests, &skips, record)?;
		let (mut ours, mut theirs) = (balances(&fused), oracle.balances());
		for side in [&mut ours, &mut theirs] {
			side.retain(|(account, _), _| !skips.account(account));
		}
		// Neither side lists a zero, so equal keys are every key either side knows.
		prop_assert!(
			ours.keys().eq(theirs.keys()),
			"{:?}\n{:?}\n{:?}",
			ours,
			theirs,
			record
		);
		for ((account, asset), (available, locked)) in &theirs {
			prop_assert_eq!(
				fused.total(account, *asset),
				available.checked_add(*locked),
				"{:?} {:?} after {:?}",
				account,
				asset,
				record
			);
		}
		prop_assert!(
			also(&ours, &theirs),
			"{:?}\n{:?}\n{:?}",
			ours,
			theirs,
			record
		);
		if record.seq % RESTORE_EVERY == 0 {
			let copy = restored(case, &fused)?;
			prop_assert!(copy == fused, "a snapshot after {:?}", record);
			fused = copy;
		}
		Ok(answer.is_ok())
	})
}

/// Builds batches from both sides of `case` and compares them after every record. The chain
/// settles what is pending every `SETTLE_EVERY` records, so a new epoch finds records that it has
/// not settled. After an emergency withdrawal nothing is compared until that epoch ([`Skips`]).
fn compare_batches(case: &Case) -> Result<(), TestCaseError> {
	const SETTLE_EVERY: u64 = 7;
	let mut fused = new_fused(case);
	let mut oracle = Oracle::new(case.fill_cap);
	let mut ours = BatchBuilder::new(0, 0, 0);
	let mut theirs = v02::BatchBuilder::new(0, 0, 0);
	let mut skips = Skips::default();
	let mut last_batch_id = 0;
	case.play(|record| {
		oracle.apply_and_observe(record, &mut theirs);
		let Ok(outputs) = apply(&mut fused, record)? else {
			return Ok(false);
		};
		skips.note(record);
		prop_assert_eq!(observe(&mut ours, record, &outputs), Ok(()));
		prop_assert_eq!(ours.pending(), theirs.pending(), "after {:?}", record);
		if skips.is_empty() {
			let built = ours.build(BatchLimits {
				max_deltas: 24,
				max_withdrawals: 2,
			});
			let expected = theirs.build(v02::BatchLimits {
				max_deltas: 24,
				max_withdrawals: 2,
			});
			prop_assert_eq!(
				built
					.map(|batches| batches.encode())
					.map_err(|error| format!("{error:?}")),
				expected
					.map(|batches| batches.encode())
					.map_err(|error| format!("{error:?}")),
				"after {:?}",
				record
			);
		}
		if record.seq % SETTLE_EVERY == 0 {
			last_batch_id += 1;
			prop_assert_eq!(ours.settled(last_batch_id, record.seq), Ok(()));
			prop_assert!(theirs.settled(last_batch_id, record.seq).is_ok());
		}
		Ok(true)
	})
}

/// Runs only the split and calls `check` after every accepted record.
fn each_record(
	case: &Case,
	mut check: impl FnMut(&Fused, &Record) -> Result<(), TestCaseError>,
) -> Result<(), TestCaseError> {
	let mut fused = new_fused(case);
	case.play(|record| {
		let applied = apply(&mut fused, record)?.is_ok();
		if applied {
			check(&fused, record)?;
		}
		Ok(applied)
	})
}

/// The one difference for stops, with both answers: `same_answer` accepts these pairs.
#[test]
fn a_stop_with_two_faults_names_the_other_one() {
	use RejectReason::{InsufficientBalance, Overflow, StopWouldTrigger, TooManyOpenOrders};
	let mut fused = Fused::new(FillCap::default(), FeeInterval::default(), 20);
	let mut oracle = Oracle::new(FillCap::default().get());
	let mut both = |input: Input| {
		let seq = fused.ledger().last_seq() + 1;
		let record = Record {
			seq,
			timestamp: 1_000 + seq,
			input,
		};
		let ours = fused.apply(&record).map(|outputs| format!("{outputs:?}"));
		let ours = ours.map_err(|error| format!("{error:?}"));
		let fault = lock_fault(&oracle, &record);
		let theirs = oracle.apply(&record);
		assert!(same_answer(&record, fault, &ours, &theirs), "{record:?}");
		(ours, theirs)
	};
	let rules = MarketConfig {
		max_open_orders: 1,
		..config()
	};
	for input in [
		Input::TreasurySet { account: TREASURY },
		Input::FeeAccountSet { account: FEES },
		market_created(0, 0),
		Input::MarketUpdated {
			id: 0,
			config: rules,
		},
		Input::Deposited {
			who: acct(1),
			asset: QUOTE,
			amount: 1_000,
		},
	] {
		assert!(both(input).0.is_ok());
	}
	let stop = |trigger_ticks, qty_lots, nonce| PlaceStop {
		account: acct(1),
		market: 0,
		side: Side::Buy,
		kind: StopKind::Limit,
		trigger_ticks,
		price_ticks: if qty_lots == u64::MAX { u64::MAX } else { 60 },
		qty_lots,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	};
	let mut check = |stop: PlaceStop, v02, split| {
		let expected = (refusal(&stop, split), refusal(&stop, v02));
		assert_eq!(both(Input::PlaceStop(stop)), expected, "{stop:?}");
	};
	// The market is at 50, so these would trigger at once. One lot locks 600 of the 1,000.
	check(stop(50, 1, 1), StopWouldTrigger, StopWouldTrigger);
	check(stop(50, 2, 2), StopWouldTrigger, InsufficientBalance);
	check(stop(50, u64::MAX, 3), StopWouldTrigger, Overflow);
	// Another stop takes the only slot and leaves 400.
	let first = both(Input::PlaceStop(stop(60, 1, 4)));
	assert!(first.0.is_ok_and(|outputs| outputs.contains("StopPlaced")));
	let mut check = |stop: PlaceStop, v02, split| {
		let expected = (refusal(&stop, split), refusal(&stop, v02));
		assert_eq!(both(Input::PlaceStop(stop)), expected, "{stop:?}");
	};
	check(stop(60, 1, 5), TooManyOpenOrders, InsufficientBalance);
	check(stop(60, u64::MAX, 6), TooManyOpenOrders, Overflow);
}

/// The accepted pair needs a lock that really fails, for the reason the split names.
#[test]
fn a_stop_with_a_good_lock_has_no_second_answer() {
	use RejectReason::{InsufficientBalance, Overflow, StopWouldTrigger};
	let mut oracle = Oracle::new(FillCap::default().get());
	let mut seq = 0;
	let mut record = |input| {
		seq += 1;
		Record {
			seq,
			timestamp: 1_000,
			input,
		}
	};
	for input in [
		Input::TreasurySet { account: TREASURY },
		Input::FeeAccountSet { account: FEES },
		market_created(0, 0),
		Input::Deposited {
			who: acct(1),
			asset: QUOTE,
			amount: 600,
		},
	] {
		assert!(oracle.apply(&record(input)).is_ok());
	}
	// The market is at 50, so each would trigger at once. One lot locks all 600.
	for (price_ticks, qty_lots, fault) in [
		(60, 1, None),
		(60, 2, Some(InsufficientBalance)),
		(u64::MAX, u64::MAX, Some(Overflow)),
	] {
		let stop = PlaceStop {
			account: acct(1),
			market: 0,
			side: Side::Buy,
			kind: StopKind::Limit,
			trigger_ticks: 50,
			price_ticks,
			qty_lots,
			nonce: 1,
			expiry: u64::MAX,
			signer: Signer::Account,
		};
		let record = record(Input::PlaceStop(stop));
		let found = lock_fault(&oracle, &record);
		assert_eq!(found, fault);
		let theirs = refusal(&stop, StopWouldTrigger);
		for reason in [InsufficientBalance, Overflow] {
			let accepted = same_answer(&record, found, &refusal(&stop, reason), &theirs);
			assert_eq!(accepted, fault == Some(reason), "{stop:?} {reason:?}");
		}
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(CASES))]

	#[test]
	fn fused_matches_v02_on_orders_and_cancels(case in any_case()) {
		compare(&case, |_, _| true)?;
	}

	/// With every fee paid in the record that charged it, free and held match one by one too.
	#[test]
	fn fused_matches_v02_balance_by_balance(case in prompt_fee_case()) {
		compare(&case, |ours, theirs| ours == theirs)?;
	}

	/// Every other journal has a few amends; these have two for every three orders.
	#[test]
	fn fused_matches_v02_with_amends(case in amend_case(), prompt in prompt_fee_amend_case()) {
		compare(&case, |_, _| true)?;
		compare(&prompt, |ours, theirs| ours == theirs)?;
	}

	/// Stops wait, trigger, queue, and run between other records; their own fills trigger more.
	/// They are cancelled, and go when their market is disabled, before and after they trigger.
	#[test]
	fn fused_matches_v02_with_triggers(
		case in stop_case(),
		prompt in prompt_fee_stop_case(),
	) {
		compare(&case, |_, _| true)?;
		compare(&prompt, |ours, theirs| ours == theirs)?;
	}

	/// Withdrawals of up to and above what an account has, for accounts whose funds orders and
	/// stops hold in one market or in two, and what the chain made of them.
	#[test]
	fn fused_matches_v02_with_withdrawals(
		case in withdraw_case(),
		prompt in prompt_fee_withdraw_case(),
	) {
		compare(&case, |_, _| true)?;
		compare(&prompt, |ours, theirs| ours == theirs)?;
	}

	/// Freezes, emergency withdrawals in and out of them, and new epochs, good and bad. What an
	/// emergency withdrawal touched is skipped until the next epoch, then it must match again.
	#[test]
	fn fused_matches_v02_across_epochs(
		case in epoch_case(),
		prompt in prompt_fee_epoch_case(),
	) {
		compare(&case, |_, _| true)?;
		compare(&prompt, |ours, theirs| ours == theirs)?;
	}

	/// The batches of a fused run are 0.2.1's byte for byte: same leaves, fills, answers, and epoch.
	#[test]
	fn batches_match_v02(
		case in any_case(),
		withdraw in withdraw_case(),
		epoch in epoch_case(),
	) {
		for case in [&case, &withdraw, &epoch] {
			compare_batches(case)?;
		}
	}

	#[test]
	fn legs_equal_the_matchers_open_count(case in any_case()) {
		each_record(&case, |fused, record| {
			let mut waiting: BTreeMap<(AccountId, MarketId), u32> = BTreeMap::new();
			let orders = fused.matcher().open_orders().map(|order| (order.account, order.market));
			let stops = fused.open_stops().map(|stop| (stop.account, stop.market));
			for key in orders.chain(stops) {
				*waiting.entry(key).or_default() += 1;
			}
			for account in accounts() {
				for market in 0..MARKETS {
					let open = waiting.remove(&(account, market)).unwrap_or(0);
					prop_assert_eq!(
						fused.ledger().open_legs(&account, market),
						open,
						"{:?} in {} after {:?}",
						account,
						market,
						record
					);
				}
			}
			prop_assert!(waiting.is_empty(), "orders of nobody: {:?}", waiting);
			Ok(())
		})?;
	}

	/// The matcher holds only what orders and stops lock and the fees that wait: that, the free
	/// balances, and the open payouts add up to all the money that came in and was not paid out. An
	/// emergency withdrawal takes the free balance, and a new epoch starts from the chain's ledger.
	#[test]
	fn nothing_free_stays_in_the_matcher(case in any_case()) {
		let mut paid_in: BTreeMap<AssetKind, u128> = BTreeMap::new();
		let mut payouts: BTreeMap<WithdrawId, Payout> = BTreeMap::new();
		let mut before = Balances::new();
		each_record(&case, |fused, record| {
			match &record.input {
				&Input::Deposited { asset, amount, .. } => {
					*paid_in.entry(asset).or_default() += amount;
				}
				&Input::MarketCreated { config, base_credited, quote_credited, .. } => {
					*paid_in.entry(config.base).or_default() += base_credited;
					*paid_in.entry(config.quote).or_default() += quote_credited;
				}
				&Input::WithdrawRequested { id, .. } => {
					payouts.extend(fused.ledger().payout(id).map(|payout| (id, *payout)));
				}
				&Input::Withdrawn { id } => {
					let paid = payouts.remove(&id).expect("an open payout");
					*paid_in.get_mut(&paid.asset).expect("it came in") -= paid.amount;
				}
				&Input::WithdrawFailed { id } => {
					payouts.remove(&id).expect("an open payout");
				}
				&Input::EmergencyWithdrawn { who, asset, .. } => {
					if let Some((free, _)) = before.get(&(who, asset)) {
						*paid_in.get_mut(&asset).expect("it came in") -= free;
					}
				}
				Input::Unfrozen { ledger, .. } => {
					payouts.clear();
					paid_in.clear();
					for (_, asset, amount) in ledger {
						*paid_in.entry(*asset).or_default() += amount;
					}
				}
				_ => {}
			}
			assert_locks_match_orders(fused);
			let mut found: BTreeMap<AssetKind, u128> = BTreeMap::new();
			before = balances(fused);
			for ((_, asset), (available, held)) in &before {
				*found.entry(*asset).or_default() += available + held;
			}
			for payout in payouts.values() {
				*found.entry(payout.asset).or_default() += payout.amount;
			}
			paid_in.retain(|_, amount| *amount > 0);
			prop_assert_eq!(&found, &paid_in, "after {:?}", record);
			Ok(())
		})?;
	}

	/// The accepted records alone rebuild the state, so a refused one leaves no trace.
	#[test]
	fn replay_gives_the_same_state_hash(case in any_case()) {
		let mut journal = Vec::new();
		each_record(&case, |fused, record| {
			journal.push((record.clone(), fused.state_hash()));
			Ok(())
		})?;
		let mut replayed = new_fused(&case);
		for (record, hash) in journal {
			prop_assert!(replayed.apply(&record).is_ok(), "{:?}", record);
			prop_assert_eq!(replayed.state_hash(), hash, "after {:?}", record);
		}
	}
}
