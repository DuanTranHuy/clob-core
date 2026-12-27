//! What decoding a ledger snapshot refuses. The harness checks after every record of every test
//! that a good one gives the same ledger back; `tests/format.rs` pins the bytes.

use super::*;
use crate::{
	decode_ledger_snapshot, encode_ledger_snapshot, ledger::Payout, ApproveAgent, LedgerConfig,
	LEDGER_SNAPSHOT_MAGIC, LEDGER_SNAPSHOT_VERSION,
};
use clob_engine_core::frame;
use scale_codec::{Encode, Output as Sink};

/// `ledger` after a snapshot, with the configuration it had.
pub(super) fn restored(ledger: &Ledger) -> Ledger {
	let bytes = encode_ledger_snapshot(ledger);
	decode_ledger_snapshot(&bytes, ledger.last_seq, ledger.config.clone()).expect("decodes")
}

fn decode(bytes: &[u8], seq: Seq) -> Result<Ledger, &'static str> {
	decode_ledger_snapshot(bytes, seq, LedgerConfig::default())
}

/// A payout under request 1, request 2 waiting, an open leg, and a grant.
fn busy() -> Harness {
	let mut h = Harness::listed();
	h.apply(Input::ChainBlock {
		number: 5,
		hash: [5; 32],
		timestamp_ms: 5,
		inputs: 9,
	});
	h.deposit(acct(1), QUOTE, 10_000);
	h.apply(Input::ApproveAgent(ApproveAgent {
		account: acct(1),
		agent_key: [4; 65],
		key_type: 1,
		agent_id: [5; 32],
		nonce: 1,
		expiry: 1_000_000,
	}));
	h.place(limit(acct(1), Side::Buy, 50, 1, 2));
	for (id, amount) in [(1, 100), (2, 10_000)] {
		h.apply(Input::WithdrawRequested {
			id,
			who: acct(1),
			asset: QUOTE,
			amount,
		});
	}
	assert!(h.ledger.payout(1).is_some() && h.ledger.waiting(2).is_some());
	h
}

#[test]
fn a_snapshot_of_an_impossible_state_is_refused() {
	type Fault = fn(&mut Ledger);
	let payout = |amount| Payout {
		who: acct(1),
		asset: QUOTE,
		amount,
	};
	let faults: [(&str, Fault); 6] = [
		("a market has an invalid config", |l| {
			l.markets.get_mut(&0).unwrap().lot_size = 0
		}),
		(
			"no legs, or legs in a market that is not listed, are stored",
			|l| l.markets.clear(),
		),
		(
			"no legs, or legs in a market that is not listed, are stored",
			|l| {
				l.rows.change(&acct(2), |row| row.store_no_legs(0));
			},
		),
		("an account without agent grants is stored", |l| {
			l.agents.insert(acct(2), Default::default());
		}),
		("a chain block has more inputs than it announced", |l| {
			l.chain.as_mut().unwrap().seen = 10
		}),
		("a withdraw request waits for nothing", |l| {
			l.waiting.get_mut(&2).unwrap().amount = 0
		}),
	];
	let h = busy();
	let refused = |ledger: &Ledger, why| {
		assert_eq!(ledger.check_state(), Err(why));
		let bytes = encode_ledger_snapshot(ledger);
		assert_eq!(decode(&bytes, ledger.last_seq), Err(why));
	};
	for (why, fault) in faults {
		let mut broken = h.ledger.clone();
		fault(&mut broken);
		refused(&broken, why);
	}
	let mut broken = h.ledger.clone();
	broken
		.rows
		.change(&acct(2), |row| row.window = Some(Default::default()));
	assert_eq!(
		decode(&encode_ledger_snapshot(&broken), broken.last_seq),
		Err("a nonce window is empty or too long")
	);
	for (id, amount, why) in [
		(1, 0, "a payout of nothing is stored"),
		(2, 5, "a withdraw request waits that is answered already"),
	] {
		let mut broken = h.ledger.clone();
		broken.payouts.insert(id, payout(amount));
		refused(&broken, why);
	}
}

#[test]
fn a_ledger_snapshot_of_another_kind_or_seq_is_refused() {
	let h = busy();
	let seq = h.ledger.last_seq;
	let good = encode_ledger_snapshot(&h.ledger);
	assert_eq!(decode(&good, seq), Ok(h.ledger.clone()));
	assert_eq!(decode(&good, seq - 1), Err("taken at another seq"));
	let mut other = good.clone();
	other[8] += 1;
	assert_eq!(decode(&other, seq), Err("unknown version"));
	let matcher = clob_engine_core::encode_matcher_snapshot(&Default::default());
	assert_eq!(decode(&matcher, 0), Err("bad magic"));
	let (magic, version) = (LEDGER_SNAPSHOT_MAGIC, LEDGER_SNAPSHOT_VERSION);
	let lying = frame::encode(magic, version, seq + 1, &h.ledger);
	assert_eq!(decode(&lying, seq + 1), Err("the state is at another seq"));
}

/// Bytes that encode as themselves, to frame a damaged state with a good checksum and hash.
struct Raw(Vec<u8>);

impl Encode for Raw {
	fn encode_to<T: Sink + ?Sized>(&self, dest: &mut T) {
		dest.write(&self.0);
	}
}

/// Whatever the bytes, decoding answers, and what it lets through encodes to the same bytes.
#[test]
fn a_damaged_ledger_snapshot_never_panics() {
	let h = busy();
	let (seq, state) = (h.ledger.last_seq, h.ledger.encode());
	let framed = |state| {
		let (magic, version) = (LEDGER_SNAPSHOT_MAGIC, LEDGER_SNAPSHOT_VERSION);
		frame::encode(magic, version, seq, &Raw(state))
	};
	assert_eq!(framed(state.clone()), encode_ledger_snapshot(&h.ledger));
	for at in 0..state.len() {
		assert!(decode(&framed(state[..at].to_vec()), seq).is_err());
		for change in [1, 0x80, 0xff] {
			let mut damaged = state.clone();
			damaged[at] ^= change;
			if let Ok(ledger) = decode(&framed(damaged.clone()), seq) {
				assert_eq!(ledger.encode(), damaged);
			}
		}
	}
	let whole = encode_ledger_snapshot(&h.ledger);
	for at in 0..whole.len() {
		assert!(decode(&whole[..at], seq).is_err());
		let mut damaged = whole.clone();
		damaged[at] ^= 1;
		assert!(decode(&damaged, seq).is_err());
	}
}
