//! The ledger and the matcher joined, against the published engine 0.2.1. Any difference
//! outside the one `common/ops.rs` excludes is a bug in the split.

mod common;

use clob_engine_core::{AccountId, FeeInterval, FillCap, Output, Signer};
use clob_ledger_core::{Fused, FusedError, Input, Record, RevokeAgent};
use clob_primitives::{AssetKind, MarketId};
use common::{
	acct, assert_locks_match_orders,
	ops::{accounts, amend_case, any_case, prompt_fee_amend_case, prompt_fee_case, Case, MARKETS},
	oracle::Oracle,
};
use proptest::prelude::*;
use std::collections::BTreeMap;

/// Random journals per property.
const CASES: u32 = 256;

/// `(free, held)` by account and asset.
type Balances = BTreeMap<(AccountId, AssetKind), (u128, u128)>;

fn new_fused(case: &Case) -> Fused {
	Fused::new(
		FillCap::new(case.fill_cap).expect("a valid cap"),
		FeeInterval::new(case.fee_interval_ms).expect("a valid interval"),
		20,
	)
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
	Ok(())
}

/// Applies `record`. A refusal must come from the ledger and change nothing, and the answer to
/// a cancel must be the one predicted.
fn apply(fused: &mut Fused, record: &Record) -> Result<Result<String, String>, TestCaseError> {
	let before = fused.clone();
	let answer = fused.apply(record);
	check_prediction(&before, fused, record, &answer)?;
	match answer {
		Ok(outputs) => Ok(Ok(format!("{outputs:?}"))),
		Err(FusedError::Ledger(error)) => {
			prop_assert!(*fused == before, "{:?} changed something", record);
			Ok(Err(format!("{error:?}")))
		}
		Err(error) => Err(TestCaseError::fail(format!("{error:?} at {record:?}"))),
	}
}

/// Runs both sides and compares answers and totals after every record. `also` compares the
/// balances further, ours first.
fn compare(case: &Case, also: impl Fn(&Balances, &Balances) -> bool) -> Result<(), TestCaseError> {
	let mut fused = new_fused(case);
	let mut oracle = Oracle::new(case.fill_cap);
	case.play(|record| {
		let answer = apply(&mut fused, record)?;
		prop_assert_eq!(&answer, &oracle.apply(record), "{:?}", record);
		let (ours, theirs) = (balances(&fused), oracle.balances());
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
		Ok(answer.is_ok())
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

	#[test]
	fn legs_equal_the_matchers_open_count(case in any_case()) {
		each_record(&case, |fused, record| {
			let mut resting: BTreeMap<(AccountId, MarketId), u32> = BTreeMap::new();
			for order in fused.matcher().open_orders() {
				*resting.entry((order.account, order.market)).or_default() += 1;
			}
			for account in accounts() {
				for market in 0..MARKETS {
					let open = resting.remove(&(account, market)).unwrap_or(0);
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
			prop_assert!(resting.is_empty(), "orders of nobody: {:?}", resting);
			Ok(())
		})?;
	}

	/// The matcher holds only what orders lock and the fees that wait: that and the free
	/// balances add up to all the money that ever came in.
	#[test]
	fn nothing_free_stays_in_the_matcher(case in any_case()) {
		let mut paid_in: BTreeMap<AssetKind, u128> = BTreeMap::new();
		each_record(&case, |fused, record| {
			match record.input {
				Input::Deposited { asset, amount, .. } => {
					*paid_in.entry(asset).or_default() += amount;
				}
				Input::MarketCreated { config, base_credited, quote_credited, .. } => {
					*paid_in.entry(config.base).or_default() += base_credited;
					*paid_in.entry(config.quote).or_default() += quote_credited;
				}
				_ => {}
			}
			assert_locks_match_orders(fused);
			let mut found: BTreeMap<AssetKind, u128> = BTreeMap::new();
			for (_, asset, available, held) in fused.balances() {
				*found.entry(asset).or_default() += available + held;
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
