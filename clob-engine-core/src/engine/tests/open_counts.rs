//! The open-order cap counter against the scan it replaced: after random sequences of every
//! input that opens or closes an order or a stop, the counter equals the scan, survives an
//! encode and decode, and the cap rejects exactly what the scan would have rejected.

use super::*;
use crate::{
	Amend, CancelAll, CancelOrder, CancelTarget, OrderId, RejectReason, StopKind, TimeInForce,
};
use clob_primitives::MarketId;
use proptest::prelude::*;
use scale_codec::{Decode, Encode};

const ACCOUNTS: u8 = 3;
const MARKETS: MarketId = 2;
const FUNDS: u128 = 1 << 100;

#[derive(Clone, Debug)]
enum Op {
	Place {
		account: u8,
		market: MarketId,
		buy: bool,
		/// 0 GTC, 1 post-only, 2 IOC, 3 FOK, 4 market.
		shape: u8,
		price: u64,
		qty: u64,
	},
	Stop {
		account: u8,
		market: MarketId,
		buy: bool,
		market_stop: bool,
		away: u64,
		qty: u64,
	},
	/// Cancels the `pick`-th open order or stop of the account, by id or by nonce.
	Cancel {
		account: u8,
		pick: usize,
		by_nonce: bool,
	},
	CancelAll {
		account: u8,
		market: Option<MarketId>,
	},
	/// Amends the `pick`-th open order or stop of the account (a stop is refused).
	Amend {
		account: u8,
		pick: usize,
		price: u64,
		qty: u64,
	},
	/// Up to `count` `RunTriggeredStop` records, as the sequencer appends them.
	Run {
		count: u8,
	},
	/// Enables or disables a market and sets its cap, possibly below what accounts hold.
	Market {
		market: MarketId,
		enabled: bool,
		cap: u32,
	},
	Draining,
	Active,
	Freeze,
	/// Only while frozen.
	Emergency {
		account: u8,
		base: bool,
	},
	/// Only while frozen.
	Unfreeze,
}

fn op() -> impl Strategy<Value = Op> {
	let account = 1..=ACCOUNTS;
	let market = 0..MARKETS;
	prop_oneof![
		12 => (account.clone(), market.clone(), any::<bool>(), 0u8..5, 44u64..=56, 1u64..=4)
			.prop_map(|(account, market, buy, shape, price, qty)| Op::Place {
				account, market, buy, shape, price, qty,
			}),
		6 => (account.clone(), market.clone(), any::<bool>(), any::<bool>(), 0u64..4, 1u64..=4)
			.prop_map(|(account, market, buy, market_stop, away, qty)| Op::Stop {
				account, market, buy, market_stop, away, qty,
			}),
		4 => (account.clone(), any::<usize>(), any::<bool>())
			.prop_map(|(account, pick, by_nonce)| Op::Cancel { account, pick, by_nonce }),
		1 => (account.clone(), prop::option::of(market.clone()))
			.prop_map(|(account, market)| Op::CancelAll { account, market }),
		4 => (account.clone(), any::<usize>(), 44u64..=56, 1u64..=4)
			.prop_map(|(account, pick, price, qty)| Op::Amend { account, pick, price, qty }),
		4 => (1u8..4).prop_map(|count| Op::Run { count }),
		2 => (market, prop::bool::weighted(0.7), 1u32..5)
			.prop_map(|(market, enabled, cap)| Op::Market { market, enabled, cap }),
		1 => Just(Op::Draining),
		2 => Just(Op::Active),
		1 => Just(Op::Freeze),
		2 => (account, any::<bool>()).prop_map(|(account, base)| Op::Emergency { account, base }),
		1 => Just(Op::Unfreeze),
	]
}

fn capped_config(enabled: bool, cap: u32) -> MarketConfig {
	MarketConfig {
		enabled,
		max_open_orders: cap,
		..config()
	}
}

/// Two markets capped at 3, three accounts with funds no sequence can exhaust.
fn start() -> Harness {
	let mut h = Harness::new();
	h.apply(Input::TreasurySet { account: TREASURY });
	h.apply(Input::FeeAccountSet { account: FEES });
	for id in 0..MARKETS {
		h.apply(Input::MarketCreated {
			id,
			config: capped_config(true, 3),
			initial_price_ticks: 50,
			base_amount: 1,
			quote_amount: 1,
			base_credited: 0,
			quote_credited: 0,
		});
	}
	for n in 1..=ACCOUNTS {
		h.deposit(acct(n), BASE, FUNDS);
		h.deposit(acct(n), QUOTE, FUNDS);
	}
	h
}

/// The `pick`-th open order or stop of `account`: its id, market, and nonce.
fn picked(engine: &Engine, account: AccountId, pick: usize) -> Option<(OrderId, MarketId, u64)> {
	let open: Vec<OrderId> = engine
		.by_account
		.range((account, OrderId::MIN)..=(account, OrderId::MAX))
		.map(|(_, id)| *id)
		.collect();
	let id = *open.get(pick.checked_rem(open.len())?)?;
	match (engine.order(id), engine.stop(id)) {
		(Some(order), _) => Some((id, order.market, order.nonce)),
		(None, Some(stop)) => Some((id, stop.market, stop.nonce)),
		(None, None) => None,
	}
}

fn rejection(outputs: &[Output]) -> Option<RejectReason> {
	match outputs {
		[Output::OrderRejected { reason, .. }] => Some(*reason),
		_ => None,
	}
}

/// What a placement answers when the scan says the account is at the cap: the cap's own
/// rejection, or that of a check that runs before it; and without the scan saying so, never
/// the cap's. `later` are the reasons of the checks that run after the cap check.
fn check_cap(
	at_cap: bool,
	outputs: &[Output],
	later: &[RejectReason],
) -> Result<(), TestCaseError> {
	let reason = rejection(outputs);
	if at_cap {
		prop_assert!(reason.is_some(), "placed past the cap: {outputs:?}");
		prop_assert!(
			!later.iter().any(|late| reason == Some(*late)),
			"{reason:?}"
		);
	} else {
		prop_assert_ne!(reason, Some(RejectReason::TooManyOpenOrders));
	}
	Ok(())
}

fn at_cap(engine: &Engine, account: AccountId, market: MarketId) -> bool {
	engine.market(market).is_some_and(|listed| {
		engine.scanned_open_order_count(&account, market) >= listed.config.max_open_orders
	})
}

fn run(h: &mut Harness, nonce: &mut u64, op: Op) -> Result<(), TestCaseError> {
	*nonce += 1;
	let frozen = h.engine.mode() == EngineMode::Frozen;
	match op {
		Op::Place {
			account,
			market,
			buy,
			shape,
			price,
			qty,
		} => {
			let side = if buy { Side::Buy } else { Side::Sell };
			let order = match shape {
				4 => super::market(acct(account), side, qty, *nonce),
				shape => PlaceOrder {
					tif: match shape {
						0 => TimeInForce::Gtc,
						1 => TimeInForce::PostOnly,
						2 => TimeInForce::Ioc,
						_ => TimeInForce::Fok,
					},
					..limit(acct(account), side, price, qty, *nonce)
				},
			};
			let order = PlaceOrder { market, ..order };
			let can_rest = shape < 2;
			let full = can_rest && at_cap(&h.engine, order.account, market);
			let outputs = h.place(order);
			check_cap(
				full,
				&outputs,
				&[RejectReason::PriceOutOfBand, RejectReason::FokNotFilled],
			)?;
		}
		Op::Stop {
			account,
			market,
			buy,
			market_stop,
			away,
			qty,
		} => {
			let reference = h
				.engine
				.market(market)
				.map_or(50, |m| m.reference_price_ticks);
			let trigger = if buy {
				reference + away
			} else {
				reference.saturating_sub(away)
			};
			let stop = PlaceStop {
				account: acct(account),
				market,
				side: if buy { Side::Buy } else { Side::Sell },
				kind: if market_stop {
					StopKind::Market
				} else {
					StopKind::Limit
				},
				trigger_ticks: trigger,
				price_ticks: if market_stop { 0 } else { trigger },
				qty_lots: qty,
				nonce: *nonce,
				expiry: u64::MAX,
				signer: Signer::Account,
			};
			let full = at_cap(&h.engine, stop.account, market);
			let outputs = h.apply(Input::PlaceStop(stop));
			check_cap(
				full,
				&outputs,
				&[RejectReason::InsufficientBalance, RejectReason::Overflow],
			)?;
		}
		Op::Cancel {
			account,
			pick,
			by_nonce,
		} => {
			if let Some((id, market, placed_with)) = picked(&h.engine, acct(account), pick) {
				h.apply(Input::CancelOrder(CancelOrder {
					account: acct(account),
					market,
					target: if by_nonce {
						CancelTarget::Nonce(placed_with)
					} else {
						CancelTarget::Id(id)
					},
					signer: Signer::Account,
				}));
			}
		}
		Op::CancelAll { account, market } => {
			h.apply(Input::CancelAll(CancelAll {
				account: acct(account),
				market,
				nonce: *nonce,
				signer: Signer::Account,
			}));
		}
		Op::Amend {
			account,
			pick,
			price,
			qty,
		} => {
			if let Some((_, market, placed_with)) = picked(&h.engine, acct(account), pick) {
				h.apply(Input::Amend(Amend {
					account: acct(account),
					market,
					order_nonce: placed_with,
					price_ticks: price,
					qty_lots: qty,
					nonce: *nonce,
					expiry: u64::MAX,
					signer: Signer::Account,
				}));
			}
		}
		Op::Run { count } => {
			for _ in 0..count {
				h.apply(Input::RunTriggeredStop);
			}
		}
		Op::Market {
			market,
			enabled,
			cap,
		} => {
			h.apply(Input::MarketUpdated {
				id: market,
				config: capped_config(enabled, cap),
			});
		}
		Op::Draining => h
			.apply(Input::ModeChanged {
				mode: EngineMode::Draining,
			})
			.clear(),
		Op::Active => h
			.apply(Input::ModeChanged {
				mode: EngineMode::Active,
			})
			.clear(),
		Op::Freeze => h.freeze(),
		Op::Emergency { account, base } if frozen => {
			h.apply(Input::EmergencyWithdrawn {
				who: acct(account),
				asset: if base { BASE } else { QUOTE },
				amount: 0,
			});
		}
		Op::Unfreeze if frozen => {
			let mut ledger: Vec<(AccountId, AssetKind, u128)> = (1..=ACCOUNTS)
				.flat_map(|n| [(acct(n), BASE, FUNDS), (acct(n), QUOTE, FUNDS)])
				.collect();
			ledger.sort();
			h.apply(Input::Unfrozen {
				epoch: h.engine.epoch() + 1,
				ledger,
			});
		}
		Op::Emergency { .. } | Op::Unfreeze => {}
	}
	Ok(())
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(512))]

	/// `Harness::try_apply` compares the counter with the scan after every record, so the
	/// body only adds the cap rejections and the decode.
	#[test]
	fn counter_equals_scan_and_cap_rejects_as_the_scan_would(
		ops in prop::collection::vec(op(), 1..120)
	) {
		let mut h = start();
		let mut nonce = 0;
		for op in ops {
			run(&mut h, &mut nonce, op)?;
			let decoded = Engine::decode(&mut &h.engine.encode()[..]).expect("decodes");
			prop_assert_eq!(&decoded, &h.engine);
			prop_assert_eq!(decoded.state_hash(), h.engine.state_hash());
		}
	}
}

#[test]
fn closing_everything_leaves_no_entry() {
	let mut h = start();
	h.place(limit(acct(1), Side::Buy, 46, 1, 1));
	h.place(PlaceOrder {
		market: 1,
		..limit(acct(1), Side::Buy, 46, 1, 2)
	});
	assert_eq!(h.engine.open_counts.len(), 2);
	h.apply(Input::CancelAll(CancelAll {
		account: acct(1),
		market: None,
		nonce: 3,
		signer: Signer::Account,
	}));
	assert!(h.engine.open_counts.is_empty());
}

/// The counter is not in the encoding: an engine with open orders encodes to the bytes the
/// same state had before the counter existed, field by field.
#[test]
fn counter_is_not_encoded() {
	let mut h = start();
	h.place(limit(acct(1), Side::Buy, 46, 1, 1));
	let e = &h.engine;
	let fields = (
		(
			e.last_seq,
			e.last_timestamp,
			e.epoch,
			e.mode,
			e.treasury,
			e.fee_account,
		),
		(
			&e.markets,
			&e.balances,
			&e.orders,
			&e.by_account,
			&e.by_nonce,
			&e.nonces,
		),
		(
			&e.payouts,
			e.chain,
			&e.agents,
			&e.stops,
			&e.stops_by_trigger,
			&e.triggered,
		),
	);
	assert_eq!(e.encode(), fields.encode());
}
