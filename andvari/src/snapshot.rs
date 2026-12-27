//! Snapshots: the whole state after some record, as bytes. This module only encodes and checks;
//! where the bytes are stored is the caller's business.
//!
//! A ledger's is one [`frame`]. A fused exchange's is
//! `b"CLOBFUSE" | version: u32 LE | length of the ledger's: u64 LE | ledger's | matcher's`,
//! where the two are the snapshots of the halves, each with its own checksum.

use crate::{Fused, FusedError, Ledger, LedgerConfig};
use clob_engine_core::{
	decode_matcher_snapshot, encode_matcher_snapshot, frame, FeeInterval, FillCap,
};
use clob_primitives::Seq;

/// The first eight bytes of every encoded ledger snapshot.
pub const LEDGER_SNAPSHOT_MAGIC: [u8; 8] = *b"CLOBLEDG";
/// The version of the ledger snapshot format, which tracks the encoding of the ledger's state.
/// Bytes of any other version are refused, never skipped.
pub const LEDGER_SNAPSHOT_VERSION: u32 = 1;
/// The first eight bytes of every encoded fused snapshot.
pub const FUSED_SNAPSHOT_MAGIC: [u8; 8] = *b"CLOBFUSE";
/// The version of the wrapper around the two halves of a fused snapshot. Each half carries the
/// version of its own state.
pub const FUSED_SNAPSHOT_VERSION: u32 = 1;

/// Encodes a snapshot of `ledger` after record `ledger.last_seq()`. The [`LedgerConfig`] is not
/// in it.
pub fn encode_ledger_snapshot(ledger: &Ledger) -> Vec<u8> {
	frame::encode(
		LEDGER_SNAPSHOT_MAGIC,
		LEDGER_SNAPSHOT_VERSION,
		ledger.last_seq(),
		ledger,
	)
}

/// Decodes and checks a snapshot that must hold the state after record `seq`. Pass the
/// configuration the journal is written with: a snapshot cannot tell if it is wrong. The error
/// names the first check that failed.
///
/// The checksum and the hash find damage, not forgery: whoever writes the bytes can write both to
/// match. Take the bytes from a source you trust, or compare the state hash with one you trust.
pub fn decode_ledger_snapshot(
	bytes: &[u8],
	seq: Seq,
	config: LedgerConfig,
) -> Result<Ledger, &'static str> {
	let ledger = frame::decode(
		LEDGER_SNAPSHOT_MAGIC,
		LEDGER_SNAPSHOT_VERSION,
		bytes,
		seq,
		Ledger::from_stored,
	)?;
	if ledger.last_seq() != seq {
		return Err("the state is at another seq");
	}
	Ok(ledger.with_config(config))
}

/// Encodes a snapshot of `fused` after its last record. The arguments of [`Fused::new`] are
/// configuration and not in it. Fails with [`FusedError::Poisoned`] if a record left the halves
/// apart.
///
/// It does not check the state. One that holds more than `u128::MAX` of an asset in total, which
/// breaks the supply rule of [`Matcher`](clob_engine_core::Matcher), is encoded, but
/// [`decode_fused_snapshot`] refuses the bytes. So do not prune a journal because a snapshot was
/// written: decode it first.
pub fn encode_fused_snapshot(fused: &Fused) -> Result<Vec<u8>, FusedError> {
	fused.check_whole()?;
	let ledger = encode_ledger_snapshot(fused.ledger());
	let matcher = encode_matcher_snapshot(fused.matcher());
	// A `usize` has at most 64 bits.
	let ledger_len = (ledger.len() as u64).to_le_bytes();
	Ok([
		&FUSED_SNAPSHOT_MAGIC[..],
		&FUSED_SNAPSHOT_VERSION.to_le_bytes(),
		&ledger_len,
		&ledger,
		&matcher,
	]
	.concat())
}

/// Decodes and checks a snapshot that must hold the state after record `seq`: both halves, and
/// that they belong together. Pass the configuration the journal is written with, as to
/// [`Fused::new`]: a snapshot cannot tell if it is wrong. The error names the first check that
/// failed, and which half failed it.
///
/// The checksums and the hashes find damage, not forgery: whoever writes the bytes can write them
/// to match. Take the bytes from a source you trust, or compare the state hash with one you trust.
pub fn decode_fused_snapshot(
	bytes: &[u8],
	seq: Seq,
	fill_cap: FillCap,
	fee_interval: FeeInterval,
	withdraw_blocks: u32,
) -> Result<Fused, &'static str> {
	const SHORT: &str = "shorter than its header";
	let (magic, rest) = bytes.split_first_chunk::<8>().ok_or(SHORT)?;
	let (version, rest) = rest.split_first_chunk::<4>().ok_or(SHORT)?;
	let (ledger_len, halves) = rest.split_first_chunk::<8>().ok_or(SHORT)?;
	if *magic != FUSED_SNAPSHOT_MAGIC {
		return Err("bad magic");
	}
	if u32::from_le_bytes(*version) != FUSED_SNAPSHOT_VERSION {
		return Err("unknown version");
	}
	let (ledger, matcher) = usize::try_from(u64::from_le_bytes(*ledger_len))
		.ok()
		.and_then(|len| halves.split_at_checked(len))
		.ok_or("shorter than its ledger")?;
	Fused::join(
		decode_ledger_snapshot(ledger, seq, Fused::ledger_config(withdraw_blocks))
			.map_err(in_the_ledger)?,
		decode_matcher_snapshot(matcher, seq, fill_cap, fee_interval).map_err(in_the_matcher)?,
	)
}

/// Names the ledger in an error that a snapshot of either half can have. Any other error is about
/// something that only a ledger has.
fn in_the_ledger(error: &'static str) -> &'static str {
	match error {
		"shorter than its header" => "the ledger's snapshot is shorter than its header",
		"bad magic" => "the ledger's snapshot has a bad magic",
		"unknown version" => "the ledger's snapshot has an unknown version",
		"crc mismatch" => "the ledger's snapshot has a crc mismatch",
		"taken at another seq" => "the ledger's snapshot was taken at another seq",
		"state hash mismatch" => "the ledger's snapshot has a state hash mismatch",
		"the state does not decode" => "the ledger's state does not decode",
		"the state is not in its canonical encoding" => {
			"the ledger's state is not in its canonical encoding"
		}
		"the state is at another seq" => "the ledger's state is at another seq",
		"a market has an invalid config" => "a market of the ledger has an invalid config",
		other => other,
	}
}

/// The same for the matcher.
fn in_the_matcher(error: &'static str) -> &'static str {
	match error {
		"shorter than its header" => "the matcher's snapshot is shorter than its header",
		"bad magic" => "the matcher's snapshot has a bad magic",
		"unknown version" => "the matcher's snapshot has an unknown version",
		"crc mismatch" => "the matcher's snapshot has a crc mismatch",
		"taken at another seq" => "the matcher's snapshot was taken at another seq",
		"state hash mismatch" => "the matcher's snapshot has a state hash mismatch",
		"the state does not decode" => "the matcher's state does not decode",
		"the state is not in its canonical encoding" => {
			"the matcher's state is not in its canonical encoding"
		}
		"the state is at another seq" => "the matcher's state is at another seq",
		"a market has an invalid config or price" => {
			"a market of the matcher has an invalid config or price"
		}
		other => other,
	}
}
