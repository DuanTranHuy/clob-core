use scale_codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;

/// A tradable asset: the chain's native token or a `pallet-assets` id.
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	PartialOrd,
	Ord,
	Hash,
	Encode,
	Decode,
	DecodeWithMemTracking,
	MaxEncodedLen,
	TypeInfo
)]
pub enum AssetKind {
	/// The chain's native token.
	Native,
	/// A `pallet-assets` token by its asset id.
	Asset(u32),
}
