//! Property test: trading never creates or destroys funds, and the batches built from a fused run
//! keep the chain's `Ledger` equal to what the ledger and the matcher hold together.
//!
//! - Per asset, the sum of every `Fused::total` (free, held by orders and stops, and fees not
//!   paid out yet) changes only by deposits, listing credits, withdraw payouts, and payouts the
//!   chain failed and credited back.
//! - A simulated pallet credits deposits and listings to its `Ledger` and settles batches
//!   the way `settle_batch` does: every delta through `clob_primitives::apply_delta`, then
//!   every non-zero withdrawal as a checked debit, then the payout's outcome. The matcher moves
//!   the funds of a trade and `Fill::deltas` tells the chain about it; after every record,
//!   settling everything pending must leave the simulated `Ledger` equal to `Fused::total`, key
//!   by key, so any path where the two disagree fails here.

mod common;

use clob_engine_core::{
	AccountId, Amend, BatchBuilder, BatchLimits, CancelOrder, CancelTarget, EngineMode,
	FeeInterval, FillCap, OrderKind, Output, PlaceOrder, PlaceStop, Side, Signer, StopKind,
	TimeInForce,
};
use clob_ledger_core::{observe, Fused, Input, Payout};
use clob_primitives::{
	apply_delta, check_shape, AssetKind, Batch, BatchId, MarketConfig, Seq, WithdrawId,
};
use common::{
	acct, assert_locks_match_orders, config, market_created, Driver, BASE, FEES, QUOTE, TREASURY,
};
use proptest::prelude::*;
use std::collections::BTreeMap;

/// The runtime's `MaxDeltas` and `MaxWithdrawals`.
const LIMITS: BatchLimits = BatchLimits {
	max_deltas: 10_000,
	max_withdrawals: 256,
};

type Ledger = BTreeMap<(AccountId, AssetKind), u128>;

#[derive(Clone, Debug)]
enum Op {
	Deposit {
		account: u8,
		base: bool,
		amount: u128,
	},
	/// A limit order, or a market order (price 0).
	Place {
		account: u8,
		side: Side,
		market_order: bool,
		tif: TimeInForce,
		price: u64,
		qty: u64,
	},
	Cancel {
		account: u8,
		target: u64,
	},
	/// Amends the `pick`-th open order (modulo how many there are) to `price` and `qty`; a
	/// zero `price` keeps the order's own. With an empty book it names no order.
	Amend {
		pick: usize,
		price: u64,
		qty: u64,
	},
	/// A stop `away` ticks past the market's reference price on its side (0 is refused as
	/// already triggered). A stop-limit's price is `over` ticks above its trigger.
	Stop {
		account: u8,
		side: Side,
		market_stop: bool,
		away: u64,
		over: u64,
		qty: u64,
	},
	/// Cancels the `pick`-th open stop (modulo how many there are), by id or by nonce.
	CancelStop {
		pick: usize,
		by_nonce: bool,
	},
	Withdraw {
		account: u8,
		base: bool,
		amount: u128,
	},
	/// The chain settles every pending record. Bit `i % 64` of `fails` makes the `i`-th
	/// payout fail, so the pallet credits it back.
	Settle {
		fails: u64,
	},
}

fn asset(base: bool) -> AssetKind {
	if base {
		BASE
	} else {
		QUOTE
	}
}

fn op() -> impl Strategy<Value = Op> {
	let tif = prop_oneof![
		3 => Just(TimeInForce::Gtc),
		1 => Just(TimeInForce::Ioc),
		1 => Just(TimeInForce::PostOnly)
	];
	prop_oneof![
		2 => (0u8..4, any::<bool>(), 1u128..5_000)
			.prop_map(|(account, base, amount)| Op::Deposit { account, base, amount }),
		6 => (0u8..4, any::<bool>(), prop::bool::weighted(0.15), tif, 1u64..=20, 1u64..=10)
			.prop_map(|(account, buy, market_order, tif, price, qty)| Op::Place {
				account,
				side: if buy { Side::Buy } else { Side::Sell },
				market_order,
				// GTC and IOC market orders never rest; post-only ones are rejected.
				tif,
				// A market order has price 0, so a market buy pays from its available quote.
				price: if market_order { 0 } else { price },
				qty,
			}),
		1 => (0u8..4, 0u64..400).prop_map(|(account, target)| Op::Cancel { account, target }),
		3 => (any::<usize>(), prop_oneof![Just(0u64), 1u64..=20], 0u64..=12)
			.prop_map(|(pick, price, qty)| Op::Amend { pick, price, qty }),
		3 => (0u8..4, any::<bool>(), prop::bool::weighted(0.3), 0u64..6, 0u64..3, 1u64..=10)
			.prop_map(|(account, buy, market_stop, away, over, qty)| Op::Stop {
				account,
				side: if buy { Side::Buy } else { Side::Sell },
				market_stop,
				away,
				over,
				qty,
			}),
		2 => (any::<usize>(), any::<bool>())
			.prop_map(|(pick, by_nonce)| Op::CancelStop { pick, by_nonce }),
		1 => (0u8..4, any::<bool>(), 1u128..3_000)
			.prop_map(|(account, base, amount)| Op::Withdraw { account, base, amount }),
		1 => any::<u64>().prop_map(|fails| Op::Settle { fails }),
	]
}

/// The pallet's state that settlement touches: `Ledger`, `LastBatchId`, and `LastSeq`.
#[derive(Clone, Default)]
struct Chain {
	ledger: Ledger,
	last_batch_id: BatchId,
	last_seq: Seq,
}

impl Chain {
	fn credit(&mut self, account: AccountId, asset: AssetKind, amount: u128) {
		let entry = self.ledger.entry((account, asset)).or_default();
		*entry = entry.checked_add(amount).expect("the ledger fits in u128");
	}

	/// Settles `batch` as `settle_batch` does and panics where the pallet would reject it:
	/// shape, order, and size; every delta through `apply_delta`; then every non-zero
	/// withdrawal as a checked debit. Returns the payouts it debited, which `fused` still
	/// tracks because the chain has not reported them yet.
	fn settle(&mut self, batch: &Batch<AccountId>, fused: &Fused) -> Vec<(WithdrawId, Payout)> {
		assert_eq!(check_shape(batch), Ok(()));
		assert_eq!(
			(batch.batch_id, batch.seq_start),
			(self.last_batch_id + 1, self.last_seq + 1),
			"BatchOutOfOrder"
		);
		assert!(
			batch.deltas.len() <= LIMITS.max_deltas
				&& batch.withdrawals.len() <= LIMITS.max_withdrawals,
			"BatchTooLarge"
		);
		for delta in &batch.deltas {
			let key = (delta.account, delta.asset);
			let before = self.ledger.get(&key).copied().unwrap_or(0);
			let after = apply_delta(before, delta.amount)
				.unwrap_or_else(|| panic!("NegativeBalance: {delta:?} on {before}"));
			self.ledger.insert(key, after);
		}
		let mut payouts = Vec::new();
		for answer in batch.withdrawals.iter().filter(|answer| answer.paid > 0) {
			let payout = *fused
				.ledger()
				.payout(answer.id)
				.expect("the ledger tracks every non-zero answer until the chain reports it");
			assert_eq!(payout.amount, answer.paid);
			let key = (payout.who, payout.asset);
			let before = self.ledger.get(&key).copied().unwrap_or(0);
			let after = before.checked_sub(answer.paid).unwrap_or_else(|| {
				panic!(
					"NegativeBalance: withdrawal {} of {} on {before}",
					answer.id, answer.paid
				)
			});
			self.ledger.insert(key, after);
			payouts.push((answer.id, payout));
		}
		self.last_batch_id = batch.batch_id;
		self.last_seq = batch.seq_end;
		payouts
	}
}

/// The simulated `Ledger` (zero entries ignored) equals `Fused::total`, key by key.
fn assert_ledger_matches(ledger: &Ledger, fused: &Fused) {
	let chain: Ledger = ledger
		.iter()
		.filter(|(_, amount)| **amount > 0)
		.map(|(key, amount)| (*key, *amount))
		.collect();
	assert_eq!(
		chain,
		totals(fused),
		"the chain's Ledger and the totals differ"
	);
}

/// `Fused::total` of every key that has any.
fn totals(fused: &Fused) -> Ledger {
	fused
		.balances()
		.map(|(account, asset, _, _)| {
			let total = fused.total(&account, asset).expect("fits");
			((account, asset), total)
		})
		.collect()
}

/// The fused exchange, a settler that observes every record, and the simulated chain.
struct Sim {
	driver: Driver,
	settler: BatchBuilder,
	chain: Chain,
}

impl Sim {
	/// Treasury and fee account set; market 0 listed, crediting the treasury 1_000 base and
	/// 50_000 quote, then given an upper price band.
	fn new() -> Self {
		let mut sim = Self {
			driver: Driver {
				fused: Fused::new(FillCap::default(), FeeInterval::default(), 20),
			},
			settler: BatchBuilder::new(0, 0, 0),
			chain: Chain::default(),
		};
		sim.step(Input::TreasurySet { account: TREASURY });
		sim.step(Input::FeeAccountSet { account: FEES });
		sim.step(market_created(1_000, 50_000));
		// A stop-market buy locks at the top of the band, so it needs one: buys may go up to
		// twice the reference price.
		sim.step(Input::MarketUpdated {
			id: 0,
			config: MarketConfig {
				band_up_bps: 10_000,
				..config()
			},
		});
		sim
	}

	/// Journals and applies `input`, then a `RunTriggeredStop` for every stop that triggers,
	/// and shows each record to the settler. Returns the outputs of all of them. A chain input that credits
	/// the `Ledger` credits the simulated one first, as the pallet did before emitting it.
	/// The test has no journal file, so every record counts as committed.
	fn step(&mut self, input: Input) -> Vec<Output> {
		match &input {
			Input::Deposited { who, asset, amount } => self.chain.credit(*who, *asset, *amount),
			Input::MarketCreated {
				config,
				base_credited,
				quote_credited,
				..
			} => {
				self.chain.credit(TREASURY, config.base, *base_credited);
				self.chain.credit(TREASURY, config.quote, *quote_credited);
			}
			_ => {}
		}
		let mut outputs = self.journal(input);
		// As the sequencer does: triggered stops run, one record each, before the next input.
		while self.driver.fused.has_triggered()
			&& self.driver.fused.ledger().mode() == EngineMode::Active
		{
			outputs.extend(self.journal(Input::RunTriggeredStop));
		}
		outputs
	}

	fn journal(&mut self, input: Input) -> Vec<Output> {
		let record = self.driver.record(input);
		let outputs = self.driver.fused.apply(&record).expect("record applies");
		observe(&mut self.settler, &record, &outputs).expect("records are contiguous");
		outputs
	}

	/// The chain settles every pending record, then reports each payout's outcome, which the
	/// chain watcher journals: `WithdrawFailed` (the pallet credited the `Ledger` back) where
	/// `fails` says so, `Withdrawn` otherwise. Returns the failed payouts.
	fn settle(&mut self, fails: u64) -> Vec<Payout> {
		let batches = self.settler.build(LIMITS).expect("records fit");
		let mut payouts = Vec::new();
		for batch in &batches {
			payouts.extend(self.chain.settle(batch, &self.driver.fused));
			self.settler
				.settled(batch.batch_id, batch.seq_end)
				.expect("the chain settled observed records");
		}
		let mut failed = Vec::new();
		for (i, (id, payout)) in payouts.into_iter().enumerate() {
			if fails & (1u64 << (i % 64)) != 0 {
				self.chain.credit(payout.who, payout.asset, payout.amount);
				self.step(Input::WithdrawFailed { id });
				failed.push(payout);
			} else {
				self.step(Input::Withdrawn { id });
			}
		}
		failed
	}

	/// Settling everything pending now, with every payout succeeding, must leave the
	/// simulated `Ledger` equal to `Fused::total`: the ledger debits a payout when it
	/// answers, the chain when it settles the answer.
	fn assert_ledger_in_step(&self) {
		let mut chain = self.chain.clone();
		for batch in self.settler.build(LIMITS).expect("records fit") {
			chain.settle(&batch, &self.driver.fused);
		}
		assert_ledger_matches(&chain.ledger, &self.driver.fused);
	}
}

proptest! {
	#[test]
	fn funds_are_conserved_and_batches_keep_the_ledger_in_step(ops in prop::collection::vec(op(), 1..300)) {
		let mut sim = Sim::new();
		let mut expected: BTreeMap<AssetKind, u128> = BTreeMap::from([(BASE, 1_000), (QUOTE, 50_000)]);
		let mut next_withdraw: WithdrawId = 0;
		for (nonce, op) in (1u64..).zip(&ops) {
			let outputs = match *op {
				Op::Deposit { account, base, amount } => {
					*expected.get_mut(&asset(base)).unwrap() += amount;
					sim.step(Input::Deposited { who: acct(account), asset: asset(base), amount })
				}
				Op::Place { account, side, market_order, tif, price, qty } => sim.step(Input::PlaceOrder(PlaceOrder {
					account: acct(account),
					market: 0,
					side,
					kind: if market_order { OrderKind::Market } else { OrderKind::Limit },
					tif,
					price_ticks: price,
					qty_lots: qty,
					nonce,
					expiry: u64::MAX,
					signer: Signer::Account,
				})),
				Op::Cancel { account, target } => sim.step(Input::CancelOrder(CancelOrder {
					account: acct(account),
					market: 0,
					target: CancelTarget::Id(target),
					signer: Signer::Account,
				})),
				Op::Amend { pick, price, qty } => {
					let matcher = sim.driver.fused.matcher();
					let open = matcher.open_orders().count();
					let target = (open > 0).then(|| matcher.open_orders().nth(pick % open)).flatten().copied();
					let amend = match target {
						Some(order) => Amend {
							account: order.account,
							market: 0,
							order_nonce: order.nonce,
							price_ticks: if price == 0 { order.price_ticks } else { price },
							qty_lots: qty,
							nonce,
							expiry: u64::MAX,
							signer: Signer::Account,
						},
						None => Amend {
							account: acct(0),
							market: 0,
							order_nonce: nonce,
							price_ticks: price,
							qty_lots: qty,
							nonce,
							expiry: u64::MAX,
							signer: Signer::Account,
						},
					};
					sim.step(Input::Amend(amend))
				}
				Op::Stop { account, side, market_stop, away, over, qty } => {
					let reference = sim.driver.fused.matcher().market(0).expect("listed").reference_price_ticks;
					let trigger_ticks = match side {
						Side::Buy => reference + away,
						Side::Sell => reference.saturating_sub(away),
					};
					sim.step(Input::PlaceStop(PlaceStop {
						account: acct(account),
						market: 0,
						side,
						kind: if market_stop { StopKind::Market } else { StopKind::Limit },
						trigger_ticks,
						price_ticks: if market_stop { 0 } else { trigger_ticks + over },
						qty_lots: qty,
						nonce,
						expiry: u64::MAX,
						signer: Signer::Account,
					}))
				}
				Op::CancelStop { pick, by_nonce } => {
					let matcher = sim.driver.fused.matcher();
					let open = matcher.open_stops().count();
					let target = (open > 0).then(|| matcher.open_stops().nth(pick % open)).flatten().copied();
					let cancel = match target {
						Some(stop) => CancelOrder {
							account: stop.account,
							market: 0,
							target: if by_nonce { CancelTarget::Nonce(stop.nonce) } else { CancelTarget::Id(stop.id) },
							signer: Signer::Account,
						},
						None => CancelOrder {
							account: acct(0),
							market: 0,
							target: CancelTarget::Nonce(nonce),
							signer: Signer::Account,
						},
					};
					sim.step(Input::CancelOrder(cancel))
				}
				Op::Withdraw { account, base, amount } => {
					next_withdraw += 1;
					sim.step(Input::WithdrawRequested { id: next_withdraw, who: acct(account), asset: asset(base), amount })
				}
				Op::Settle { fails } => {
					for payout in sim.settle(fails) {
						*expected.get_mut(&payout.asset).unwrap() += payout.amount;
					}
					Vec::new()
				}
			};
			for output in outputs {
				if let Output::WithdrawAnswered { asset, paid, .. } = output {
					*expected.get_mut(&asset).unwrap() -= paid;
				}
			}
			let mut found = BTreeMap::from([(BASE, 0), (QUOTE, 0)]);
			for ((_, asset), total) in totals(&sim.driver.fused) {
				*found.get_mut(&asset).unwrap() += total;
			}
			prop_assert_eq!(&found, &expected);
			assert_locks_match_orders(&sim.driver.fused);
			sim.assert_ledger_in_step();
		}
		// Settle the rest for real: the chain's `Ledger` now equals `Fused::total`.
		sim.settle(0);
		assert_ledger_matches(&sim.chain.ledger, &sim.driver.fused);
	}
}
