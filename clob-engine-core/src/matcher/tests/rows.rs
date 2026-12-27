//! The rows of the accounts against the map of `(account, asset)` that their encoding stands for.

use super::*;
use crate::{
	matcher::{balances::Balances, rows::Rows},
	BalanceError,
};
use proptest::prelude::*;
use scale_codec::{Decode, Encode};

type Model = BTreeMap<(AccountId, AssetKind), Balance>;

fn locked(amount: u128) -> Balance {
	Balance {
		available: 0,
		locked: amount,
	}
}

/// Stores `balance`, or takes the stored one out if it is zero.
fn put(rows: &mut Rows, model: &mut Model, key: (AccountId, AssetKind), balance: Balance) {
	let (account, asset) = key;
	if balance.is_zero() {
		rows.change(&account, |row| row.balances.remove(asset));
		model.remove(&key);
	} else {
		rows.change(&account, |row| row.balances.set(asset, balance));
		model.insert(key, balance);
	}
	rows.assert_tidy();
}

fn encoded(rows: &Rows) -> Vec<u8> {
	let mut bytes = Vec::new();
	rows.encode_balances(&mut bytes);
	bytes
}

/// The rows encode as the model does, and what they encode to gives the same rows back.
fn assert_encodes_as(rows: &Rows, model: &Model) {
	let bytes = encoded(rows);
	assert_eq!(bytes, model.encode());
	assert_eq!(rows.balances_size_hint(), model.size_hint());
	let stored = Model::decode(&mut &bytes[..]).unwrap();
	assert_eq!(Balances::from_stored(stored).rows(), rows);
}

#[test]
fn a_change_that_empties_a_row_removes_it() {
	let (mut rows, mut model) = (Rows::default(), Model::new());
	put(&mut rows, &mut model, (acct(1), BASE), locked(5));
	put(&mut rows, &mut model, (acct(1), QUOTE), locked(6));
	put(&mut rows, &mut model, (acct(1), BASE), Balance::default());
	assert!(rows.get(&acct(1)).is_some());
	put(&mut rows, &mut model, (acct(1), QUOTE), Balance::default());
	assert!(rows.get(&acct(1)).is_none());
	assert_eq!(rows, Rows::default());
}

#[test]
fn a_change_that_does_nothing_stores_no_row() {
	let mut rows = Rows::default();
	assert_eq!(rows.change(&acct(1), |_| 7), 7);
	assert_eq!(rows, Rows::default());
}

#[test]
fn an_error_in_a_change_leaves_the_row_as_it_was() {
	let mut balances = Balances::default();
	balances.lock(&acct(1), BASE, 5).unwrap();
	balances.keep_available(&acct(1), QUOTE, 6).unwrap();
	let before = balances.clone();
	for (account, asset, amount) in [(1, BASE, 6), (1, QUOTE, 1), (2, BASE, 1)] {
		assert_eq!(
			balances.release(&acct(account), asset, amount),
			Err(BalanceError::InsufficientLocked)
		);
	}
	assert_eq!(
		balances.lock(&acct(1), BASE, u128::MAX),
		Err(BalanceError::Overflow)
	);
	assert_eq!(
		balances.keep_available(&acct(1), QUOTE, u128::MAX),
		Err(BalanceError::Overflow)
	);
	assert_eq!(balances, before);
	balances.assert_tidy();
}

/// The length prefix is one byte below 64 balances, two below 16,384, and four after that.
#[test]
fn balances_encode_as_one_map() {
	for (accounts, assets) in [(0, 0), (1, 1), (1, 3), (21, 3), (64, 1), (5_500, 3)] {
		let (mut rows, mut model) = (Rows::default(), Model::new());
		// The later accounts come first.
		for n in (0u32..accounts).rev() {
			let mut account = acct(9);
			account.0[..4].copy_from_slice(&n.to_be_bytes());
			for asset in 0..assets {
				let (key, balance) = ((account, AssetKind::Asset(asset)), locked(7));
				rows.change(&account, |row| row.balances.set(key.1, balance));
				model.insert(key, balance);
			}
		}
		rows.assert_tidy();
		assert_encodes_as(&rows, &model);
	}
}

/// A zero in the bytes is refused, never dropped: no matcher writes one.
#[test]
fn a_stored_zero_balance_is_refused() {
	let stored = |balance| {
		let model = Model::from([((acct(1), BASE), locked(5)), ((acct(2), BASE), balance)]);
		Pool::from_stored((model, BTreeMap::new())).map(|_| ())
	};
	assert_eq!(stored(locked(1)), Ok(()));
	assert_eq!(stored(locked(0)), Err("the pool stores a zero"));
}

fn any_asset() -> impl Strategy<Value = AssetKind> {
	prop_oneof![
		Just(AssetKind::Native),
		(0u32..4).prop_map(AssetKind::Asset),
		Just(AssetKind::Asset(u32::MAX)),
	]
}

/// Zero more often than chance would have it, so that rows empty again.
fn any_balance() -> impl Strategy<Value = Balance> {
	prop_oneof![
		1 => Just(Balance::default()),
		2 => (any::<u128>(), any::<u128>())
			.prop_map(|(available, locked)| Balance { available, locked }),
	]
}

proptest! {
	#[test]
	fn rows_encode_as_the_map_they_replace(
		steps in prop::collection::vec((0u8..40, any_asset(), any_balance()), 0..300),
	) {
		let (mut rows, mut model) = (Rows::default(), Model::new());
		for (account, asset, balance) in steps {
			put(&mut rows, &mut model, (acct(account), asset), balance);
		}
		assert_encodes_as(&rows, &model);
		for (key, balance) in &model {
			let row = rows.get(&key.0).unwrap();
			prop_assert_eq!(row.balances.get(key.1), Some(balance));
		}
	}
}
