//! The rows of the accounts: what they encode to against the maps that the encoding stands for,
//! what decoding refuses, and that nothing is left where nothing should be.

use super::*;
use crate::{
	ledger::AgentGrant,
	nonce::NonceWindow,
	rows::{Row, Rows},
	Returns,
};
use clob_engine_core::{AgentId, BalanceError, EngineMode, Output, RejectReason, Return};
use proptest::prelude::*;
use scale_codec::{Decode, Encode, EncodeLike};
use std::collections::{BTreeMap, BTreeSet};

type Balances = BTreeMap<(AccountId, AssetKind), u128>;
type Windows = BTreeMap<AccountId, BTreeSet<u64>>;
type Legs = BTreeMap<(AccountId, MarketId), u32>;

/// The parts of a ledger's encoding that say something here. The rest is empty.
#[derive(Clone, Default)]
struct Parts {
	markets: BTreeMap<MarketId, MarketConfig>,
	balances: Balances,
	windows: Windows,
	agents: BTreeMap<AccountId, BTreeMap<AgentId, AgentGrant>>,
	legs: Legs,
}

impl Parts {
	/// Accounts 1 and 2 with one balance, one window, and one leg count each.
	fn sound() -> Parts {
		Parts {
			markets: [(0, config())].into(),
			balances: [1, 2].map(|n| ((acct(n), QUOTE), 5)).into(),
			windows: [1, 2].map(|n| (acct(n), [7].into())).into(),
			legs: [1, 2].map(|n| ((acct(n), 0), 1)).into(),
			..Parts::default()
		}
	}

	fn encode(&self) -> Vec<u8> {
		// Seq, timestamp, epoch, active, no treasury, and no fee account.
		let head = (0u64, 0u64, 0u32, EngineMode::Active, None::<u8>, None::<u8>);
		let accounts = (&self.balances, &self.windows, &self.agents, &self.legs);
		// No watermark, chain block, payout, or waiting request.
		(head, &self.markets, accounts, [0u8; 4]).encode()
	}

	fn decode(&self) -> Result<Ledger, String> {
		Ledger::decode(&mut &self.encode()[..]).map_err(|error| error.to_string())
	}
}

#[test]
fn a_ledger_encodes_its_rows_as_three_maps() {
	let parts = Parts::sound();
	let ledger = parts.decode().unwrap();
	assert_eq!(ledger.encode(), parts.encode());
	assert_eq!(ledger.available(&acct(2), QUOTE), 5);
	assert_eq!(ledger.open_legs(&acct(2), 0), 1);
	assert!(ledger.has_account(&acct(2)));
}

/// So that a reference to one encodes where the codec wants the value.
#[test]
fn a_ledger_stands_for_its_own_encoding() {
	fn encodes_like<T: EncodeLike<Ledger>>() {}
	encodes_like::<Ledger>();
	encodes_like::<&Ledger>();
}

/// Each fault is refused, and of two the one that is listed first here is named, whichever account
/// has it.
#[test]
fn decoding_names_the_first_fault() {
	type Fault = fn(&mut Parts, AccountId);
	let faults: [(&str, Fault); 6] = [
		("a nonce window is empty or too long", |parts, who| {
			parts.windows.insert(who, BTreeSet::new());
		}),
		("a zero balance is stored", |parts, who| {
			parts.balances.insert((who, BASE), 0);
		}),
		("a market has an invalid config", |parts, _| {
			let config = MarketConfig {
				lot_size: 0,
				..config()
			};
			parts.markets.insert(1, config);
		}),
		("an account without agent grants is stored", |parts, who| {
			parts.agents.insert(who, BTreeMap::new());
		}),
		(
			"no legs, or legs in a market that is not listed, are stored",
			|parts, who| {
				parts.legs.insert((who, 0), 0);
			},
		),
		(
			"no legs, or legs in a market that is not listed, are stored",
			|parts, who| {
				parts.legs.insert((who, 9), 1);
			},
		),
	];
	for (at, (why, first)) in faults.iter().enumerate() {
		for (_, second) in &faults[at..] {
			for (one, other) in [(1, 2), (2, 1), (3, 3)] {
				let mut parts = Parts::sound();
				first(&mut parts, acct(one));
				second(&mut parts, acct(other));
				let refused = parts.decode().unwrap_err();
				assert!(refused.contains(why), "{refused}, not {why}");
			}
		}
	}
}

/// With as many legs open as fit, only an order that passes every other check overflows.
#[test]
fn the_leg_count_is_checked_last() {
	let mut parts = Parts::sound();
	parts.balances.insert((acct(1), QUOTE), 1_000);
	parts.legs.insert((acct(1), 0), u32::MAX);
	let mut h = Harness::new();
	h.ledger = parts.decode().unwrap();
	h.ledger.fee_account = Some(FEES);
	let ok = limit(acct(1), Side::Buy, 50, 1, 8);
	for (order, reason) in [
		(PlaceOrder { nonce: 7, ..ok }, RejectReason::NonceReused),
		(PlaceOrder { qty_lots: 0, ..ok }, RejectReason::InvalidOrder),
		(
			PlaceOrder {
				nonce: 9,
				qty_lots: 3,
				..ok
			},
			RejectReason::InsufficientBalance,
		),
	] {
		let step = h.place(order);
		let [Output::OrderRejected { reason: got, .. }] = step.outputs[..] else {
			panic!("{step:?}");
		};
		assert_eq!(got, reason);
	}
	let before = h.ledger.clone();
	let last = PlaceOrder { nonce: 10, ..ok };
	assert_eq!(
		h.try_apply(Input::PlaceOrder(last)),
		Err(LedgerError::Overflow)
	);
	assert_eq!(h.ledger, before);
}

fn credit(n: u8, asset: AssetKind, amount: u128) -> Return {
	Return::Credit {
		account: acct(n),
		asset,
		amount,
	}
}

fn closed(n: u8, legs: u32) -> Return {
	Return::Closed {
		account: acct(n),
		market: 0,
		legs,
	}
}

/// Account 1 has a balance and a leg, 2 only a leg, 3 only a window, and 4 nothing. The last
/// account cannot take what it gets.
#[test]
fn a_failed_last_return_leaves_the_rows_as_they_were() {
	let mut parts = Parts::sound();
	parts.balances = [((acct(1), QUOTE), 5), ((acct(9), QUOTE), u128::MAX)].into();
	parts.windows = [1, 3].map(|n| (acct(n), [7].into())).into();
	let before = parts.decode().unwrap();
	let credits = [1, 2, 3, 4].map(|n| credit(n, QUOTE, 10));
	let legs = [closed(1, 1), closed(2, 1), closed(3, 0), closed(4, 0)];
	let overflow = LedgerError::Balance(BalanceError::Overflow);
	let too_many = LedgerError::TooManyClosed {
		account: acct(9),
		market: 0,
		open: 0,
		closed: 1,
	};
	for (returns, error) in [
		([&credits[..], &[credit(9, QUOTE, 1)]].concat(), overflow),
		([&credits[..], &legs, &[closed(9, 1)]].concat(), too_many),
	] {
		assert!([5, 9].contains(&returns.len()));
		let mut after = before.clone();
		assert_eq!(after.receive_record(1, 1, &returns), Err(error));
		assert_eq!(after, before);
		assert_eq!(after.encode(), parts.encode());
	}
}

/// Accounts 1 and 2 have one leg and nothing else, so closing it removes their rows. The last entry
/// does not fit, and they come back.
#[test]
fn a_failed_last_return_brings_removed_rows_back() {
	let mut parts = Parts::sound();
	parts.balances.clear();
	parts.windows.clear();
	let before = parts.decode().unwrap();
	let legs = [closed(1, 1), closed(2, 1), closed(9, 1)];
	let mut gone = before.clone();
	gone.receive_record(1, 1, &legs[..2]).unwrap();
	assert_eq!(gone.rows, Rows::default());
	let too_many = LedgerError::TooManyClosed {
		account: acct(9),
		market: 0,
		open: 0,
		closed: 1,
	};
	let run = Returns::from_run(1, 1, 1, legs).unwrap().unwrap();
	for receive in [
		&(|ledger: &mut Ledger| ledger.receive_record(1, 1, &legs)) as &dyn Fn(&mut Ledger) -> _,
		&|ledger| ledger.receive(&run),
	] {
		let mut after = before.clone();
		assert_eq!(receive(&mut after), Err(too_many.clone()));
		assert_eq!(after, before);
		assert_eq!(after.encode(), parts.encode());
		after.rows.assert_tidy();
	}
}

/// All credits come before all legs, so a credit that fails is named before a leg that does, also
/// if the leg's account sorts first or is the same.
#[test]
fn of_two_failed_returns_the_first_is_named() {
	let mut parts = Parts::sound();
	parts.balances.insert((acct(2), QUOTE), u128::MAX);
	let before = parts.decode().unwrap();
	let overflow = Err(LedgerError::Balance(BalanceError::Overflow));
	for account in [1, 2, 3] {
		let returns = [credit(1, QUOTE, 1), credit(2, QUOTE, 1), closed(account, 2)];
		let mut after = before.clone();
		assert_eq!(after.receive_record(1, 1, &returns), overflow);
		assert_eq!(after, before);
		let run = Returns::from_run(1, 1, 1, returns).unwrap().unwrap();
		assert_eq!(after.receive(&run), overflow);
		assert_eq!(after, before);
	}
}

/// A new epoch keeps the windows, and the rows of the accounts that have one.
#[test]
fn a_new_epoch_keeps_only_the_windows() {
	let mut parts = Parts::sound();
	parts.windows.remove(&acct(2));
	let mut h = Harness::new();
	h.ledger = parts.decode().unwrap();
	h.ledger.mode = EngineMode::Frozen;
	h.apply(Input::Unfrozen {
		epoch: 1,
		ledger: vec![(acct(2), BASE, 0), (acct(3), BASE, 4)],
	});
	assert!(h.ledger.has_account(&acct(1)));
	assert!(!h.ledger.has_account(&acct(2)));
	assert_eq!(h.ledger.balances().iter().count(), 1);
	assert_eq!(h.ledger.available(&acct(3), BASE), 4);
	assert_eq!(h.ledger.open_legs(&acct(1), 0), 0);
}

#[test]
fn an_account_that_withdraws_everything_leaves_no_row() {
	let mut h = Harness::listed();
	let before = h.ledger.rows.clone();
	h.deposit(acct(1), QUOTE, 70);
	h.deposit(acct(1), BASE, 5);
	for (id, asset, amount) in [(1, QUOTE, 70), (2, BASE, 5)] {
		assert!(h.ledger.rows.get(&acct(1)).is_some());
		h.apply(Input::WithdrawRequested {
			id,
			who: acct(1),
			asset,
			amount,
		});
	}
	assert!(h.ledger.rows.get(&acct(1)).is_none());
	assert_eq!(h.ledger.rows, before);
	// Asking for more changes nothing, and neither does a refused order.
	h.apply(Input::WithdrawRequested {
		id: 3,
		who: acct(1),
		asset: QUOTE,
		amount: 1,
	});
	h.place(limit(acct(1), Side::Buy, 50, 1, u64::MAX));
	assert_eq!(h.ledger.rows, before);
	// One with a fresh nonce leaves the window.
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	assert!(h.ledger.rows.get(&acct(1)).is_some());
	assert!(h.ledger.has_account(&acct(1)));
}

/// An account that left keeps its row for the nonces, so there will be many that hold nothing else.
#[test]
fn a_row_with_only_nonces_is_small() {
	assert!(size_of::<Row>() <= size_of::<NonceWindow>() + size_of::<usize>());
	let mut rows = Rows::default();
	rows.change(&acct(1), |row| {
		row.spend_nonce(1);
		row.set_free(BASE, 5);
	});
	// It checks that nothing is kept for what is gone.
	rows.change(&acct(1), |row| row.set_free(BASE, 0));
	rows.assert_tidy();
	assert!(rows.get(&acct(1)).is_some());
}

#[test]
fn a_change_that_empties_a_row_or_does_nothing_stores_none() {
	let mut rows = Rows::default();
	assert_eq!(rows.change(&acct(1), |_| 7), 7);
	assert_eq!(rows, Rows::default());
	rows.change(&acct(1), |row| row.credit(BASE, 5)).unwrap();
	rows.change(&acct(1), |row| row.set_legs(0, 1));
	rows.change(&acct(1), |row| row.debit(BASE, 5)).unwrap();
	assert!(rows.get(&acct(1)).is_some(), "it has a leg");
	rows.change(&acct(1), |row| row.set_legs(0, 0));
	assert_eq!(rows, Rows::default());
	rows.assert_tidy();
}

#[test]
fn a_row_takes_no_more_than_there_is_and_no_more_than_fits() {
	let mut row = Row::default();
	row.credit(QUOTE, 0).unwrap();
	row.debit(QUOTE, 0).unwrap();
	assert_eq!(row, Row::default(), "no zero is stored");
	row.credit(QUOTE, 70).unwrap();
	row.credit(QUOTE, 30).unwrap();
	let before = row.clone();
	assert_eq!(
		row.debit(QUOTE, 101),
		Err(BalanceError::InsufficientAvailable)
	);
	assert_eq!(row.debit(BASE, 1), Err(BalanceError::InsufficientAvailable));
	assert_eq!(row.credit(QUOTE, u128::MAX), Err(BalanceError::Overflow));
	assert_eq!(row, before);
	assert_eq!(row.take_up_to(QUOTE, 40), 40);
	assert_eq!((row.free(QUOTE), row.free(BASE)), (60, 0));
	assert_eq!(row.take_up_to(QUOTE, u128::MAX), 60);
	assert_eq!(row, Row::default());
}

/// The three maps that the rows stand for.
#[derive(Default)]
struct Model {
	balances: Balances,
	windows: Windows,
	legs: Legs,
}

fn encoded(rows: &Rows, part: fn(&Rows, &mut Vec<u8>)) -> Vec<u8> {
	let mut bytes = Vec::new();
	part(rows, &mut bytes);
	bytes
}

/// The rows encode as the model does, and what the model holds gives the same rows.
fn assert_encodes_as(rows: &Rows, model: &Model) {
	rows.assert_tidy();
	let Model {
		balances,
		windows,
		legs,
	} = model;
	assert_eq!(encoded(rows, Rows::encode_balances), balances.encode());
	assert_eq!(encoded(rows, Rows::encode_windows), windows.encode());
	assert_eq!(encoded(rows, Rows::encode_legs), legs.encode());
	assert_eq!(rows.size_hint(), (balances, windows, legs).size_hint());
	let windows = windows.iter().map(|(account, used)| {
		let window = NonceWindow::from_stored(used.iter().copied().collect());
		(*account, window.unwrap())
	});
	let read = Rows::from_stored(balances.clone(), windows.collect(), legs.clone());
	assert_eq!(read.as_ref(), Ok(rows));
}

/// Account `n`, in the order of `n`.
fn nth(n: u32) -> AccountId {
	let mut account = acct(9);
	account.0[..4].copy_from_slice(&n.to_be_bytes());
	account
}

/// The length prefix is one byte below 64 entries, two below 16,384, and four after that.
#[test]
fn the_rows_encode_as_three_maps_of_any_size() {
	for (accounts, each) in [(0, 0), (1, 1), (1, 3), (21, 3), (64, 1), (5_500, 3)] {
		let (mut rows, mut model) = (Rows::default(), Model::default());
		// The later accounts come first.
		for account in (0..accounts).rev().map(nth) {
			rows.change(&account, |row| {
				for n in 0..each {
					row.credit(AssetKind::Asset(n), 7).unwrap();
					row.set_legs(n, n + 1);
					row.spend_nonce(u64::from(n));
				}
			});
			for n in 0..each {
				model.balances.insert((account, AssetKind::Asset(n)), 7);
				model.legs.insert((account, n), n + 1);
				let window = model.windows.entry(account).or_default();
				window.insert(u64::from(n));
			}
		}
		assert_encodes_as(&rows, &model);
	}
}

#[derive(Clone, Copy, Debug)]
enum Change {
	Balance(AssetKind, u128),
	Legs(MarketId, u32),
	Nonce(u64),
}

/// Zero more often than chance would have it, so that rows empty again. Few accounts spend a
/// nonce, since that keeps the row.
fn any_change() -> impl Strategy<Value = (u8, Change)> {
	let asset = prop_oneof![
		Just(AssetKind::Native),
		(0u32..4).prop_map(AssetKind::Asset),
		Just(AssetKind::Asset(u32::MAX)),
	];
	let amount = prop_oneof![Just(0), any::<u128>()];
	prop_oneof![
		4 => (0u8..20, asset, amount).prop_map(|(n, asset, amount)| (n, Change::Balance(asset, amount))),
		4 => (0u8..20, 0u32..4, 0u32..3).prop_map(|(n, market, legs)| (n, Change::Legs(market, legs))),
		1 => (15u8..25, any::<u64>()).prop_map(|(n, nonce)| (n, Change::Nonce(nonce))),
	]
}

proptest! {
	#[test]
	fn rows_encode_as_the_maps_they_replace(
		changes in prop::collection::vec(any_change(), 0..200),
	) {
		let (mut rows, mut model) = (Rows::default(), Model::default());
		for (n, change) in changes {
			let who = acct(n);
			rows.change(&who, |row| match change {
				Change::Balance(asset, amount) => row.set_free(asset, amount),
				Change::Legs(market, legs) => row.set_legs(market, legs),
				Change::Nonce(nonce) => row.spend_nonce(nonce),
			});
			match change {
				Change::Balance(asset, 0) => drop(model.balances.remove(&(who, asset))),
				Change::Balance(asset, amount) => drop(model.balances.insert((who, asset), amount)),
				Change::Legs(market, 0) => drop(model.legs.remove(&(who, market))),
				Change::Legs(market, legs) => drop(model.legs.insert((who, market), legs)),
				Change::Nonce(nonce) => drop(model.windows.entry(who).or_default().insert(nonce)),
			}
			rows.assert_tidy();
		}
		assert_encodes_as(&rows, &model);
		for ((account, asset), amount) in &model.balances {
			prop_assert_eq!(rows.get(account).map(|row| row.free(*asset)), Some(*amount));
		}
	}
}

/// The view of the free balances does not see what else is in the rows.
#[test]
fn balances_compare_only_the_balances() {
	let ledger = Parts::sound().decode().unwrap();
	let mut other = ledger.clone();
	other.rows.change(&acct(1), |row| {
		row.spend_nonce(8);
		row.set_legs(0, 0);
	});
	assert_ne!(ledger, other);
	assert_eq!(ledger.balances(), other.balances());
	let credited = other.rows.change(&acct(3), |row| row.credit(BASE, 1));
	assert_eq!(credited, Ok(()));
	assert_ne!(ledger.balances(), other.balances());
	assert_eq!(other.balances().get(&acct(3), BASE), 1);
	let all: Vec<_> = other.balances().iter().collect();
	let expected = [(1, QUOTE, 5), (2, QUOTE, 5), (3, BASE, 1)];
	assert_eq!(
		all,
		expected.map(|(n, asset, amount)| (acct(n), asset, amount))
	);
}
