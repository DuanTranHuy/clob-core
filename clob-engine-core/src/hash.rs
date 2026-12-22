//! Keccak-256 hashing and the binary Merkle tree behind `inputs_root` and `fills_root`.
//!
//! - Hash: Keccak-256 (the EVM's `keccak256`).
//! - Leaf: `keccak256(0x00 || SCALE(item))`.
//! - Node: `keccak256(0x01 || left || right)`. The tags keep a leaf from passing as a node.
//! - Odd level: the last node moves up unchanged (it is not paired with itself).
//! - One leaf: the root is that leaf's hash. No leaves: the root is 32 zero bytes.

use clob_primitives::Root;
use scale_codec::Encode;
use sha3::{Digest, Keccak256};

pub(crate) const LEAF_TAG: u8 = 0x00;
pub(crate) const NODE_TAG: u8 = 0x01;
/// Root of a tree with no leaves.
pub const EMPTY_ROOT: Root = [0u8; 32];

/// Keccak-256 of `data`.
pub(crate) fn keccak256(data: &[u8]) -> Root {
	Keccak256::digest(data).into()
}

/// Hash of one SCALE-encoded leaf.
pub(crate) fn leaf_hash(encoded: &[u8]) -> Root {
	let mut hasher = Keccak256::new();
	hasher.update([LEAF_TAG]);
	hasher.update(encoded);
	hasher.finalize().into()
}

fn node_hash(left: &Root, right: &Root) -> Root {
	let mut hasher = Keccak256::new();
	hasher.update([NODE_TAG]);
	hasher.update(left);
	hasher.update(right);
	hasher.finalize().into()
}

/// Merkle root over leaf hashes, in order.
pub(crate) fn merkle_root(leaves: &[Root]) -> Root {
	let mut level = leaves.to_vec();
	while level.len() > 1 {
		let (pairs, odd) = level.as_chunks::<2>();
		let mut next: Vec<Root> = pairs
			.iter()
			.map(|[left, right]| node_hash(left, right))
			.collect();
		next.extend_from_slice(odd);
		level = next;
	}
	level.first().copied().unwrap_or(EMPTY_ROOT)
}

/// Merkle root over the SCALE encodings of `items`, in order.
pub(crate) fn root_of<T: Encode>(items: &[T]) -> Root {
	let leaves: Vec<Root> = items.iter().map(|item| leaf_hash(&item.encode())).collect();
	merkle_root(&leaves)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn hex(bytes: &Root) -> String {
		bytes.iter().map(|b| format!("{b:02x}")).collect()
	}

	#[test]
	fn keccak_matches_the_evm() {
		assert_eq!(
			hex(&keccak256(b"")),
			"c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
		);
	}

	#[test]
	fn empty_and_single_leaf_roots() {
		assert_eq!(merkle_root(&[]), EMPTY_ROOT);
		let leaf = leaf_hash(b"a");
		assert_eq!(merkle_root(&[leaf]), leaf);
	}

	#[test]
	fn leaf_hash_is_tagged() {
		let mut tagged = vec![LEAF_TAG];
		tagged.extend_from_slice(b"a");
		assert_eq!(leaf_hash(b"a"), keccak256(&tagged));
		assert_ne!(leaf_hash(b"a"), keccak256(b"a"));
	}

	#[test]
	fn pairs_and_promotes_the_odd_node() {
		let [a, b, c] = [leaf_hash(b"a"), leaf_hash(b"b"), leaf_hash(b"c")];
		let ab = node_hash(&a, &b);
		assert_eq!(merkle_root(&[a, b]), ab);
		assert_eq!(merkle_root(&[a, b, c]), node_hash(&ab, &c));
		assert_ne!(merkle_root(&[a, b]), merkle_root(&[b, a]));
		// The odd node is promoted, not paired with itself, so [a, b, c] != [a, b, c, c].
		assert_ne!(merkle_root(&[a, b, c]), merkle_root(&[a, b, c, c]));
	}

	#[test]
	fn node_hash_is_tagged() {
		let [a, b] = [leaf_hash(b"a"), leaf_hash(b"b")];
		let mut tagged = vec![NODE_TAG];
		tagged.extend_from_slice(&a);
		tagged.extend_from_slice(&b);
		assert_eq!(node_hash(&a, &b), keccak256(&tagged));
	}

	#[test]
	fn root_of_hashes_scale_encodings() {
		let items = [1u32, 2, 3];
		let leaves: Vec<Root> = items.iter().map(|i| leaf_hash(&i.encode())).collect();
		assert_eq!(root_of(&items), merkle_root(&leaves));
	}
}

// Test line for the release workflow.
