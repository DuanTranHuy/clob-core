//! The frame every snapshot of one state machine is stored in. It says what the bytes are and
//! finds damage; what they mean is the state's business.
//!
//! Layout: `magic: 8 bytes | version: u32 LE | crc32(body): u32 LE | body`, where
//! `body = seq: u64 LE | keccak256(state): 32 bytes | state` and `state` is the SCALE encoding
//! of the state after record `seq`.
//!
//! The checksum and the hash find damage, not forgery: whoever writes the bytes can write both to
//! match. Take the bytes from a source you trust, or compare the state hash with one you trust.

use crate::hash::keccak256;
use clob_primitives::Seq;
use scale_codec::{Decode, DecodeAll, Encode};

/// Where the checksum starts: after the magic and the version.
const CRC_AT: usize = 12;
/// Where the body starts, with the seq.
const BODY_AT: usize = 16;
/// Where the hash of the state starts.
const HASH_AT: usize = 24;
/// Where the state starts.
const STATE_AT: usize = 56;

/// Frames `state`, the state after record `seq`.
pub fn encode<T: Encode>(magic: [u8; 8], version: u32, seq: Seq, state: &T) -> Vec<u8> {
	// The state is encoded once, in place, and hashed where it lies.
	let mut bytes = Vec::with_capacity(STATE_AT + state.size_hint());
	bytes.resize(STATE_AT, 0);
	state.encode_to(&mut bytes);
	let state_hash = keccak256(&bytes[STATE_AT..]);
	bytes[HASH_AT..STATE_AT].copy_from_slice(&state_hash);
	bytes[BODY_AT..HASH_AT].copy_from_slice(&seq.to_le_bytes());
	let crc = crc32fast::hash(&bytes[BODY_AT..]);
	bytes[CRC_AT..BODY_AT].copy_from_slice(&crc.to_le_bytes());
	bytes[8..CRC_AT].copy_from_slice(&version.to_le_bytes());
	bytes[..8].copy_from_slice(&magic);
	bytes
}

/// Reads a state framed with the same `magic` and `version` after record `seq`. `S` is what is
/// stored, with no check of its own, and `build` checks it and makes the state of it. The error
/// names the first check that failed, those of `build` included. Bytes that are not exactly what
/// [`encode`] writes for the state are refused, so trailing bytes and repeated or unsorted map
/// keys are too.
///
/// The caller checks that the state itself is at `seq`.
pub fn decode<S: Decode, T: Encode>(
	magic: [u8; 8],
	version: u32,
	bytes: &[u8],
	seq: Seq,
	build: impl FnOnce(S) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
	let (head, state) = bytes
		.split_first_chunk::<STATE_AT>()
		.ok_or("shorter than its header")?;
	if head[..8] != magic {
		return Err("bad magic");
	}
	if head[8..CRC_AT] != version.to_le_bytes() {
		return Err("unknown version");
	}
	if head[CRC_AT..BODY_AT] != crc32fast::hash(&bytes[BODY_AT..]).to_le_bytes() {
		return Err("crc mismatch");
	}
	if head[BODY_AT..HASH_AT] != seq.to_le_bytes() {
		return Err("taken at another seq");
	}
	if head[HASH_AT..] != keccak256(state) {
		return Err("state hash mismatch");
	}
	let stored = S::decode_all(&mut &state[..]).map_err(|_| "the state does not decode")?;
	let decoded = build(stored)?;
	if decoded.encode() != state {
		return Err("the state is not in its canonical encoding");
	}
	Ok(decoded)
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::collections::{BTreeMap, BTreeSet};

	const MAGIC: [u8; 8] = *b"TESTTEST";

	fn read<T: Decode + Encode>(bytes: &[u8]) -> Result<T, &'static str> {
		decode(MAGIC, 3, bytes, 9, Ok::<T, _>)
	}

	#[test]
	fn the_layout_is_what_the_docs_say() {
		let state = vec![1u8, 2];
		let bytes = encode(MAGIC, 3, 9, &state);
		let mut body = 9u64.to_le_bytes().to_vec();
		body.extend(keccak256(&state.encode()));
		body.extend(state.encode());
		let mut expected = MAGIC.to_vec();
		expected.extend(3u32.to_le_bytes());
		expected.extend(crc32fast::hash(&body).to_le_bytes());
		expected.extend(body);
		assert_eq!(bytes, expected);
		assert_eq!(read(&bytes), Ok(state));
	}

	#[test]
	fn each_check_has_its_error() {
		let good = encode(MAGIC, 3, 9, &7u64);
		let at = |magic, version, seq| decode(magic, version, &good, seq, Ok::<u64, _>);
		assert_eq!(read::<u64>(&good[..55]), Err("shorter than its header"));
		assert_eq!(at(*b"TESTTESS", 3, 9), Err("bad magic"));
		assert_eq!(at(MAGIC, 4, 9), Err("unknown version"));
		assert_eq!(at(MAGIC, 3, 8), Err("taken at another seq"));
		let mut longer = good.clone();
		longer.push(0);
		assert_eq!(read::<u64>(&longer), Err("crc mismatch"));
		let mut rehashed = good.clone();
		rehashed[HASH_AT] ^= 1;
		let crc = crc32fast::hash(&rehashed[BODY_AT..]).to_le_bytes();
		rehashed[CRC_AT..BODY_AT].copy_from_slice(&crc);
		assert_eq!(read::<u64>(&rehashed), Err("state hash mismatch"));
		let trailing = encode(MAGIC, 3, 9, &(7u64, 0u8));
		assert_eq!(read::<u64>(&trailing), Err("the state does not decode"));
		let refuse = |_: u64| Err::<u64, _>("too small");
		assert_eq!(decode(MAGIC, 3, &good, 9, refuse), Err("too small"));
	}

	#[test]
	fn a_map_with_unsorted_or_repeated_keys_is_refused() {
		for keys in [vec![2u8, 1], vec![1, 1]] {
			let bytes = encode(MAGIC, 3, 9, &keys);
			assert_eq!(
				read::<BTreeSet<u8>>(&bytes),
				Err("the state is not in its canonical encoding")
			);
		}
		let map = BTreeMap::from([(1u8, 2u8), (3, 4)]);
		assert_eq!(read(&encode(MAGIC, 3, 9, &map)), Ok(map));
	}
}
