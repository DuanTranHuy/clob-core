//! Snapshot encoding: the whole engine state after some record, as bytes. This module only
//! encodes and checks; where the bytes are stored is the caller's business.
//!
//! Layout: `b"CLOBSNAP" | version: u32 LE | crc32(body): u32 LE | body`, where
//! `body = SCALE(Snapshot)`.

use crate::{hash::keccak256, Engine};
use clob_primitives::{Root, Seq};
use scale_codec::{Decode, DecodeAll, Encode};

/// The first eight bytes of every encoded snapshot.
pub const SNAPSHOT_MAGIC: [u8; 8] = *b"CLOBSNAP";
/// The snapshot format version, which tracks the engine's state encoding.
///
/// Version 2 appended the engine's chain cursor. Version 3 follows the order controls: the
/// market config gained three fields and the engine state will follow. Version 4 appended the
/// engine's agent grants, and version 5 added each grant's key. Version 6 follows amend: each
/// resting order and book key gained its queue priority, and each order its time in force.
/// Version 7 appended the engine's stop orders: the stops, their trigger index, and the
/// triggered queue.
///
/// Every published release so far (0.1.x) writes and reads version 7; versions 1 to 6 were never
/// published. Bytes of any other version are refused, never skipped. A release that raises this
/// says in the changelog whether records written by older releases still replay.
pub const SNAPSHOT_VERSION: u32 = 7;
/// Magic, version, and body checksum.
pub(crate) const SNAPSHOT_HEADER_LEN: usize = 16;

/// The engine state after record `seq`, with its state hash.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Snapshot {
	/// The last record applied to `engine`.
	pub seq: Seq,
	/// `engine.state_hash()` when written; checked again on decode.
	pub state_hash: Root,
	/// The engine state.
	pub engine: Engine,
}

/// Where the engine state starts in a snapshot body: after the seq and the state hash.
const STATE_AT: usize = core::mem::size_of::<Seq>() + core::mem::size_of::<Root>();

/// Encodes a snapshot of `engine` after record `engine.last_seq()`, header included.
pub fn encode_snapshot(engine: &Engine) -> Vec<u8> {
	// The same bytes as `Snapshot { seq, state_hash, engine }.encode()`: a struct encodes as
	// its fields one after another. The state is encoded once, in place, and hashed where it
	// lies; `engine.state_hash()` would encode all of it a second time.
	let mut body = Vec::with_capacity(STATE_AT + engine.size_hint());
	engine.last_seq().encode_to(&mut body);
	body.extend_from_slice(&Root::default());
	engine.encode_to(&mut body);
	if let Some((head, state)) = body.split_at_mut_checked(STATE_AT) {
		let state_hash = keccak256(state);
		if let Some(slot) = head.last_chunk_mut::<{ core::mem::size_of::<Root>() }>() {
			*slot = state_hash;
		}
	}
	let mut bytes = Vec::with_capacity(SNAPSHOT_HEADER_LEN + body.len());
	bytes.extend_from_slice(&SNAPSHOT_MAGIC);
	bytes.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
	bytes.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
	bytes.extend_from_slice(&body);
	bytes
}

/// The version in the header of bytes that start with the snapshot magic, or `None` for
/// anything else.
pub fn snapshot_version(bytes: &[u8]) -> Option<u32> {
	let (header, _) = bytes.split_first_chunk::<SNAPSHOT_HEADER_LEN>()?;
	let [m0, m1, m2, m3, m4, m5, m6, m7, v0, v1, v2, v3, ..] = *header;
	([m0, m1, m2, m3, m4, m5, m6, m7] == SNAPSHOT_MAGIC)
		.then(|| u32::from_le_bytes([v0, v1, v2, v3]))
}

/// Decodes and checks a snapshot that must hold the state after record `seq`: header,
/// version, checksum, body, seq, and state hash. The error names the first failed check.
pub fn decode_snapshot(bytes: &[u8], seq: Seq) -> Result<Snapshot, &'static str> {
	let (header, body) = bytes
		.split_first_chunk::<SNAPSHOT_HEADER_LEN>()
		.ok_or("shorter than its header")?;
	let [m0, m1, m2, m3, m4, m5, m6, m7, v0, v1, v2, v3, c0, c1, c2, c3] = *header;
	if [m0, m1, m2, m3, m4, m5, m6, m7] != SNAPSHOT_MAGIC {
		return Err("bad magic");
	}
	if u32::from_le_bytes([v0, v1, v2, v3]) != SNAPSHOT_VERSION {
		return Err("unknown version");
	}
	if u32::from_le_bytes([c0, c1, c2, c3]) != crc32fast::hash(body) {
		return Err("crc mismatch");
	}
	let snapshot = Snapshot::decode_all(&mut &body[..]).map_err(|_| "body does not decode")?;
	if snapshot.seq != seq || snapshot.engine.last_seq() != seq {
		return Err("seq does not match the file name");
	}
	if snapshot.engine.state_hash() != snapshot.state_hash {
		return Err("state hash mismatch");
	}
	Ok(snapshot)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		engine::tests::{acct, limit, market_created, BASE, QUOTE},
		AccountId, Input, Record, Side,
	};

	/// The bytes `encode_snapshot` wrote when it encoded the state twice.
	fn encoded_twice(engine: &Engine) -> Vec<u8> {
		let body = (engine.last_seq(), engine.state_hash(), engine).encode();
		let mut bytes = Vec::new();
		bytes.extend_from_slice(&SNAPSHOT_MAGIC);
		bytes.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
		bytes.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
		bytes.extend_from_slice(&body);
		bytes
	}

	#[test]
	fn one_pass_writes_the_bytes_two_passes_wrote() {
		// Balances, a resting order on each side, a trade, and used nonces.
		let mut inputs = vec![
			Input::TreasurySet {
				account: AccountId([100; 20]),
			},
			Input::FeeAccountSet {
				account: AccountId([101; 20]),
			},
			market_created(0, 0),
		];
		for n in 1..=3 {
			for asset in [BASE, QUOTE] {
				inputs.push(Input::Deposited {
					who: acct(n),
					asset,
					amount: 1_000_000,
				});
			}
		}
		inputs.push(Input::PlaceOrder(limit(acct(1), Side::Sell, 52, 5, 1)));
		inputs.push(Input::PlaceOrder(limit(acct(2), Side::Buy, 48, 5, 1)));
		inputs.push(Input::PlaceOrder(limit(acct(3), Side::Buy, 52, 2, 1)));
		let mut traded = Engine::default();
		for (seq, input) in (1..).zip(inputs) {
			let record = Record {
				seq,
				timestamp: seq,
				input,
			};
			traded.apply(&record).expect("applies");
		}
		assert_eq!(traded.open_orders().count(), 2);
		for engine in [Engine::default(), traded] {
			let bytes = encode_snapshot(&engine);
			assert_eq!(bytes, encoded_twice(&engine));
			let snapshot = decode_snapshot(&bytes, engine.last_seq()).expect("decodes");
			assert_eq!(snapshot.engine, engine);
			assert_eq!(snapshot.state_hash, engine.state_hash());
			assert_eq!(
				snapshot,
				Snapshot::decode(&mut &bytes[SNAPSHOT_HEADER_LEN..]).unwrap()
			);
		}
	}
}
