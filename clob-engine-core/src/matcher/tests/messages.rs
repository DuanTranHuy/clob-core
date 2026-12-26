//! What a message does to the matcher's money, legs, and watermarks.

use super::*;
use crate::{
	input::EngineMode, Amend, BalanceError, CancelReason, PlaceStop, RejectReason, StopKind,
};
use proptest::prelude::*;

fn place(h: &mut Harness, order: PlaceOrder) -> Applied {
	let funds = h.funds_of(&order);
	h.send(order, funds)
}

fn rejection(order: &PlaceOrder, reason: RejectReason) -> Vec<Output> {
	vec![Output::OrderRejected {
		account: order.account,
		nonce: order.nonce,
		reason,
	}]
}

#[test]
fn short_funds_reject_and_refund() {
	let mut h = funded();
	// Two lots at 50 ticks lock 1_000 quote; the last case attaches the wrong asset.
	let base = Funds {
		asset: BASE,
		amount: 1_000,
	};
	let limit_buy = limit(acct(1), Side::Buy, 50, 2, 1);
	let market_buy = market(acct(1), Side::Buy, 2, 2);
	for (order, funds) in [
		(limit_buy, quote(999)),
		(limit_buy, base),
		(market_buy, base),
	] {
		let applied = h.send(order, funds);
		assert_eq!(
			applied.outputs,
			rejection(&order, RejectReason::InsufficientBalance)
		);
		assert_eq!(
			applied.returns,
			[
				credit(acct(1), funds.asset, funds.amount),
				closed(acct(1), 1)
			]
		);
	}
	// With nothing attached there is nothing to refund, but the leg still closes.
	let applied = h.send(limit_buy, quote(0));
	assert_eq!(applied.returns, [closed(acct(1), 1)]);
}

/// The ledger ran these checks too, but the matcher does not rely on it: a mode or a market
/// may have changed in between.
#[test]
fn its_own_checks_reject_and_refund() {
	let ok = limit(acct(1), Side::Buy, 50, 1, 1);
	let mut h = funded();
	let refused = |h: &mut Harness, order: PlaceOrder, reason| {
		let applied = h.send(order, quote(700));
		assert_eq!(applied.outputs, rejection(&order, reason), "{order:?}");
		let returns = [
			credit(acct(1), QUOTE, 700),
			Return::Closed {
				account: acct(1),
				market: order.market,
				legs: 1,
			},
		];
		assert_eq!(applied.returns, returns, "{order:?}");
	};
	let unknown = PlaceOrder { market: 9, ..ok };
	refused(&mut h, unknown, RejectReason::UnknownMarket);
	let empty = PlaceOrder { qty_lots: 0, ..ok };
	refused(&mut h, empty, RejectReason::InvalidOrder);
	let huge = PlaceOrder {
		price_ticks: u64::MAX,
		qty_lots: u64::MAX,
		..ok
	};
	refused(&mut h, huge, RejectReason::Overflow);
	h.apply(MatcherInput::MarketUpdated {
		id: 0,
		config: MarketConfig {
			enabled: false,
			..config()
		},
	});
	refused(&mut h, ok, RejectReason::MarketDisabled);
	h.apply(MatcherInput::ModeChanged {
		mode: EngineMode::Draining,
	});
	refused(&mut h, ok, RejectReason::NotActive);

	let mut bare = Harness::new();
	bare.apply(market_created(0, config()));
	bare.deposit(acct(1), QUOTE, 700);
	refused(&mut bare, ok, RejectReason::FeeAccountUnset);
}

/// The ledger alone reads the clock, so an expiry in the past does not matter here.
#[test]
fn expiry_is_not_checked() {
	let mut h = funded();
	let id = h.next_seq();
	h.place(PlaceOrder {
		expiry: 0,
		..limit(acct(1), Side::Buy, 50, 1, 1)
	});
	assert!(h.matcher.order(id).is_some());
}

#[test]
fn sweep_returns_proceeds_refund_and_remainder() {
	let mut h = funded();
	h.place(limit(acct(2), Side::Sell, 48, 2, 1));
	// Buys three lots at up to 50: two fill at 48, and the third does not rest.
	let ioc = PlaceOrder {
		tif: TimeInForce::Ioc,
		..limit(acct(1), Side::Buy, 50, 3, 1)
	};
	let applied = place(&mut h, ioc);
	assert_eq!(
		applied.returns,
		[
			// Of the 1_500 locked, 960 was paid: 40 came back as price improvement and 500 as
			// the lock of the third lot.
			credit(acct(1), QUOTE, 540),
			// 200 base less the 20 bps taker fee, rounded up.
			credit(acct(1), BASE, 199),
			// 960 quote less the 10 bps maker fee, rounded up.
			credit(acct(2), QUOTE, 959),
			closed(acct(1), 1),
			closed(acct(2), 1),
		]
	);
}

/// A resting order returns nothing: its funds stay as its lock, and its leg stays open.
#[test]
fn a_resting_order_keeps_its_lock_and_its_leg() {
	let mut h = funded();
	let buy = limit(acct(1), Side::Buy, 50, 2, 1);
	assert_eq!(place(&mut h, buy).returns, []);
	assert_eq!(h.held(acct(1), QUOTE), 1_000);
	// What is attached above the lock goes back.
	let more = limit(acct(1), Side::Buy, 49, 1, 2);
	let applied = h.send(more, quote(600));
	assert_eq!(applied.returns, [credit(acct(1), QUOTE, 110)]);
	// A partial fill closes only the taker's leg.
	let applied = place(&mut h, limit(acct(2), Side::Sell, 50, 1, 1));
	assert!(applied.returns.contains(&closed(acct(2), 1)));
	assert!(!applied
		.returns
		.iter()
		.any(|r| matches!(r, Return::Closed { account, .. } if *account == acct(1))));
	assert_eq!(h.held(acct(1), QUOTE), 990);
}

#[test]
fn closed_counts_each_finished_leg() {
	let legs = |applied: &Applied| -> Vec<Return> {
		let is_closed = |r: &&Return| matches!(r, Return::Closed { .. });
		applied.returns.iter().filter(is_closed).copied().collect()
	};
	let ioc = |order| PlaceOrder {
		tif: TimeInForce::Ioc,
		..order
	};
	let mut h = funded();
	// An IOC that finds nothing is done at once.
	let applied = place(&mut h, ioc(limit(acct(1), Side::Buy, 50, 1, 1)));
	assert_eq!(legs(&applied), [closed(acct(1), 1)]);
	// A taker that fills three makers whole, two of them of one account.
	for (n, nonce) in [(2, 1), (2, 2), (3, 1)] {
		h.place(limit(acct(n), Side::Sell, 50, 1, nonce));
	}
	let applied = place(&mut h, limit(acct(1), Side::Buy, 50, 3, 2));
	assert_eq!(
		legs(&applied),
		[closed(acct(1), 1), closed(acct(2), 2), closed(acct(3), 1)]
	);
	// Self-trade prevention cancels two resting orders. The taker rests, so only they close.
	h.place(limit(acct(1), Side::Sell, 50, 1, 3));
	h.place(limit(acct(1), Side::Sell, 50, 1, 4));
	let applied = place(&mut h, limit(acct(1), Side::Buy, 50, 1, 5));
	assert_eq!(legs(&applied), [closed(acct(1), 2)]);
	// The same with a taker that does not rest: its own leg closes as well.
	let applied = place(&mut h, ioc(limit(acct(1), Side::Sell, 50, 1, 6)));
	assert_eq!(legs(&applied), [closed(acct(1), 2)]);
	assert!(h.legs.is_empty());
}

#[test]
fn market_buy_spends_only_its_budget() {
	let mut h = funded();
	h.place(limit(acct(2), Side::Sell, 50, 5, 1));
	// One lot costs 500. The account has more free quote than the 1_200 it attaches.
	let applied = h.send(market(acct(1), Side::Buy, 5, 1), quote(1_200));
	assert!(matches!(
		applied.outputs.as_slice(),
		[
			Output::OrderAccepted { .. },
			Output::Fill(fill),
			Output::OrderCancelled {
				remaining_lots: 3,
				reason: CancelReason::Unfilled,
				..
			},
		] if fill.quote_amount == 1_000
	));
	assert!(applied.returns.contains(&credit(acct(1), QUOTE, 200)));

	// Even free quote inside the pool is not for the order to spend, whether it fills what it
	// can or has to fill whole.
	for (tif, nonce, fills) in [(TimeInForce::Ioc, 2, 1), (TimeInForce::Fok, 3, 0)] {
		let mut matcher = h.matcher.clone();
		matcher.pool.attach(&acct(1), quote(10_000)).unwrap();
		let order = PlaceOrder {
			tif,
			..market(acct(1), Side::Buy, 2, nonce)
		};
		let applied = matcher
			.apply(&MatcherRecord {
				seq: h.next_seq(),
				timestamp: h.now,
				input: message(
					h.next_seq(),
					Message::Place {
						order,
						funds: quote(500),
					},
				),
			})
			.unwrap();
		let traded: Vec<_> = applied
			.outputs
			.iter()
			.filter_map(|output| match output {
				Output::Fill(fill) => Some(fill.quote_amount),
				_ => None,
			})
			.collect();
		assert_eq!(traded, vec![500; fills], "{tif:?}");
	}
}

#[test]
fn fees_accrue_and_are_not_swept() {
	let mut h = funded();
	let trade = |h: &mut Harness, nonce| {
		h.place(limit(acct(2), Side::Sell, 50, 2, nonce));
		place(h, limit(acct(1), Side::Buy, 50, 2, nonce))
	};
	for nonce in 1..=2 {
		let applied = trade(&mut h, nonce);
		assert!(!applied
			.returns
			.iter()
			.any(|r| matches!(r, Return::Credit { account, .. } if *account == FEES)));
	}
	// Each trade pays 1 quote (10 bps of 1_000) and 1 base (20 bps of 200, rounded up).
	assert_eq!(h.matcher.accrued(&FEES, QUOTE), 2);
	assert_eq!(h.matcher.accrued(&FEES, BASE), 2);
	assert_eq!(h.held(FEES, QUOTE), 0);
	// Fees stay with the account of the fill they come from.
	let next = acct(102);
	h.apply(MatcherInput::FeeAccountSet { account: next });
	trade(&mut h, 3);
	assert_eq!(h.matcher.accrued(&FEES, QUOTE), 2);
	assert_eq!(h.matcher.accrued(&next, QUOTE), 1);
	assert_eq!(h.total_of(QUOTE), 300_000);
	assert_eq!(h.total_of(BASE), 300_000);
}

/// A fee account that trades does not get its waiting fees back with its own credits.
#[test]
fn a_trading_fee_account_leaves_its_fees_waiting() {
	let mut h = funded();
	h.apply(MatcherInput::FeeAccountSet { account: acct(1) });
	h.place(limit(acct(2), Side::Sell, 50, 2, 1));
	let applied = place(&mut h, limit(acct(1), Side::Buy, 50, 2, 1));
	assert_eq!(
		applied.returns,
		[
			credit(acct(1), BASE, 199),
			credit(acct(2), QUOTE, 999),
			closed(acct(1), 1),
			closed(acct(2), 1),
		]
	);
	assert_eq!(h.matcher.accrued(&acct(1), BASE), 1);
	assert_eq!(h.matcher.accrued(&acct(1), QUOTE), 1);
}

#[test]
fn stale_message_is_fatal() {
	let mut h = Harness::listed();
	let place = |from, seq| MatcherInput::Message {
		source: Source { from, seq },
		message: Message::Place {
			order: limit(acct(1), Side::Buy, 50, 0, 1),
			funds: quote(0),
		},
	};
	let stale = |from, applied, got| Err(MatcherError::StaleMessage { from, applied, got });
	// These go past the harness's count of legs, so they are applied to the matcher itself.
	let mut seq = h.seq;
	let mut try_apply = |input| {
		let before = h.matcher.clone();
		let record = MatcherRecord {
			seq: seq + 1,
			timestamp: h.now,
			input,
		};
		let applied = h.matcher.apply(&record);
		match &applied {
			Ok(_) => seq += 1,
			Err(_) => assert_eq!(h.matcher, before),
		}
		applied.map(|_| h.matcher.applied(1))
	};
	// Seqs start at 1.
	assert_eq!(try_apply(place(1, 0)), stale(1, 0, 0));
	assert_eq!(try_apply(place(1, 5)), Ok(5));
	assert_eq!(try_apply(place(1, 5)), stale(1, 5, 5));
	assert_eq!(try_apply(place(1, 4)), stale(1, 5, 4));
	// Gaps are normal: the sender's other records went elsewhere.
	assert_eq!(try_apply(place(1, 9)), Ok(9));
	// Another group counts by itself.
	assert_eq!(try_apply(place(2, 3)), Ok(9));
	assert_eq!(h.matcher.applied(2), 3);
	assert_eq!(h.matcher.applied(3), 0);
}

#[test]
fn records_must_follow_in_seq_and_time() {
	let mut matcher = Matcher::default();
	let advance = |seq, timestamp| MatcherRecord {
		seq,
		timestamp,
		input: MatcherInput::Advance,
	};
	assert_eq!(matcher.apply(&advance(1, 1_000)), Ok(Applied::default()));
	for seq in [1, 3] {
		assert_eq!(
			matcher.apply(&advance(seq, 1_000)),
			Err(MatcherError::SeqGap {
				expected: 2,
				got: seq
			})
		);
	}
	assert_eq!(
		matcher.apply(&advance(2, 999)),
		Err(MatcherError::TimeWentBack {
			last: 1_000,
			got: 999
		})
	);
	assert_eq!(matcher.last_seq(), 1);
	assert_eq!(matcher.apply(&advance(2, 1_000)), Ok(Applied::default()));
}

#[test]
fn other_messages_are_unsupported() {
	let mut h = funded();
	let (account, signer) = (acct(1), Signer::Account);
	let stop = PlaceStop {
		account,
		market: 0,
		side: Side::Sell,
		kind: StopKind::Limit,
		trigger_ticks: 40,
		price_ticks: 40,
		qty_lots: 1,
		nonce: 1,
		expiry: u64::MAX,
		signer,
	};
	let amend = Amend {
		account,
		market: 0,
		order_nonce: 1,
		price_ticks: 50,
		qty_lots: 1,
		nonce: 2,
		expiry: u64::MAX,
		signer,
	};
	let seq = h.next_seq();
	for unsupported in [
		Message::PlaceStop {
			stop,
			funds: Funds {
				asset: BASE,
				amount: 100,
			},
		},
		Message::Amend {
			amend,
			base: 100,
			quote: 500,
		},
		Message::ReleaseFor {
			withdraw_id: 1,
			account,
			asset: BASE,
			need: 1,
		},
	] {
		assert_eq!(
			h.try_apply(message(seq, unsupported)),
			Err(MatcherError::Unsupported(seq))
		);
	}
}

/// Funds the matcher could not add up are refused before anything moves. Checked later, they
/// would overflow in the middle of a match.
#[test]
fn funds_above_u128_in_all_are_refused_up_front() {
	let mut h = Harness::new();
	h.apply(MatcherInput::FeeAccountSet { account: FEES });
	let config = MarketConfig {
		lot_size: 1 << 127,
		..config()
	};
	h.apply(market_created(0, config));
	h.deposit(acct(1), BASE, 1 << 127);
	h.place(limit(acct(1), Side::Sell, 50, 1, 1));
	let refused = message(
		h.next_seq(),
		Message::Place {
			order: limit(acct(2), Side::Sell, 50, 1, 1),
			funds: Funds {
				asset: BASE,
				amount: 1 << 127,
			},
		},
	);
	assert_eq!(
		h.try_apply(refused),
		Err(MatcherError::Balance(BalanceError::Overflow))
	);
	// Once the first lot has left, another one fits.
	h.deposit(acct(3), QUOTE, 500);
	h.place(limit(acct(3), Side::Buy, 50, 1, 1));
	h.deposit(acct(2), BASE, 1 << 127);
	h.place(limit(acct(2), Side::Sell, 50, 1, 2));
	assert_eq!(h.held(acct(2), BASE), 1 << 127);
}

#[test]
fn state_hash_covers_accruals_and_watermarks() {
	let trade = |fees| {
		let mut h = funded();
		h.apply(MatcherInput::FeeAccountSet { account: fees });
		h.place(limit(acct(2), Side::Sell, 50, 2, 1));
		h.place(limit(acct(1), Side::Buy, 50, 2, 1));
		h.apply(MatcherInput::FeeAccountSet { account: FEES });
		h.matcher
	};
	assert_eq!(trade(FEES).state_hash(), trade(FEES).state_hash());
	// The two differ only in whose fees wait.
	assert_ne!(trade(FEES).state_hash(), trade(acct(102)).state_hash());

	let after = |source| {
		let mut h = Harness::listed();
		let order = limit(acct(1), Side::Buy, 50, 0, 1);
		let record = MatcherRecord {
			seq: h.next_seq(),
			timestamp: h.now,
			input: MatcherInput::Message {
				source,
				message: Message::Place {
					order,
					funds: quote(0),
				},
			},
		};
		h.matcher.apply(&record).unwrap();
		h.matcher.state_hash()
	};
	let hashes = [(1, 1), (1, 2), (2, 1)].map(|(from, seq)| after(Source { from, seq }));
	assert_ne!(hashes[0], hashes[1]);
	assert_ne!(hashes[0], hashes[2]);
}

/// Any order at prices around the reference, with how much of its funds the ledger attaches,
/// in percent.
fn any_order() -> impl Strategy<Value = (PlaceOrder, u128)> {
	let tif = prop::sample::select(vec![
		TimeInForce::Gtc,
		TimeInForce::Gtc,
		TimeInForce::Ioc,
		TimeInForce::Fok,
		TimeInForce::PostOnly,
	]);
	let percent = prop::sample::select(vec![100, 100, 100, 100, 150, 99, 0]);
	(
		1u8..=3,
		0u32..=1,
		any::<bool>(),
		0..5,
		tif,
		44u64..=56,
		0u64..=6,
		percent,
	)
		.prop_map(
			|(n, market_id, buy, kind, tif, price_ticks, qty_lots, percent)| {
				let side = if buy { Side::Buy } else { Side::Sell };
				let order = match kind {
					0 => market(acct(n), side, qty_lots, 0),
					_ => limit(acct(n), side, price_ticks, qty_lots, 0),
				};
				let order = PlaceOrder {
					market: market_id,
					tif,
					..order
				};
				(order, percent)
			},
		)
}

#[derive(Clone, Debug)]
enum Op {
	Place(PlaceOrder, u128),
	/// Cancels the `pick`-th open order of the account, by id or by nonce.
	Cancel {
		account: u8,
		pick: usize,
		by_nonce: bool,
	},
	CancelAll {
		account: u8,
		market: Option<MarketId>,
	},
}

fn any_op() -> impl Strategy<Value = Op> {
	prop_oneof![
		12 => any_order().prop_map(|(order, percent)| Op::Place(order, percent)),
		3 => (1u8..=3, any::<usize>(), any::<bool>())
			.prop_map(|(account, pick, by_nonce)| Op::Cancel { account, pick, by_nonce }),
		1 => (1u8..=3, prop::option::of(0u32..=1))
			.prop_map(|(account, market)| Op::CancelAll { account, market }),
	]
}

fn run(h: &mut Harness, nonce: u64, op: Op) {
	match op {
		Op::Place(order, percent) => {
			let order = PlaceOrder { nonce, ..order };
			let due = h.funds_of(&order);
			let amount = (due.amount * percent / 100).min(h.free(order.account, due.asset));
			h.send(order, Funds { amount, ..due });
		}
		Op::Cancel {
			account,
			pick,
			by_nonce,
		} => {
			let open: Vec<_> = h
				.matcher
				.open_orders()
				.filter(|order| order.account == acct(account))
				.collect();
			let Some(order) = pick.checked_rem(open.len()).map(|i| *open[i]) else {
				return;
			};
			let target = if by_nonce {
				CancelTarget::Nonce(order.nonce)
			} else {
				CancelTarget::Id(order.id)
			};
			h.cancel(cancel_order(order.account, order.market, target));
			assert!(h.matcher.order(order.id).is_none());
		}
		Op::CancelAll { account, market } => {
			h.cancel_all(cancel_all(acct(account), market));
		}
	}
}

proptest! {
	/// After every record nothing free is left in the matcher, every open leg is a resting
	/// order (the harness checks both), what is held is exactly the locks of the open orders,
	/// and no money appears or is lost.
	#[test]
	fn nothing_free_remains_after_any_record(
		fill_cap in 1usize..=4,
		fee_interval in 1u64..=40,
		ops in prop::collection::vec(any_op(), 1..80),
	) {
		let mut h = funded().with_fee_interval(fee_interval);
		// Market 1 trades the same assets with a cap that is quickly reached.
		h.apply(market_created(1, MarketConfig { max_open_orders: 2, ..config() }));
		h.matcher = h.matcher.with_fill_cap(crate::FillCap::new(fill_cap).unwrap());
		for (nonce, op) in (1..).zip(ops) {
			run(&mut h, nonce, op);

			let mut locks: BTreeMap<(AccountId, AssetKind), u128> = BTreeMap::new();
			for order in h.matcher.open_orders() {
				let config = h.matcher.market(order.market).unwrap().config;
				let (asset, amount) = crate::lock::lock_of(
					&config, order.side, order.price_ticks, order.remaining_lots,
				).unwrap();
				*locks.entry((order.account, asset)).or_insert(0) += amount;
			}
			for n in 1..=3 {
				for asset in [BASE, QUOTE] {
					let locked = locks.get(&(acct(n), asset)).copied().unwrap_or(0);
					prop_assert_eq!(h.held(acct(n), asset), locked);
				}
			}
			for asset in [BASE, QUOTE] {
				prop_assert_eq!(h.total_of(asset), 300_000);
			}
		}
	}
}
