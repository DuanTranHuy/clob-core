//! A withdrawal whose money two matcher groups hold. The test is the transport: it hands each
//! message to the matcher it names and each matcher's returns back to the ledger.

mod common;

use clob_engine_core::{
	AccountId, CancelReason, GroupId, Matcher, MatcherInput, MatcherRecord, Message, OrderKind,
	Output, PlaceOrder, Return, Side, Signer, Source, TimeInForce,
};
use clob_ledger_core::{
	Input, Ledger, LedgerConfig, LedgerError, Outbound, Record, Returns, Routes, Step,
};
use clob_primitives::{AssetKind, MarketConfig, MarketId, Seq, WithdrawId};
use common::{acct, config, FEES, QUOTE, TREASURY};
use std::collections::{BTreeMap, VecDeque};

const LEDGER: GroupId = 0;
/// The groups of markets 0 and 1. The lower group has the later market, so that the order of
/// the groups is not the order of the markets.
const GROUPS: [GroupId; 2] = [7, 4];

struct Exchange {
	ledger: Ledger,
	matchers: BTreeMap<GroupId, Matcher>,
	/// Messages not handed over yet.
	in_transit: VecDeque<(Source, Outbound)>,
	outputs: Vec<Output>,
}

impl Exchange {
	/// Both markets sell an asset of their own for the native token. Account 1 has one buy that
	/// holds 500 in each, and `free` besides.
	fn new(free: u128) -> Exchange {
		let map = BTreeMap::from([(0, GROUPS[0]), (1, GROUPS[1])]);
		let mut exchange = Exchange {
			ledger: Ledger::default().with_config(LedgerConfig {
				id: LEDGER,
				routes: Routes::by_market(map, u32::MAX),
				..LedgerConfig::default()
			}),
			matchers: GROUPS.map(|group| (group, Matcher::default())).into(),
			in_transit: VecDeque::new(),
			outputs: vec![],
		};
		exchange.apply(Input::TreasurySet { account: TREASURY });
		exchange.apply(Input::FeeAccountSet { account: FEES });
		for (id, group) in GROUPS.iter().enumerate() {
			let id = id as MarketId;
			let config = MarketConfig {
				base: AssetKind::Asset(id + 1),
				..config()
			};
			exchange.apply(Input::MarketCreated {
				id,
				config,
				initial_price_ticks: 50,
				base_amount: 0,
				quote_amount: 0,
				base_credited: 0,
				quote_credited: 0,
			});
			for input in [
				MatcherInput::FeeAccountSet { account: FEES },
				MatcherInput::MarketCreated {
					id,
					config,
					initial_price_ticks: 50,
				},
			] {
				exchange.matcher(*group, input);
			}
		}
		exchange.open_orders(acct(1), free);
		assert_eq!(GROUPS.map(|group| exchange.open_in(group)), [1, 1]);
		exchange
	}

	/// Gives `account` one buy that holds 500 in each market, and `free` besides.
	fn open_orders(&mut self, account: AccountId, free: u128) {
		self.apply(Input::Deposited {
			who: account,
			asset: QUOTE,
			amount: 1_000 + free,
		});
		for market in [0, 1] {
			self.apply(Input::PlaceOrder(PlaceOrder {
				account,
				market,
				side: Side::Buy,
				kind: OrderKind::Limit,
				tif: TimeInForce::Gtc,
				price_ticks: 50,
				qty_lots: 1,
				nonce: u64::from(market),
				expiry: u64::MAX,
				signer: Signer::Account,
			}));
			self.deliver();
		}
		self.outputs.clear();
	}

	fn apply(&mut self, input: Input) {
		let seq = self.ledger.last_seq() + 1;
		let record = Record {
			seq,
			timestamp: 1_000,
			input,
		};
		let step = self.ledger.apply(&record).expect("record applies");
		self.take(step);
	}

	fn take(&mut self, step: Step) {
		let seq = self.ledger.last_seq();
		let source = Source { from: LEDGER, seq };
		self.outputs.extend(step.outputs);
		let sent = step.messages.into_iter().map(|message| (source, message));
		self.in_transit.extend(sent);
	}

	/// Applies one record of `group` and gives the ledger what it returned.
	fn matcher(&mut self, group: GroupId, input: MatcherInput) {
		let (seq, returned) = self.match_only(group, input);
		self.give_back(group, seq, returned);
	}

	/// Applies one record of `group`. The result is its seq and what it returned.
	fn match_only(&mut self, group: GroupId, input: MatcherInput) -> (Seq, Vec<Return>) {
		let matcher = self.matchers.get_mut(&group).expect("a known group");
		let seq = matcher.last_seq() + 1;
		let record = MatcherRecord {
			seq,
			timestamp: 1_000,
			input,
		};
		let applied = matcher.apply(&record).expect("record applies");
		self.outputs.extend(applied.outputs);
		(seq, applied.returns)
	}

	/// Gives the ledger what record `seq` of `group` returned.
	fn give_back(&mut self, group: GroupId, seq: Seq, returned: Vec<Return>) {
		let returns = Returns::from_run(group, seq, seq, returned).expect("at most one release");
		if let Some(returns) = returns {
			// The answer to a returned release may be a message of its own. It must come from a
			// newer ledger record than the last message, so the returns are journalled.
			self.apply(Input::Returns(returns));
		}
	}

	/// Hands over the oldest message.
	fn deliver(&mut self) {
		let (source, sent) = self.in_transit.pop_front().expect("a message waits");
		let message = sent.message;
		self.matcher(sent.to, MatcherInput::Message { source, message });
	}

	fn request(&mut self, id: WithdrawId, amount: u128) {
		self.request_by(acct(1), id, amount);
	}

	fn request_by(&mut self, who: AccountId, id: WithdrawId, amount: u128) {
		self.apply(Input::WithdrawRequested {
			id,
			who,
			asset: QUOTE,
			amount,
		});
	}

	/// The group and the need of the only message in transit, which must be for request `id`.
	fn asked(&self, id: WithdrawId) -> (GroupId, u128) {
		let waiting = self.ledger.waiting(id).expect("the request waits");
		assert_eq!(self.in_transit.len(), 1, "one group at a time");
		match self.in_transit[0].1 {
			Outbound {
				to,
				message:
					Message::ReleaseFor {
						withdraw_id,
						account,
						asset,
						need,
					},
			} => {
				assert_eq!((withdraw_id, account, asset), (id, acct(1), QUOTE));
				assert_eq!(waiting.asked, to);
				(to, need)
			}
			other => panic!("not a release: {other:?}"),
		}
	}

	fn open_in(&self, group: GroupId) -> usize {
		self.matchers[&group].open_orders().count()
	}
}

fn cancelled(market: MarketId) -> impl Fn(&Output) -> bool {
	move |output| {
		matches!(output, Output::OrderCancelled { market: of, reason: CancelReason::Withdraw, .. }
			if *of == market)
	}
}

fn answered(id: WithdrawId, account: AccountId, requested: u128, paid: u128) -> Output {
	Output::WithdrawAnswered {
		id,
		account,
		asset: QUOTE,
		requested,
		paid,
	}
}

#[test]
fn release_goes_to_one_group_at_a_time_in_ascending_id() {
	let mut e = Exchange::new(30);
	e.request(1, 1_000);
	assert_eq!(e.asked(1), (4, 970));
	e.deliver();
	assert_eq!((e.open_in(4), e.open_in(7)), (0, 1));
	assert_eq!(e.asked(1), (7, 470));
	assert!(e.outputs.iter().all(cancelled(1)), "no answer yet");
	e.deliver();
	assert!(e.in_transit.is_empty());
	assert_eq!(e.open_in(7), 0);
	assert!(cancelled(1)(&e.outputs[0]) && cancelled(0)(&e.outputs[1]));
	assert_eq!(e.outputs[2..], [answered(1, acct(1), 1_000, 1_000)]);
	assert_eq!(e.ledger.waiting(1), None);
	assert_eq!(e.ledger.payout(1).map(|payout| payout.amount), Some(1_000));
	assert_eq!(e.ledger.available(&acct(1), QUOTE), 30);
}

#[test]
fn a_group_that_frees_enough_is_the_last_one_asked() {
	let mut e = Exchange::new(30);
	e.request(1, 530);
	assert_eq!(e.asked(1), (4, 500));
	e.deliver();
	assert!(e.in_transit.is_empty());
	assert_eq!(e.outputs[1..], [answered(1, acct(1), 530, 530)]);
	assert_eq!((e.open_in(4), e.open_in(7)), (0, 1));
}

/// The block bound answers while a message is under way. The release still happens, and its
/// credit and its `Released` find no request any more.
#[test]
fn a_release_that_arrives_after_the_block_bound_only_credits() {
	let mut e = Exchange::new(30);
	e.request(1, 1_000);
	e.apply(Input::ChainBlock {
		number: 20,
		hash: [0; 32],
		timestamp_ms: 0,
		inputs: 0,
	});
	assert_eq!(e.outputs, [answered(1, acct(1), 1_000, 30)]);
	e.deliver();
	assert!(e.in_transit.is_empty(), "the other group is not asked");
	assert_eq!(e.ledger.available(&acct(1), QUOTE), 500);
	assert_eq!(e.outputs.len(), 2);
	assert_eq!((e.open_in(4), e.open_in(7)), (0, 1));
}

/// Two accounts wait for the same groups at once. What the first group returned for them must
/// not share a run, or both next messages would carry the seq of one ledger record.
#[test]
fn two_requests_released_together_ask_the_next_group_from_two_records() {
	let mut e = Exchange::new(0);
	e.open_orders(acct(2), 0);
	e.request_by(acct(1), 1, 1_000);
	e.request_by(acct(2), 2, 1_000);
	// The first group handles both before the ledger hears of either.
	let mut returned = vec![];
	for (source, sent) in std::mem::take(&mut e.in_transit) {
		assert_eq!(sent.to, 4);
		let message = sent.message;
		returned.push(e.match_only(4, MatcherInput::Message { source, message }));
	}
	let (first, last) = (returned[0].0, returned[1].0);
	let together = returned.iter().flat_map(|(_, returned)| returned.clone());
	assert_eq!(
		Returns::from_run(4, first, last, together),
		Err(LedgerError::TooManyReleased {
			from: 4,
			released: 2
		})
	);
	for (seq, returned) in returned {
		e.give_back(4, seq, returned);
	}
	let sent: Vec<_> = e.in_transit.iter().map(|(_, sent)| sent.to).collect();
	assert_eq!(sent, [7, 7]);
	assert!(e.in_transit[0].0.seq < e.in_transit[1].0.seq);
	e.deliver();
	e.deliver();
	assert!(e.in_transit.is_empty());
	let answers: Vec<_> = e
		.outputs
		.iter()
		.filter(|output| matches!(output, Output::WithdrawAnswered { .. }))
		.cloned()
		.collect();
	assert_eq!(
		answers,
		[
			answered(1, acct(1), 1_000, 1_000),
			answered(2, acct(2), 1_000, 1_000)
		]
	);
	assert_eq!((e.open_in(4), e.open_in(7)), (0, 0));
}
