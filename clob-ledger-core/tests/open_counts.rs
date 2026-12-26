//! The open-order cap counter against a scan: after random sequences of every input that opens or
//! closes an order or a stop, the matcher's counter and the ledger's open legs equal the scan, and
//! the cap rejects exactly what the scan would have rejected. The counter is not in a snapshot, so
//! after every record one is taken and read back too.

mod common;

use clob_engine_core::{
	AccountId, Amend, CancelAll, CancelOrder, CancelTarget, EngineMode, FeeInterval, FillCap,
	Matcher, OrderId, OrderKind, Output, PlaceOrder, PlaceStop, RejectReason, Side, Signer,
	StopKind, TimeInForce,
};
use clob_ledger_core::{decode_fused_snapshot, encode_fused_snapshot, Fused, Input};
use clob_primitives::{AssetKind, MarketConfig, MarketId};
use common::{acct, config, Driver, BASE, FEES, QUOTE, TREASURY};
use proptest::prelude::*;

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
		band_up_bps: 1_000,
		band_down_bps: 1_000,
		..config()
	}
}

/// Two markets capped at 3, three accounts with funds that no trading can exhaust.
fn start() -> Driver {
	let mut h = Driver {
		fused: Fused::new(FillCap::default(), FeeInterval::default(), 20),
	};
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
		for asset in [BASE, QUOTE] {
			h.apply(Input::Deposited {
				who: acct(n),
				asset,
				amount: FUNDS,
			});
		}
	}
	h
}

/// Every open order and stop of `account`, oldest first: its id, market, and nonce.
fn open_of(matcher: &Matcher, account: AccountId) -> Vec<(OrderId, MarketId, u64)> {
	let orders = matcher
		.open_orders()
		.filter(|order| order.account == account);
	let stops = matcher.open_stops().filter(|stop| stop.account == account);
	let mut open: Vec<_> = orders
		.map(|order| (order.id, order.market, order.nonce))
		.chain(stops.map(|stop| (stop.id, stop.market, stop.nonce)))
		.collect();
	open.sort();
	open
}

fn picked(matcher: &Matcher, account: AccountId, pick: usize) -> Option<(OrderId, MarketId, u64)> {
	let open = open_of(matcher, account);
	Some(open[pick.checked_rem(open.len())?])
}

/// The count without the counter: a walk over all that is open.
fn scanned(matcher: &Matcher, account: AccountId, market: MarketId) -> u32 {
	let open = open_of(matcher, account);
	let here = open.iter().filter(|(_, at, _)| *at == market);
	u32::try_from(here.count()).expect("fits")
}

fn check_counts(fused: &Fused) -> Result<(), TestCaseError> {
	for account in (1..=ACCOUNTS).map(acct) {
		for market in 0..MARKETS {
			let open = scanned(fused.matcher(), account, market);
			let counted = fused.matcher().open_order_count(&account, market);
			prop_assert_eq!(counted, open, "{:?} in market {}", account, market);
			let legs = fused.ledger().open_legs(&account, market);
			prop_assert_eq!(legs, open, "{:?} in market {}", account, market);
		}
	}
	let (bytes, seq) = (
		encode_fused_snapshot(fused).expect("whole"),
		fused.ledger().last_seq(),
	);
	let (cap, interval) = (FillCap::default(), FeeInterval::default());
	let decoded = decode_fused_snapshot(&bytes, seq, cap, interval, 20);
	prop_assert_eq!(decoded.as_ref(), Ok(fused));
	Ok(())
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

fn at_cap(matcher: &Matcher, account: AccountId, market: MarketId) -> bool {
	matcher
		.market(market)
		.is_some_and(|listed| scanned(matcher, account, market) >= listed.config.max_open_orders)
}

fn run(h: &mut Driver, nonce: &mut u64, op: Op) -> Result<(), TestCaseError> {
	*nonce += 1;
	let frozen = h.fused.ledger().mode() == EngineMode::Frozen;
	match op {
		Op::Place {
			account,
			market,
			buy,
			shape,
			price,
			qty,
		} => {
			let (kind, tif, price_ticks) = match shape {
				0 => (OrderKind::Limit, TimeInForce::Gtc, price),
				1 => (OrderKind::Limit, TimeInForce::PostOnly, price),
				2 => (OrderKind::Limit, TimeInForce::Ioc, price),
				3 => (OrderKind::Limit, TimeInForce::Fok, price),
				_ => (OrderKind::Market, TimeInForce::Ioc, 0),
			};
			let order = PlaceOrder {
				account: acct(account),
				market,
				side: if buy { Side::Buy } else { Side::Sell },
				kind,
				tif,
				price_ticks,
				qty_lots: qty,
				nonce: *nonce,
				expiry: u64::MAX,
				signer: Signer::Account,
			};
			let can_rest = shape < 2;
			let full = can_rest && at_cap(h.fused.matcher(), order.account, market);
			let outputs = h.apply(Input::PlaceOrder(order));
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
			let matcher = h.fused.matcher();
			let reference = matcher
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
			let full = at_cap(h.fused.matcher(), stop.account, market);
			let outputs = h.apply(Input::PlaceStop(stop));
			// The ledger checks the lock before the matcher checks the cap, so no check is later.
			check_cap(full, &outputs, &[])?;
		}
		Op::Cancel {
			account,
			pick,
			by_nonce,
		} => {
			if let Some((id, market, placed_with)) = picked(h.fused.matcher(), acct(account), pick)
			{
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
			if let Some((_, market, placed_with)) = picked(h.fused.matcher(), acct(account), pick) {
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
				check_counts(&h.fused)?;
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
		Op::Freeze => h
			.apply(Input::ModeChanged {
				mode: EngineMode::Frozen,
			})
			.clear(),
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
				epoch: h.fused.ledger().epoch() + 1,
				ledger,
			});
		}
		Op::Emergency { .. } | Op::Unfreeze => {}
	}
	Ok(())
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(512))]

	#[test]
	fn counter_equals_scan_and_cap_rejects_as_the_scan_would(
		ops in prop::collection::vec(op(), 1..120)
	) {
		let mut h = start();
		let mut nonce = 0;
		for op in ops {
			run(&mut h, &mut nonce, op)?;
			check_counts(&h.fused)?;
		}
	}
}
