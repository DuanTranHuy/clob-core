//! Property test: a stop cascade may be interleaved with other records in any way.
//!
//! The sequencer runs triggered stops in bounded turns, so between two of them a cancel, an
//! order, another stop, a cancel-all, or a market update can land. Whatever the interleaving:
//!
//! - funds are conserved and every lock is held by exactly one open order or stop, after
//!   every record;
//! - triggered stops run first in, first out, each at most once, and a stop that was
//!   cancelled or rejected while queued never runs;
//! - replaying the records from the start gives the same outputs and the same state, and so does
//!   replaying the rest from a snapshot taken at any record, with stops in the queue if there
//!   ever were any.

mod common;

use clob_engine_core::{
	AccountId, CancelAll, CancelOrder, CancelTarget, EngineMode, FeeInterval, FillCap, OrderId,
	OrderKind, Output, PlaceOrder, PlaceStop, Side, Signer, StopKind, TimeInForce,
};
use clob_ledger_core::{decode_fused_snapshot, encode_fused_snapshot, Fused, Input, Record};
use clob_primitives::{AssetKind, MarketConfig};
use common::{
	acct, assert_locks_match_orders, config, market_created, Driver, BASE, FEES, QUOTE, TREASURY,
};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Debug)]
enum Action {
	Deposit {
		account: u8,
		base: bool,
		amount: u128,
	},
	Place {
		account: u8,
		side: Side,
		market_order: bool,
		ioc: bool,
		price: u64,
		qty: u64,
	},
	/// A stop `away` ticks past the reference price on its side; a stop-limit's price is
	/// `over` ticks past its trigger.
	Stop {
		account: u8,
		side: Side,
		market_stop: bool,
		away: u64,
		over: u64,
		qty: u64,
	},
	/// Cancels the `pick`-th open order or stop of all accounts (modulo how many there
	/// are); `queued` picks among the triggered stops instead, when there are any.
	Cancel {
		pick: usize,
		queued: bool,
		by_nonce: bool,
	},
	CancelAll {
		account: u8,
	},
	/// Disables the market, which rejects every stop, and enables it again.
	Relist,
	/// Draining and back to active: stops wait while the exchange is not active.
	Pause,
}

/// An action and how many triggered stops the sequencer's turn runs after it.
#[derive(Clone, Debug)]
struct Step {
	action: Action,
	turn: usize,
}

fn side(buy: bool) -> Side {
	if buy {
		Side::Buy
	} else {
		Side::Sell
	}
}

fn action() -> impl Strategy<Value = Action> {
	prop_oneof![
		2 => (0u8..4, any::<bool>(), 1u128..20_000)
			.prop_map(|(account, base, amount)| Action::Deposit { account, base, amount }),
		8 => (0u8..4, any::<bool>(), prop::bool::weighted(0.15), any::<bool>(), 44u64..=58, 1u64..=6)
			.prop_map(|(account, buy, market_order, ioc, price, qty)| Action::Place {
				account,
				side: side(buy),
				market_order,
				ioc,
				price,
				qty,
			}),
		8 => (0u8..4, any::<bool>(), prop::bool::weighted(0.3), 1u64..4, 0u64..3, 1u64..=4)
			.prop_map(|(account, buy, market_stop, away, over, qty)| Action::Stop {
				account,
				side: side(buy),
				market_stop,
				away,
				over,
				qty,
			}),
		4 => (any::<usize>(), prop::bool::weighted(0.7), any::<bool>())
			.prop_map(|(pick, queued, by_nonce)| Action::Cancel { pick, queued, by_nonce }),
		1 => (0u8..4).prop_map(|account| Action::CancelAll { account }),
		1 => prop::bool::weighted(0.3).prop_map(|relist| if relist { Action::Relist } else { Action::Pause }),
	]
}

fn step() -> impl Strategy<Value = Step> {
	// Mostly short turns, so queues build up and other records land in the middle of them.
	(
		action(),
		prop_oneof![3 => Just(0usize), 3 => 1usize..3, 1 => Just(usize::MAX)],
	)
		.prop_map(|(action, turn)| Step { action, turn })
}

/// The market's config: bands on both sides, so stop-market orders are allowed.
fn banded(enabled: bool) -> MarketConfig {
	MarketConfig {
		band_up_bps: 5_000,
		band_down_bps: 5_000,
		enabled,
		..config()
	}
}

/// The exchange, every record it applied with its outputs, and what the test expects of it.
struct Run {
	driver: Driver,
	history: Vec<(Record, Vec<Output>)>,
	/// The triggered queue as the public API implies it.
	queue: VecDeque<OrderId>,
	placed: BTreeSet<OrderId>,
	/// Stops that ran, were cancelled, or were rejected: each at most once.
	ended: BTreeSet<OrderId>,
	totals: BTreeMap<AssetKind, u128>,
}

fn empty() -> Fused {
	Fused::new(FillCap::default(), FeeInterval::default(), 20)
}

impl Run {
	fn new() -> Self {
		let mut run = Run {
			driver: Driver { fused: empty() },
			history: Vec::new(),
			queue: VecDeque::new(),
			placed: BTreeSet::new(),
			ended: BTreeSet::new(),
			totals: BTreeMap::new(),
		};
		run.apply(Input::TreasurySet { account: TREASURY });
		run.apply(Input::FeeAccountSet { account: FEES });
		// The listing credits the treasury.
		run.totals = BTreeMap::from([(BASE, 1_000), (QUOTE, 50_000)]);
		run.apply(market_created(1_000, 50_000));
		run.apply(Input::MarketUpdated {
			id: 0,
			config: banded(true),
		});
		run
	}

	fn fused(&self) -> &Fused {
		&self.driver.fused
	}

	fn apply(&mut self, input: Input) {
		let runs_stop = input == Input::RunTriggeredStop;
		let head = self.queue.front().copied();
		let active = self.fused().ledger().mode() == EngineMode::Active;
		let record = self.driver.record(input);
		let outputs = self.driver.fused.apply(&record).expect("record applies");
		for output in &outputs {
			let ended = match output {
				Output::StopPlaced { stop } => {
					assert!(self.placed.insert(stop.id), "stop {} placed twice", stop.id);
					None
				}
				Output::StopTriggered { stop_id } => {
					// Only a `RunTriggeredStop` runs a stop, and it runs the queue's head.
					assert!(runs_stop && active);
					assert_eq!(Some(*stop_id), head, "stops run first in, first out");
					Some(*stop_id)
				}
				Output::StopRejected { stop_id, .. } | Output::StopCancelled { stop_id, .. } => {
					Some(*stop_id)
				}
				_ => None,
			};
			if let Some(id) = ended {
				assert!(self.placed.contains(&id));
				assert!(self.ended.insert(id), "stop {id} ended twice");
			}
		}
		if runs_stop && (!active || head.is_none()) {
			assert!(outputs.is_empty(), "nothing to run: {outputs:?}");
		}
		if runs_stop && active {
			// The head ran or was rejected; either way it left the queue.
			if let Some(id) = head {
				assert!(self.ended.contains(&id));
			}
		}
		self.history.push((record, outputs));
		self.follow_queue();
		self.check();
	}

	/// Brings the model queue in line with the record just applied: ended stops leave from
	/// wherever they were, and newly triggered ones join the back in id order.
	fn follow_queue(&mut self) {
		let fused = &self.driver.fused;
		self.queue.retain(|id| fused.is_triggered(*id));
		let known: BTreeSet<OrderId> = self.queue.iter().copied().collect();
		let joined: Vec<OrderId> = fused
			.open_stops()
			.map(|stop| stop.id)
			.filter(|id| fused.is_triggered(*id) && !known.contains(id))
			.collect();
		self.queue.extend(joined);
		assert_eq!(self.queue.len(), fused.triggered_len());
		assert_eq!(fused.has_triggered(), !self.queue.is_empty());
	}

	fn check(&self) {
		let fused = self.fused();
		let mut found: BTreeMap<AssetKind, u128> = BTreeMap::new();
		for (_, asset, available, held) in fused.balances() {
			*found.entry(asset).or_default() += available + held;
		}
		assert_eq!(found, self.totals);
		assert_locks_match_orders(fused);
		// A stop is open until it ends, and no longer.
		let open: BTreeSet<OrderId> = fused.open_stops().map(|stop| stop.id).collect();
		let expected: BTreeSet<OrderId> = self.placed.difference(&self.ended).copied().collect();
		assert_eq!(open, expected);
	}

	/// One turn of the sequencer: at most `turn` triggered stops, while they can run.
	fn turn(&mut self, turn: usize) {
		let mut ran = 0;
		while ran < turn
			&& self.fused().has_triggered()
			&& self.fused().ledger().mode() == EngineMode::Active
		{
			self.apply(Input::RunTriggeredStop);
			ran += 1;
		}
	}

	fn act(&mut self, action: &Action, nonce: u64) {
		match *action {
			Action::Deposit {
				account,
				base,
				amount,
			} => {
				let asset = if base { BASE } else { QUOTE };
				*self.totals.entry(asset).or_default() += amount;
				self.apply(Input::Deposited {
					who: acct(account),
					asset,
					amount,
				});
			}
			Action::Place {
				account,
				side,
				market_order,
				ioc,
				price,
				qty,
			} => {
				self.apply(Input::PlaceOrder(PlaceOrder {
					account: acct(account),
					market: 0,
					side,
					kind: if market_order {
						OrderKind::Market
					} else {
						OrderKind::Limit
					},
					tif: if ioc || market_order {
						TimeInForce::Ioc
					} else {
						TimeInForce::Gtc
					},
					price_ticks: if market_order { 0 } else { price },
					qty_lots: qty,
					nonce,
					expiry: u64::MAX,
					signer: Signer::Account,
				}));
			}
			Action::Stop {
				account,
				side,
				market_stop,
				away,
				over,
				qty,
			} => {
				let reference = self
					.fused()
					.matcher()
					.market(0)
					.expect("listed")
					.reference_price_ticks;
				let (trigger_ticks, price_ticks) = match side {
					Side::Buy => (reference + away, reference + away + over),
					Side::Sell => (reference - away, reference - away - over),
				};
				self.apply(Input::PlaceStop(PlaceStop {
					account: acct(account),
					market: 0,
					side,
					kind: if market_stop {
						StopKind::Market
					} else {
						StopKind::Limit
					},
					trigger_ticks,
					price_ticks: if market_stop { 0 } else { price_ticks },
					qty_lots: qty,
					nonce,
					expiry: u64::MAX,
					signer: Signer::Account,
				}));
			}
			Action::Cancel {
				pick,
				queued,
				by_nonce,
			} => {
				let Some((account, id, order_nonce)) = self.cancel_target(pick, queued) else {
					return;
				};
				let target = if by_nonce {
					CancelTarget::Nonce(order_nonce)
				} else {
					CancelTarget::Id(id)
				};
				self.apply(Input::CancelOrder(CancelOrder {
					account,
					market: 0,
					target,
					signer: Signer::Account,
				}));
				assert!(
					self.fused().matcher().order(id).is_none() && self.fused().stop(id).is_none()
				);
			}
			Action::CancelAll { account } => {
				self.apply(Input::CancelAll(CancelAll {
					account: acct(account),
					market: None,
					nonce,
					signer: Signer::Account,
				}));
				let account = acct(account);
				assert!(self
					.fused()
					.matcher()
					.open_orders()
					.all(|order| order.account != account));
				assert!(self
					.fused()
					.open_stops()
					.all(|stop| stop.account != account));
			}
			Action::Relist => {
				for enabled in [false, true] {
					self.apply(Input::MarketUpdated {
						id: 0,
						config: banded(enabled),
					});
				}
			}
			Action::Pause => {
				self.apply(Input::ModeChanged {
					mode: EngineMode::Draining,
				});
				// A turn that comes while the exchange drains runs nothing.
				self.apply(Input::RunTriggeredStop);
				self.apply(Input::ModeChanged {
					mode: EngineMode::Active,
				});
			}
		}
	}

	/// `(account, id, nonce)` of the order or stop a cancel aims at.
	fn cancel_target(&self, pick: usize, queued: bool) -> Option<(AccountId, OrderId, u64)> {
		let fused = self.fused();
		if queued && !self.queue.is_empty() {
			let id = self.queue[pick % self.queue.len()];
			return fused.stop(id).map(|stop| (stop.account, id, stop.nonce));
		}
		let open: Vec<(AccountId, OrderId, u64)> = fused
			.matcher()
			.open_orders()
			.map(|order| (order.account, order.id, order.nonce))
			.chain(
				fused
					.open_stops()
					.map(|stop| (stop.account, stop.id, stop.nonce)),
			)
			.collect();
		(!open.is_empty()).then(|| open[pick % open.len()])
	}
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(192))]

	#[test]
	fn any_interleaving_of_a_cascade_conserves_and_replays(
		steps in prop::collection::vec(step(), 1..160),
		cut in any::<prop::sample::Index>(),
	) {
		let mut run = Run::new();
		// Every account starts funded, so stops are placed and cascades form early.
		for account in 0..4 {
			for (base, amount) in [(true, 5_000), (false, 400_000)] {
				run.act(&Action::Deposit { account, base, amount }, 0);
			}
		}
		for (nonce, step) in (1u64..).zip(&steps) {
			run.act(&step.action, nonce);
			run.turn(step.turn);
		}
		// What is still queued runs to the end, in order.
		run.turn(usize::MAX);
		prop_assert!(!run.fused().has_triggered());

		// Recovery: the journal from its first record.
		let mut replayed = empty();
		let mut snapshots = Vec::new();
		for (at, (record, outputs)) in run.history.iter().enumerate() {
			let again = replayed.apply(record).expect("record replays");
			prop_assert_eq!(&again, outputs, "{:?}", record);
			let bytes = encode_fused_snapshot(&replayed).expect("whole");
			snapshots.push((replayed.has_triggered(), at + 1, record.seq, bytes));
		}
		prop_assert_eq!(&replayed, run.fused());
		prop_assert_eq!(replayed.state_hash(), run.fused().state_hash());

		// Recovery from a snapshot, in the middle of a cascade if there was one.
		if snapshots.iter().any(|(queued, ..)| *queued) {
			snapshots.retain(|(queued, ..)| *queued);
		}
		let (queued, next, seq, bytes) = cut.get(&snapshots);
		let (cap, interval) = (FillCap::default(), FeeInterval::default());
		let mut restored = decode_fused_snapshot(bytes, *seq, cap, interval, 20).expect("decodes");
		prop_assert_eq!(restored.has_triggered(), *queued);
		for (record, outputs) in &run.history[*next..] {
			let again = restored.apply(record).expect("record replays");
			prop_assert_eq!(&again, outputs, "{:?}", record);
		}
		prop_assert_eq!(&restored, run.fused());
		prop_assert_eq!(restored.state_hash(), run.fused().state_hash());
	}
}
