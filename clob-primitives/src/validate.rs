use crate::{AssetKind, Batch, WithdrawId};
use alloc::{collections::BTreeMap, vec::Vec};

/// Why a batch is malformed, independent of chain state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchShapeError {
	/// `seq_end < seq_start`.
	SeqRange,
	/// Deltas are not strictly sorted by `(account, asset)` (this also catches duplicates).
	DeltasNotSorted,
	/// A delta has amount zero.
	ZeroDelta,
	/// Summing an asset's deltas overflowed `i128`.
	Overflow,
	/// An asset's deltas do not sum to zero.
	NotConserved,
	/// A withdraw id appears more than once.
	DuplicateWithdrawal,
}

/// Applies a signed delta to an unsigned balance. `None` on underflow or overflow.
pub fn apply_delta(balance: u128, delta: i128) -> Option<u128> {
	if delta >= 0 {
		balance.checked_add(delta.unsigned_abs())
	} else {
		balance.checked_sub(delta.unsigned_abs())
	}
}

/// Checks everything about a batch that does not need chain state.
pub fn check_shape<AccountId: Ord>(batch: &Batch<AccountId>) -> Result<(), BatchShapeError> {
	if batch.seq_end < batch.seq_start {
		return Err(BatchShapeError::SeqRange);
	}
	let sorted = batch
		.deltas
		.windows(2)
		.all(|w| (&w[0].account, w[0].asset) < (&w[1].account, w[1].asset));
	if !sorted {
		return Err(BatchShapeError::DeltasNotSorted);
	}
	if batch.deltas.iter().any(|d| d.amount == 0) {
		return Err(BatchShapeError::ZeroDelta);
	}
	let mut sums: BTreeMap<AssetKind, i128> = BTreeMap::new();
	for delta in &batch.deltas {
		let current = sums.get(&delta.asset).copied().unwrap_or(0);
		let next = current
			.checked_add(delta.amount)
			.ok_or(BatchShapeError::Overflow)?;
		sums.insert(delta.asset, next);
	}
	if sums.values().any(|sum| *sum != 0) {
		return Err(BatchShapeError::NotConserved);
	}
	let mut ids: Vec<WithdrawId> = batch.withdrawals.iter().map(|w| w.id).collect();
	ids.sort_unstable();
	if ids.windows(2).any(|w| w[0] == w[1]) {
		return Err(BatchShapeError::DuplicateWithdrawal);
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{AssetKind::*, Batch, Delta, WithdrawAnswer};
	use alloc::vec;
	use scale_codec::{Decode, Encode};

	fn d(account: u64, asset: crate::AssetKind, amount: i128) -> Delta<u64> {
		Delta {
			account,
			asset,
			amount,
		}
	}

	fn batch(deltas: Vec<Delta<u64>>, withdrawals: Vec<WithdrawAnswer>) -> Batch<u64> {
		Batch {
			epoch: 0,
			batch_id: 1,
			seq_start: 1,
			seq_end: 10,
			deltas,
			withdrawals,
			inputs_root: [0; 32],
			fills_root: [0; 32],
		}
	}

	#[test]
	fn apply_delta_adds_and_subtracts() {
		assert_eq!(apply_delta(10, 5), Some(15));
		assert_eq!(apply_delta(10, -10), Some(0));
		assert_eq!(apply_delta(10, -11), None);
		assert_eq!(apply_delta(u128::MAX, 1), None);
		assert_eq!(apply_delta(0, i128::MIN), None);
	}

	#[test]
	fn valid_trade_passes() {
		// Account 1 buys 2 units of asset 7 from account 2 for 100 native, fee 1 to account 9.
		let b = batch(
			vec![
				d(1, Native, -101),
				d(1, Asset(7), 2),
				d(2, Native, 100),
				d(2, Asset(7), -2),
				d(9, Native, 1),
			],
			vec![WithdrawAnswer { id: 3, paid: 5 }],
		);
		assert_eq!(check_shape(&b), Ok(()));
	}

	#[test]
	fn rejects_bad_seq_range() {
		let mut b = batch(vec![], vec![]);
		b.seq_end = 0;
		assert_eq!(check_shape(&b), Err(BatchShapeError::SeqRange));
	}

	#[test]
	fn rejects_unsorted_and_duplicate_deltas() {
		let unsorted = batch(vec![d(2, Native, 1), d(1, Native, -1)], vec![]);
		assert_eq!(
			check_shape(&unsorted),
			Err(BatchShapeError::DeltasNotSorted)
		);
		let dup = batch(vec![d(1, Native, 1), d(1, Native, -1)], vec![]);
		assert_eq!(check_shape(&dup), Err(BatchShapeError::DeltasNotSorted));
	}

	#[test]
	fn rejects_zero_delta() {
		let b = batch(vec![d(1, Native, 0)], vec![]);
		assert_eq!(check_shape(&b), Err(BatchShapeError::ZeroDelta));
	}

	#[test]
	fn rejects_unconserved_asset() {
		let b = batch(vec![d(1, Native, -1), d(2, Native, 2)], vec![]);
		assert_eq!(check_shape(&b), Err(BatchShapeError::NotConserved));
	}

	#[test]
	fn rejects_sum_overflow() {
		let b = batch(
			vec![d(1, Native, i128::MAX), d(2, Native, i128::MAX)],
			vec![],
		);
		assert_eq!(check_shape(&b), Err(BatchShapeError::Overflow));
	}

	#[test]
	fn rejects_duplicate_withdrawals() {
		let b = batch(
			vec![],
			vec![
				WithdrawAnswer { id: 4, paid: 1 },
				WithdrawAnswer { id: 4, paid: 0 },
			],
		);
		assert_eq!(check_shape(&b), Err(BatchShapeError::DuplicateWithdrawal));
	}

	#[test]
	fn batch_codec_roundtrip() {
		let b = batch(vec![d(1, Asset(3), -4), d(2, Asset(3), 4)], vec![]);
		let decoded = Batch::<u64>::decode(&mut &b.encode()[..]).expect("decodes");
		assert_eq!(decoded, b);
	}
}
