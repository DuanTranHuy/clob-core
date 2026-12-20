use crate::AssetKind;
use alloc::vec::Vec;
use scale_codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;

/// Settlement batch number. The chain accepts only one more than its last settled batch id.
pub type BatchId = u64;
/// Sequence number of a journal record, from 1.
pub type Seq = u64;
/// Id of a withdraw request, assigned on chain.
pub type WithdrawId = u64;
/// Settlement epoch. The chain refuses a batch of any epoch but the current one.
pub type Epoch = u32;
/// A Keccak-256 Merkle root.
pub type Root = [u8; 32];

/// Net change of one account's balance of one asset within a batch.
#[derive(
	Clone,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	MaxEncodedLen,
	TypeInfo
)]
pub struct Delta<AccountId> {
	/// The account whose balance changes.
	pub account: AccountId,
	/// The asset that changes.
	pub asset: AssetKind,
	/// Signed change in the asset's smallest units; never 0 in a valid batch.
	pub amount: i128,
}

/// The engine's answer to a withdraw request. `paid == 0` rejects it.
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	MaxEncodedLen,
	TypeInfo
)]
pub struct WithdrawAnswer {
	/// The withdraw request answered.
	pub id: WithdrawId,
	/// Amount paid out in the asset's smallest units; 0 rejects the request.
	pub paid: u128,
}

/// One settlement batch covering journal inputs `seq_start..=seq_end`.
#[derive(
	Clone,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo
)]
pub struct Batch<AccountId> {
	/// The epoch the batch belongs to.
	pub epoch: Epoch,
	/// The batch number.
	pub batch_id: BatchId,
	/// First journal record covered.
	pub seq_start: Seq,
	/// Last journal record covered.
	pub seq_end: Seq,
	/// Strictly sorted by `(account, asset)`, no zero amounts.
	pub deltas: Vec<Delta<AccountId>>,
	/// Applied after `deltas`. Ids are unique.
	pub withdrawals: Vec<WithdrawAnswer>,
	/// Merkle root of the covered records' SCALE encodings.
	pub inputs_root: Root,
	/// Merkle root of the fills those records made.
	pub fills_root: Root,
}
