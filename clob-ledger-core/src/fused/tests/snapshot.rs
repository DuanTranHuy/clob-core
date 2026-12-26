//! What decoding a fused snapshot refuses: bytes that are not one, and two good halves that do not
//! belong together. The harness checks after every record that a good one gives the same exchange
//! back; `tests/format.rs` pins the bytes.

use super::*;
use crate::{decode_fused_snapshot, encode_fused_snapshot, encode_ledger_snapshot};
use clob_engine_core::{
	encode_matcher_snapshot, frame, CancelOrder, CancelTarget, Funds, GroupId, Market,
	MatcherRecord, OrderId, Source, Stop, MATCHER_SNAPSHOT_MAGIC, MATCHER_SNAPSHOT_VERSION,
};
use scale_codec::{Decode, Encode, Output as Sink};
use std::collections::{BTreeMap, BTreeSet};

/// `fused` after a snapshot, with the configuration every harness has.
pub(super) fn restored(fused: &Fused) -> Fused {
	decode(
		&encode_fused_snapshot(fused).expect("whole"),
		fused.ledger().last_seq(),
	)
	.expect("decodes")
}

fn decode(bytes: &[u8], seq: Seq) -> Result<Fused, &'static str> {
	decode_fused_snapshot(bytes, seq, FillCap::default(), FeeInterval::default(), 20)
}

/// Account 1 holds 1,100 and has an order for 500 of it.
fn with_an_order() -> Harness {
	let mut h = Harness::listed();
	h.deposit(acct(1), QUOTE, 1_100);
	h.place(limit(acct(1), Side::Buy, 50, 1, 1));
	h
}

fn quote(amount: u128) -> Funds {
	Funds {
		asset: QUOTE,
		amount,
	}
}

/// A stop-limit buy of one lot that locks 520.
fn stop(account: AccountId, nonce: u64) -> PlaceStop {
	PlaceStop {
		account,
		market: 0,
		side: Side::Buy,
		kind: StopKind::Limit,
		trigger_ticks: 52,
		price_ticks: 52,
		qty_lots: 1,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	}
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
			"an order's nonce",
			Input::PlaceOrder(limit(acct(1), Side::Buy, 50, 1, 2)),
			MatcherInput::Message {
				source: Source {
					from: LEDGER_GROUP,
					seq,
				},
				message: Message::Place {
					order: limit(acct(1), Side::Buy, 50, 1, 3),
					funds: quote(500),
				},
			},
			h.now,
			Some("nonce that is not spent"),
		),
		(
			"a stop's nonce",
			Input::PlaceStop(stop(acct(1), 2)),
			MatcherInput::Message {
				source: Source {
					from: LEDGER_GROUP,
					seq,
				},
				message: Message::PlaceStop {
					stop: stop(acct(1), 3),
					funds: quote(520),
				},
			},
			h.now,
			Some("nonce that is not spent"),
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
		let decoded = decode(&encode_fused_snapshot(&fused).expect("whole"), seq);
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
	let error = decode(&encode_fused_snapshot(&ahead).expect("whole"), seq - 1).expect_err("ahead");
	assert!(error.contains("messages"), "{error}");

	// One half a record behind: its own snapshot is good, but not at this seq.
	let mut behind = h.fused.clone();
	behind.ledger.apply(&h.record(treasury())).expect("applies");
	assert_eq!(
		decode(&encode_fused_snapshot(&behind).expect("whole"), seq),
		Err("the matcher's snapshot was taken at another seq")
	);
}

/// The checksum of a frame, bit by bit.
fn crc32(bytes: &[u8]) -> u32 {
	!bytes.iter().fold(u32::MAX, |crc, byte| {
		(0..8).fold(crc ^ u32::from(*byte), |crc, _| {
			(crc >> 1) ^ (0xedb8_8320 * (crc & 1))
		})
	})
}

/// State bytes that go into a frame as they are.
struct Raw(Vec<u8>);

impl Encode for Raw {
	fn encode_to<T: Sink + ?Sized>(&self, dest: &mut T) {
		dest.write(&self.0);
	}
}

/// Every error that either half can have says which one it was.
#[test]
fn an_error_of_either_half_names_the_half() {
	let h = with_an_order();
	let seq = h.fused.ledger().last_seq();
	let join = |ledger: &[u8], matcher: &[u8]| {
		let good = encode_fused_snapshot(&h.fused).expect("whole");
		let length = (ledger.len() as u64).to_le_bytes();
		[&good[..12], &length, ledger, matcher].concat()
	};
	let ledger = encode_ledger_snapshot(h.fused.ledger());
	let matcher = encode_matcher_snapshot(h.fused.matcher());
	assert_eq!(decode(&join(&ledger, &matcher), seq), Ok(h.fused.clone()));

	/// What can be wrong with a frame, whatever is in it, and with a state that lists one market,
	/// encoded as `market` with its id.
	fn faults(good: &[u8], seq: Seq, market: &[u8]) -> Vec<(Vec<u8>, &'static str)> {
		let magic = good[..8].try_into().expect("eight bytes");
		let version = good[8].into();
		let changed = |at: usize| {
			let mut bytes = good.to_vec();
			bytes[at] ^= 1;
			bytes
		};
		// The checksum is that of the damaged body.
		let mut rehashed = changed(24);
		let crc = crc32(&rehashed[16..]).to_le_bytes();
		rehashed[12..16].copy_from_slice(&crc);
		// These frames are good, and only the state in them is not.
		let state = &good[56..];
		let framed = |state: Vec<u8>| frame::encode(magic, version, seq, &Raw(state));
		assert_eq!(framed(state.to_vec()), good);
		let at = state
			.windows(market.len())
			.position(|bytes| bytes == market)
			.expect("the market");
		let (before, listed) = state.split_at(at);
		let (length, before) = before.split_last().expect("the length");
		assert_eq!(*length, 1 << 2, "one market");
		let twice = [before, &[2 << 2], market, listed].concat();
		let later = [&(seq + 1).to_le_bytes(), &state[8..]].concat();
		let valid = config().encode();
		let invalid = MarketConfig {
			tick_size: 0,
			..config()
		};
		let mut unruly = state.to_vec();
		// The id comes before the rules.
		unruly[at + 4..][..valid.len()].copy_from_slice(&invalid.encode());
		vec![
			(good[..55].to_vec(), "shorter"),
			(changed(0), "magic"),
			(changed(8), "version"),
			(changed(12), "crc"),
			(rehashed, "hash"),
			(frame::encode(magic, version, seq + 1, &()), "another seq"),
			(frame::encode(magic, version, seq, &()), "decode"),
			(framed(twice), "canonical encoding"),
			(framed(later), "state is at another seq"),
			(framed(unruly), "invalid config"),
		]
	}
	let market = (0u32, config()).encode();
	for (bytes, what) in faults(&ledger, seq, &market) {
		let error = decode(&join(&bytes, &matcher), seq).expect_err(what);
		assert!(
			error.contains("the ledger") && error.contains(what),
			"{error}"
		);
	}
	let market = (0u32, h.fused.matcher().market(0).expect("listed")).encode();
	for (bytes, what) in faults(&matcher, seq, &market) {
		let error = decode(&join(&ledger, &bytes), seq).expect_err(what);
		assert!(
			error.contains("the matcher") && error.contains(what),
			"{error}"
		);
	}
}

/// Wherever the money of an asset is, all of it together must fit `u128`: later records add the
/// parts up.
#[test]
fn a_supply_that_does_not_fit_is_refused() {
	let withdraw = |asset, amount| Input::WithdrawRequested {
		id: 1,
		who: acct(1),
		asset,
		amount,
	};
	// Account 1 has some of the asset free, in a payout, locked, and as a fee that waits.
	let mut free = Harness::listed();
	free.deposit(acct(1), QUOTE, 5);
	let mut paid = free.clone();
	paid.apply(withdraw(QUOTE, 5));
	let mut locked = Harness::listed();
	locked.deposit(acct(1), QUOTE, 500);
	locked.place(limit(acct(1), Side::Buy, 50, 1, 1));
	let mut accrued = Harness::listed();
	accrued.deposit(acct(1), QUOTE, 500);
	accrued.deposit(acct(2), BASE, 100);
	accrued.place(limit(acct(2), Side::Sell, 50, 1, 1));
	accrued.place(limit(acct(1), Side::Buy, 50, 1, 1));
	accrued.apply(Input::WithdrawRequested {
		id: 1,
		who: acct(2),
		asset: QUOTE,
		amount: u128::MAX,
	});
	accrued.apply(Input::Withdrawn { id: 1 });
	assert_eq!(accrued.fused.matcher().accrued(&FEES, QUOTE), 1);
	for (what, h, there) in [
		("free", free, 5),
		("paid", paid, 5),
		("locked", locked, 500),
		("accrued", accrued, 1),
	] {
		let fill = |h: &Harness, amount| {
			let mut fused = h.fused.clone();
			let record = h.record(Input::Deposited {
				who: acct(9),
				asset: QUOTE,
				amount,
			});
			fused.apply(&record).expect("applies");
			decode(&encode_fused_snapshot(&fused).expect("whole"), record.seq)
		};
		assert!(fill(&h, u128::MAX - there).is_ok(), "{what}");
		let refused = fill(&h, u128::MAX - there + 1);
		assert_eq!(
			refused,
			Err("there is more of an asset than u128 holds"),
			"{what}"
		);
	}
}

type ByAsset<T> = BTreeMap<(AccountId, AssetKind), T>;

/// The stored fields of a [`Matcher`](clob_engine_core::Matcher), in order. The fields are
/// private there, so a test that breaks one goes through the bytes.
#[derive(Encode, Decode)]
struct MatcherFields {
	last_seq: Seq,
	last_timestamp: Timestamp,
	mode: EngineMode,
	fee_account: Option<AccountId>,
	markets: BTreeMap<MarketId, Market>,
	/// The balances, each `(available, locked)`, and the accrued fees.
	pool: (ByAsset<(u128, u128)>, ByAsset<u128>),
	orders: BTreeMap<OrderId, Order>,
	by_account: BTreeSet<(AccountId, OrderId)>,
	by_nonce: BTreeMap<(AccountId, u64), OrderId>,
	applied: BTreeMap<GroupId, Seq>,
	stops: BTreeMap<OrderId, Stop>,
	stops_by_trigger: BTreeMap<(MarketId, Side, u64, OrderId), ()>,
	triggered: Vec<OrderId>,
}

/// Both halves and every index are consistent but for one id: account 2's stop has that of
/// account 1's order. Running the stop would lose the order.
#[test]
fn an_order_and_a_stop_of_two_accounts_with_one_id_are_refused() {
	let mut h = with_an_order();
	let shared = h.open_ids()[0];
	h.deposit(acct(2), QUOTE, 1_000);
	let from = h.next_seq();
	h.apply(Input::PlaceStop(stop(acct(2), 1)));
	let seq = h.fused.ledger().last_seq();
	let good = encode_fused_snapshot(&h.fused).expect("whole");
	let matcher = encode_matcher_snapshot(h.fused.matcher());
	let other_half = &good[..good.len() - matcher.len()];
	let with = |fields: &MatcherFields| {
		let framed = frame::encode(
			MATCHER_SNAPSHOT_MAGIC,
			MATCHER_SNAPSHOT_VERSION,
			seq,
			fields,
		);
		[other_half, &framed].concat()
	};

	let state = h.fused.matcher().encode();
	let mut fields = MatcherFields::decode(&mut &state[..]).expect("the fields");
	assert_eq!(with(&fields), good);
	let stop = fields.stops.remove(&from).expect("the stop");
	fields.stops.insert(shared, Stop { id: shared, ..stop });
	fields.by_account.remove(&(acct(2), from));
	fields.by_account.insert((acct(2), shared));
	fields.by_nonce.insert((acct(2), 1), shared);
	fields.stops_by_trigger.clear();
	fields
		.stops_by_trigger
		.insert((0, Side::Buy, 52, shared), ());
	assert_eq!(
		decode(&with(&fields), seq),
		Err("an order and a stop share an id")
	);
}

#[test]
fn a_damaged_fused_snapshot_is_refused() {
	let h = with_an_order();
	let seq = h.fused.ledger().last_seq();
	let good = encode_fused_snapshot(&h.fused).expect("whole");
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
