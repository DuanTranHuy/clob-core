//! The rows of the accounts against the map of `(account, asset)` that their encoding stands for.

use super::*;
use crate::{
	matcher::rows::{Row, StoredIds, StoredNonces},
	BalanceError, Order,
};
use proptest::prelude::*;
use scale_codec::{Decode, Encode, EncodeLike};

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

fn encoded(rows: &Rows, part: fn(&Rows, &mut Vec<u8>)) -> Vec<u8> {
	let mut bytes = Vec::new();
	part(rows, &mut bytes);
	bytes
}

/// The rows encode as the model does, and what they encode to gives the same rows back.
fn assert_encodes_as(rows: &Rows, model: &Model) {
	let bytes = encoded(rows, Rows::encode_balances);
	assert_eq!(bytes, model.encode());
	let model = (model, StoredIds::new(), StoredNonces::new());
	assert_eq!(rows.size_hint(), model.size_hint());
	let stored = Model::decode(&mut &bytes[..]).unwrap();
	let read = Rows::from_stored(stored, StoredIds::new(), StoredNonces::new());
	assert_eq!(read, *rows);
}

/// So that a reference to one encodes where the codec wants the value.
#[test]
fn a_matcher_stands_for_its_own_encoding() {
	fn encodes_like<T: EncodeLike<Matcher>>() {}
	encodes_like::<Matcher>();
	encodes_like::<&Matcher>();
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

/// How many entries to test with: the length prefix is one byte below 64, two below 16,384, and
/// four after that.
const COUNTS: [(u32, u32); 6] = [(0, 0), (1, 1), (1, 3), (21, 3), (64, 1), (5_500, 3)];

/// Account `n`, in the order of `n`.
fn nth(n: u32) -> AccountId {
	let mut account = acct(9);
	account.0[..4].copy_from_slice(&n.to_be_bytes());
	account
}

#[test]
fn balances_encode_as_one_map() {
	for (accounts, assets) in COUNTS {
		let (mut rows, mut model) = (Rows::default(), Model::new());
		// The later accounts come first.
		for account in (0..accounts).rev().map(nth) {
			for asset in (0..assets).map(AssetKind::Asset) {
				rows.change(&account, |row| row.balances.set(asset, locked(7)));
				model.insert((account, asset), locked(7));
			}
		}
		rows.assert_tidy();
		assert_encodes_as(&rows, &model);
	}
}

/// The last count is of one account with more than a list holds.
#[test]
fn ids_and_nonces_encode_as_one_set_and_one_map() {
	for (accounts, orders) in COUNTS.into_iter().chain([(2, 300)]) {
		let mut rows = Rows::default();
		let (mut ids, mut nonces) = (StoredIds::new(), StoredNonces::new());
		for account in (0..accounts).rev().map(nth) {
			for n in 0..u64::from(orders) {
				// The later the id, the earlier the nonce.
				let (id, nonce) = (n + 1, 1_000 - n);
				rows.change(&account, |row| row.open(0, id, nonce)).unwrap();
				ids.insert((account, id));
				nonces.insert((account, nonce), id);
			}
		}
		rows.assert_tidy();
		assert_eq!(encoded(&rows, Rows::encode_ids), ids.encode());
		assert_eq!(encoded(&rows, Rows::encode_nonces), nonces.encode());
		let model = (Model::new(), &ids, &nonces);
		assert_eq!(rows.size_hint(), model.size_hint());
		let mut stored = Rows::from_stored(Model::new(), ids, nonces);
		for account in (0..accounts).map(nth) {
			for _ in 0..orders {
				stored.change(&account, |row| row.take_slot(0)).unwrap();
			}
		}
		assert_eq!(stored, rows);
	}
}

#[test]
fn a_closed_order_leaves_nothing_behind() {
	let mut row = Row::default();
	row.open(0, 5, 50).unwrap();
	row.open(1, 6, 60).unwrap();
	let before = row.clone();
	let corrupt = |id| Err(MatcherError::BookCorrupt(id));
	assert_eq!(row.open(1, 5, 70), corrupt(5), "the id is open");
	for (market, id, nonce) in [(0, 7, 50), (0, 5, 60), (0, 5, 70), (2, 5, 50)] {
		assert_eq!(row.close(market, id, nonce), corrupt(id));
	}
	assert_eq!(row, before);
	let mut unlisted = before.clone();
	unlisted.ids.remove(5);
	let broken = unlisted.clone();
	assert_eq!(unlisted.close(0, 5, 50), corrupt(5), "the id is not");
	assert_eq!(unlisted, broken);
	row.close(0, 5, 50).unwrap();
	assert_eq!((row.open_count(0), row.open_count(1)), (0, 1));
	row.close(1, 6, 60).unwrap();
	assert_eq!(row, Row::default());
}

/// When the lock falls short and the indexes are wrong too, the lock is what the error names.
#[test]
fn a_fill_names_the_lock_first() {
	let mut row = Row::default();
	row.lock(BASE, 5).unwrap();
	let order = Order {
		id: 5,
		account: acct(1),
		market: 0,
		side: Side::Sell,
		price_ticks: 1,
		remaining_lots: 1,
		nonce: 50,
		priority: 5,
		tif: TimeInForce::Gtc,
	};
	let before = row.clone();
	let short = Err(MatcherError::Balance(BalanceError::InsufficientLocked));
	assert_eq!(row.pay_fill(&order, BASE, 6, true), short);
	let corrupt = Err(MatcherError::BookCorrupt(5));
	assert_eq!(row.pay_fill(&order, BASE, 5, true), corrupt);
	assert_eq!(row, before);
	// A part of it does not touch the indexes.
	row.pay_fill(&order, BASE, 5, false).unwrap();
	assert_eq!(row, Row::default());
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
