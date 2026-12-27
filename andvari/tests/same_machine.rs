//! How a state came about is not state. Exchanges that saw the same accounts in another order, or
//! that were read back from a snapshot, must be impossible to tell apart: equal, with equal bytes
//! and hashes, and with the same answers to every later record.

mod common;

use andvari::{
	decode_fused_snapshot, decode_ledger_snapshot, encode_fused_snapshot, encode_ledger_snapshot,
	Fused, FusedError, Input, Ledger, LedgerConfig, LedgerError, Record, Returns, Step,
	LEDGER_GROUP, MATCHER_GROUP,
};
use clob_engine_core::{
	decode_matcher_snapshot, encode_matcher_snapshot, AccountId, Applied, CancelAll, CancelOrder,
	CancelReason, CancelTarget, EngineMode, FeeInterval, FillCap, Matcher, MatcherInput,
	MatcherRecord, OrderKind, Output, PlaceOrder, PlaceStop, RejectReason, Return, Side, Signer,
	Source, StopKind, TimeInForce,
};
use clob_primitives::AssetKind;
use common::{
	acct, market_created,
	ops::{any_case, epoch_case},
	BASE, FEES, QUOTE, TREASURY,
};
use proptest::prelude::*;

const WITHDRAW_BLOCKS: u32 = 20;

/// A ledger and a matcher on two journals. They show what [`Fused`] keeps to itself: the messages
/// and the returns.
#[derive(Clone, Debug, PartialEq)]
struct Split {
	ledger: Ledger,
	matcher: Matcher,
}

/// Everything that one input caused in a [`Split`]: what the ledger said, what the matcher made of
/// it, and what the ledger did with the returns.
type Seen = Result<(Step, Vec<Applied>, Vec<Step>), LedgerError>;

impl Split {
	fn ledger(&mut self, timestamp: u64, input: Input) -> Result<Step, LedgerError> {
		self.ledger.apply(&Record {
			seq: self.ledger.last_seq() + 1,
			timestamp,
			input,
		})
	}

	fn matcher(&mut self, timestamp: u64, input: MatcherInput) -> Applied {
		let record = MatcherRecord {
			seq: self.matcher.last_seq() + 1,
			timestamp,
			input,
		};
		self.matcher.apply(&record).expect("the matcher takes it")
	}

	fn apply(&mut self, timestamp: u64, input: &Input) -> Seen {
		let step = self.ledger(timestamp, input.clone())?;
		let source = Source {
			from: LEDGER_GROUP,
			seq: self.ledger.last_seq(),
		};
		let sent = step.messages.iter().map(|outbound| MatcherInput::Message {
			source,
			message: outbound.message,
		});
		let mut inputs: Vec<_> = sent.collect();
		if inputs.is_empty() {
			inputs.push(forwarded(input));
		}
		let (mut applied, mut received) = (Vec::new(), Vec::new());
		for input in inputs {
			let answer = self.matcher(timestamp, input);
			let seq = self.matcher.last_seq();
			let run = Returns::from_run(MATCHER_GROUP, seq, seq, answer.returns.iter().copied());
			if let Some(returns) = run.expect("one record releases one request at most") {
				received.push(self.ledger(timestamp, Input::Returns(returns))?);
			}
			applied.push(answer);
		}
		Ok((step, applied, received))
	}
}

/// What a matcher gets for an input about which the ledger sends no message.
fn forwarded(input: &Input) -> MatcherInput {
	match *input {
		Input::MarketCreated {
			id,
			config,
			initial_price_ticks,
			..
		} => MatcherInput::MarketCreated {
			id,
			config,
			initial_price_ticks,
		},
		Input::MarketUpdated { id, config } => MatcherInput::MarketUpdated { id, config },
		Input::ModeChanged { mode } => MatcherInput::ModeChanged { mode },
		Input::FeeAccountSet { account } => MatcherInput::FeeAccountSet { account },
		Input::RunTriggeredStop => MatcherInput::RunTriggeredStop,
		Input::Unfrozen { epoch, .. } => MatcherInput::Unfrozen { epoch },
		// Listed one by one, so that a new variant does not compile until it is placed.
		Input::Deposited { .. }
		| Input::TreasurySet { .. }
		| Input::PlaceOrder(_)
		| Input::CancelOrder(_)
		| Input::WithdrawRequested { .. }
		| Input::Withdrawn { .. }
		| Input::WithdrawFailed { .. }
		| Input::EmergencyWithdrawn { .. }
		| Input::ChainBlock { .. }
		| Input::WithdrawRejected { .. }
		| Input::BatchSettled { .. }
		| Input::CancelAll(_)
		| Input::ApproveAgent(_)
		| Input::RevokeAgent(_)
		| Input::Amend(_)
		| Input::PlaceStop(_)
		| Input::Returns(_) => MatcherInput::Advance,
	}
}

/// The same exchange twice: joined, and as a ledger and a matcher apart.
#[derive(Clone, Debug, PartialEq)]
struct Machine {
	fused: Fused,
	split: Split,
	cap: FillCap,
	interval: FeeInterval,
}

/// What both forms of a [`Machine`] answered to one record.
type Answer = (Result<Vec<Output>, FusedError>, Seen);

impl Machine {
	fn new(cap: FillCap, interval: FeeInterval) -> Machine {
		Machine {
			fused: Fused::new(cap, interval, WITHDRAW_BLOCKS),
			split: Split {
				ledger: Ledger::default(),
				matcher: Matcher::default()
					.with_fill_cap(cap)
					.with_fee_interval(interval),
			},
			cap,
			interval,
		}
	}

	fn after(inputs: &[Input]) -> Machine {
		let mut machine = Machine::new(FillCap::default(), FeeInterval::default());
		for input in inputs {
			let (joined, apart) = machine.apply(input);
			assert!(joined.is_ok() && apart.is_ok(), "{input:?}");
		}
		machine
	}

	fn apply(&mut self, input: &Input) -> Answer {
		let seq = self.fused.ledger().last_seq() + 1;
		self.apply_record(&Record {
			seq,
			timestamp: 1_000 + seq,
			input: input.clone(),
		})
	}

	fn apply_record(&mut self, record: &Record) -> Answer {
		(
			self.fused.apply(record),
			self.split.apply(record.timestamp, &record.input),
		)
	}

	/// Read back from its own snapshots.
	fn restored(&self) -> Machine {
		let (cap, interval) = (self.cap, self.interval);
		let Split { ledger, matcher } = &self.split;
		let [joined, accounts, books] = self.snapshots();
		let seq = self.fused.ledger().last_seq();
		Machine {
			fused: decode_fused_snapshot(&joined, seq, cap, interval, WITHDRAW_BLOCKS)
				.expect("the exchange reads back"),
			split: Split {
				ledger: decode_ledger_snapshot(
					&accounts,
					ledger.last_seq(),
					LedgerConfig::default(),
				)
				.expect("the ledger reads back"),
				matcher: decode_matcher_snapshot(&books, matcher.last_seq(), cap, interval)
					.expect("the matcher reads back"),
			},
			cap,
			interval,
		}
	}

	fn snapshots(&self) -> [Vec<u8>; 3] {
		[
			encode_fused_snapshot(&self.fused).expect("no record failed"),
			encode_ledger_snapshot(&self.split.ledger),
			encode_matcher_snapshot(&self.split.matcher),
		]
	}

	fn hashes(&self) -> [[u8; 32]; 3] {
		[
			self.fused.state_hash(),
			self.split.ledger.state_hash(),
			self.split.matcher.state_hash(),
		]
	}
}

/// Panics if anything that can be asked tells one of `machines` from the first.
fn assert_same(machines: &[Machine], when: &dyn std::fmt::Debug) {
	let [first, others @ ..] = machines else {
		panic!("nothing to compare");
	};
	for (at, other) in others.iter().enumerate() {
		let what = format!("machine {} after {when:?}", at + 1);
		assert!(other == first, "== of {what}");
		assert!(other.snapshots() == first.snapshots(), "bytes of {what}");
		assert_eq!(other.hashes(), first.hashes(), "hashes of {what}");
		assert!(other.fused.balances().eq(first.fused.balances()), "{what}");
		let (ours, theirs) = (&other.split.ledger, &first.split.ledger);
		assert_eq!(ours.balances(), theirs.balances(), "{what}");
		assert!(ours.balances().iter().eq(theirs.balances().iter()));
		let (ours, theirs) = (&other.split.matcher, &first.split.matcher);
		assert!(ours.locks().eq(theirs.locks()), "locks of {what}");
		assert!(ours.accruals().eq(theirs.accruals()), "fees of {what}");
	}
}

fn order(n: u8, side: Side, price_ticks: u64, qty_lots: u64, nonce: u64) -> Input {
	Input::PlaceOrder(PlaceOrder {
		account: acct(n),
		market: 0,
		side,
		kind: OrderKind::Limit,
		tif: TimeInForce::Gtc,
		price_ticks,
		qty_lots,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	})
}

fn stop(n: u8, trigger_ticks: u64, nonce: u64) -> Input {
	Input::PlaceStop(PlaceStop {
		account: acct(n),
		market: 0,
		side: Side::Buy,
		kind: StopKind::Limit,
		trigger_ticks,
		price_ticks: trigger_ticks,
		qty_lots: 1,
		nonce,
		expiry: u64::MAX,
		signer: Signer::Account,
	})
}

fn deposit(who: AccountId, asset: AssetKind, amount: u128) -> Input {
	Input::Deposited { who, asset, amount }
}

fn withdraw(id: u64, who: AccountId, amount: u128) -> Input {
	Input::WithdrawRequested {
		id,
		who,
		asset: QUOTE,
		amount,
	}
}

/// A journal in which the five traders show up in the order of `traders`: each gets both assets,
/// and each places and cancels an order, so that the matcher meets them in that order too.
/// `filler` has three records that leave nothing behind.
fn setup(traders: [u8; 5], filler: [Input; 3]) -> Vec<Input> {
	let mut inputs = vec![
		Input::TreasurySet { account: TREASURY },
		Input::FeeAccountSet { account: FEES },
		market_created(1_000, 1_000),
	];
	inputs.extend(filler);
	for n in traders {
		inputs.push(deposit(acct(n), BASE, 100_000));
		inputs.push(deposit(acct(n), QUOTE, 1_000_000));
	}
	for n in traders {
		inputs.push(order(n, Side::Buy, 1, 1, 1));
		inputs.push(Input::CancelOrder(CancelOrder {
			account: acct(n),
			market: 0,
			target: CancelTarget::Nonce(1),
			signer: Signer::Account,
		}));
	}
	inputs
}

/// One state, come to in five ways.
fn machines() -> Vec<Machine> {
	let nothing = || Input::ModeChanged {
		mode: EngineMode::Active,
	};
	let nothings = || [nothing(), nothing(), nothing()];
	// An account that comes before all others and is gone again.
	let passer_by = [
		deposit(acct(77), QUOTE, 5),
		withdraw(1, acct(77), 5),
		Input::Withdrawn { id: 1 },
	];
	let ascending = Machine::after(&setup([1, 2, 3, 4, 5], nothings()));
	let mixed = Machine::after(&setup([4, 1, 5, 3, 2], nothings()));
	let visited = Machine::after(&setup([5, 4, 3, 2, 1], passer_by));
	let read_back = mixed.restored();
	let read_back_twice = visited.restored().restored();
	vec![ascending, mixed, visited, read_back, read_back_twice]
}

/// Applies `input` to every machine, and gives what all of them answered.
fn step(machines: &mut [Machine], input: Input) -> (Vec<Output>, Vec<Applied>) {
	let mut answers: Vec<_> = machines.iter_mut().map(|m| m.apply(&input)).collect();
	let answer = answers.pop().expect("a machine");
	for (at, other) in answers.iter().enumerate() {
		assert_eq!(other, &answer, "machine {at} on {input:?}");
	}
	assert_same(machines, &input);
	let (outputs, seen) = answer;
	let (_, applied, _) = seen.expect("the ledger takes it");
	(outputs.expect("the exchange takes it"), applied)
}

#[test]
fn exchanges_with_another_past_go_on_the_same() {
	let mut all = machines();
	assert_same(&all, &"the setup");

	// Four makers and one taker: the sweep pays all five, by address.
	for n in [3, 1, 4, 2] {
		step(&mut all, order(n, Side::Sell, 50, 2, 2));
	}
	let (outputs, applied) = step(&mut all, order(5, Side::Buy, 50, 8, 2));
	let fills = outputs.iter().filter(|o| matches!(o, Output::Fill(_)));
	assert_eq!(fills.count(), 4);
	let paid = applied[0].returns.iter().filter_map(|item| match item {
		Return::Credit { account, .. } => Some(*account),
		_ => None,
	});
	assert_eq!(paid.collect::<Vec<_>>(), [1, 2, 3, 4, 5].map(acct));

	// Cancels two orders and a stop, by id.
	step(&mut all, order(3, Side::Buy, 40, 1, 3));
	step(&mut all, stop(3, 60, 4));
	step(&mut all, order(3, Side::Sell, 70, 1, 5));
	step(&mut all, order(1, Side::Buy, 40, 1, 3));
	// Read back with all of that open. One of the two was read back before.
	let matcher = &all[0].split.matcher;
	assert_eq!(matcher.open_orders().count(), 3);
	assert_eq!(matcher.open_stops().count(), 1);
	let read_back = [all[0].restored(), all[4].restored()];
	all.extend(read_back);
	assert_same(&all, &"reading back with orders open");
	let cancel_all = Input::CancelAll(CancelAll {
		account: acct(3),
		market: None,
		nonce: 6,
		signer: Signer::Account,
	});
	let (outputs, _) = step(&mut all, cancel_all);
	assert_eq!(outputs.len(), 4);
	let summary = |o: &Output| matches!(o, Output::CancelledAll { count: 3, .. });
	assert!(outputs.last().is_some_and(summary), "{outputs:?}");

	// A withdrawal that needs more than is free, so it cancels an order.
	step(&mut all, order(2, Side::Buy, 10, 3, 3));
	step(&mut all, order(2, Side::Buy, 11, 3, 4));
	let (outputs, _) = step(&mut all, withdraw(9, acct(2), 1_000_900));
	let released = |o: &Output| {
		matches!(
			o,
			Output::OrderCancelled {
				reason: CancelReason::Withdraw,
				..
			}
		)
	};
	assert!(outputs.iter().any(released), "{outputs:?}");
	step(&mut all, Input::Withdrawn { id: 9 });

	// Orders that are refused: a used nonce, too large, and from an account that has nothing.
	for (refused, why) in [
		(order(1, Side::Buy, 50, 1, 3), RejectReason::NonceReused),
		(
			order(1, Side::Buy, 50, 1_000_000, 7),
			RejectReason::InsufficientBalance,
		),
		(
			order(9, Side::Buy, 50, 1, 1),
			RejectReason::InsufficientBalance,
		),
	] {
		let (outputs, _) = step(&mut all, refused);
		let [Output::OrderRejected { reason, .. }] = outputs[..] else {
			panic!("{outputs:?}");
		};
		assert_eq!(reason, why);
	}
	// It sorts before every other account.
	step(&mut all, deposit(acct(0), BASE, 7));

	// A new epoch replaces the balances. Most accounts are not in it, and one is new.
	step(
		&mut all,
		Input::ModeChanged {
			mode: EngineMode::Frozen,
		},
	);
	let ledger = [0, 2, 4, 60].map(|n| (acct(n), QUOTE, 10_000)).to_vec();
	step(&mut all, Input::Unfrozen { epoch: 1, ledger });
	for (n, nonce) in [(4, 8), (60, 1)] {
		let (outputs, _) = step(&mut all, order(n, Side::Buy, 50, 1, nonce));
		assert!(
			matches!(
				outputs[..],
				[Output::OrderAccepted { .. }, Output::OrderRested { .. }]
			),
			"{outputs:?}"
		);
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(24))]

	/// Random journals, with refused records and new epochs: an exchange that is read back every
	/// so often, each time from what it was read back to before, goes on like the one that never stopped.
	#[test]
	fn an_exchange_that_was_read_back_goes_on_the_same(
		case in prop_oneof![any_case(), epoch_case()],
		every in 1u64..60,
	) {
		let cap = FillCap::new(case.fill_cap).expect("a valid cap");
		let interval = FeeInterval::new(case.fee_interval_ms).expect("a valid interval");
		let ours = Machine::new(cap, interval);
		let mut both = [ours.clone(), ours];
		let mut records = 0u64;
		case.play(|record| {
			records += 1;
			if records.is_multiple_of(every) {
				both[1] = both[1].restored();
			}
			let [ours, theirs] = both.each_mut().map(|machine| machine.apply_record(record));
			prop_assert_eq!(&ours, &theirs, "{:?}", record);
			assert_same(&both, record);
			Ok(ours.0.is_ok())
		})?;
	}
}
