//! What decoding a fused snapshot refuses: bytes that are not one, and two good halves that do not
//! belong together. The harness checks after every record that a good one gives the same exchange
//! back; `tests/format.rs` pins the bytes.

use super::*;
use crate::{decode_fused_snapshot, encode_fused_snapshot};
use clob_engine_core::{CancelOrder, CancelTarget, MatcherRecord, Source};

/// `fused` after a snapshot, with the configuration every harness has.
pub(super) fn restored(fused: &Fused) -> Fused {
	decode(&encode_fused_snapshot(fused), fused.ledger().last_seq()).expect("decodes")
}

fn decode(bytes: &[u8], seq: Seq) -> Result<Fused, &'static str> {
	decode_fused_snapshot(bytes, seq, FillCap::default(), FeeInterval::default(), 20)
}

/// Account 1 holds 1,000 and has an order for 500 of it.
fn with_an_order() -> Harness {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_000);
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	h
}

#[test]
fn halves_that_disagree_are_refused() {
	let h = with_an_order();
	let seq = h.next_seq();
	let treasury = || Input::TreasurySet { account: TREASURY };
	let advance = || MatcherInput::Advance;
	let updated = MarketConfig {
		max_open_orders: 9,
		..config()
	};
	let cancel = |source_seq| MatcherInput::Message {
		source: Source {
			from: LEDGER_GROUP,
			seq: source_seq,
		},
		message: Message::Cancel {
			cancel: CancelOrder {
				account: acct(1),
				market: 0,
				target: CancelTarget::Nonce(9),
				signer: Signer::Account,
			},
		},
	};
	let mode = EngineMode::Draining;
	let later = h.now + 1;
	let cases = [
		("nothing", treasury(), advance(), h.now, None),
		("seen", treasury(), cancel(seq), h.now, None),
		("time", treasury(), advance(), later, Some("time")),
		(
			"mode",
			Input::ModeChanged { mode },
			advance(),
			h.now,
			Some("mode"),
		),
		(
			"fee account",
			Input::FeeAccountSet { account: acct(9) },
			advance(),
			h.now,
			Some("fee account"),
		),
		(
			"a market more",
			market_created(1, config()),
			advance(),
			h.now,
			Some("markets"),
		),
		(
			"a market's rules",
			treasury(),
			MatcherInput::MarketUpdated {
				id: 0,
				config: updated,
			},
			h.now,
			Some("markets"),
		),
		(
			"a leg",
			Input::PlaceOrder(limit(acct(1), Side::Buy, 50, 1, 2)),
			advance(),
			h.now,
			Some("open orders"),
		),
		(
			"a request",
			Input::WithdrawRequested {
				id: 1,
				who: acct(1),
				asset: QUOTE,
				amount: 900,
			},
			advance(),
			h.now,
			Some("a withdraw request waits"),
		),
		(
			"a message from the future",
			treasury(),
			cancel(seq + 1),
			h.now,
			Some("messages"),
		),
	];
	for (what, input, matcher_input, timestamp, expected) in cases {
		let mut fused = h.fused.clone();
		fused.ledger.apply(&h.record(input)).expect("applies");
		let record = MatcherRecord {
			seq,
			timestamp,
			input: matcher_input,
		};
		fused.matcher.apply(&record).expect("applies");
		let decoded = decode(&encode_fused_snapshot(&fused), seq);
		match expected {
			None => assert_eq!(decoded, Ok(fused), "{what}"),
			Some(part) => {
				let error = decoded.expect_err(what);
				assert!(error.contains(part), "{what}: {error}");
			}
		}
	}

	let mut ahead = h.fused.clone();
	let returns = Returns {
		from: MATCHER_GROUP,
		first: seq,
		last: seq,
		credits: vec![],
		closed: vec![],
		released: vec![],
	};
	ahead.ledger.receive(&returns).expect("applies");
	let error = decode(&encode_fused_snapshot(&ahead), seq - 1).expect_err("ahead");
	assert!(error.contains("messages"), "{error}");

	// One half a record behind: its own snapshot is good, but not at this seq.
	let mut behind = h.fused.clone();
	behind.ledger.apply(&h.record(treasury())).expect("applies");
	assert_eq!(
		decode(&encode_fused_snapshot(&behind), seq),
		Err("taken at another seq")
	);
}

#[test]
fn a_damaged_fused_snapshot_is_refused() {
	let h = with_an_order();
	let seq = h.fused.ledger().last_seq();
	let good = encode_fused_snapshot(&h.fused);
	for at in 0..good.len() {
		assert!(decode(&good[..at], seq).is_err(), "cut at {at}");
		for change in [1, 0x80, 0xff] {
			let mut damaged = good.clone();
			damaged[at] ^= change;
			assert!(decode(&damaged, seq).is_err(), "changed at {at}");
		}
	}
	let mut longer = good.clone();
	longer.push(0);
	assert!(decode(&longer, seq).is_err());
	let mut newer = good.clone();
	newer[8] += 1;
	assert_eq!(decode(&newer, seq), Err("unknown version"));
	assert_eq!(decode(&good[20..], seq), Err("bad magic"));
}
