//! Property test: the ledger and the matcher joined, against a naive reference model that scans
//! a plain list for the best order on every step.

mod common;

use clob_engine_core::{
	CancelOrder, CancelTarget, FillCap, OrderId, OrderKind, Output, PlaceOrder, Side, Signer,
	TimeInForce,
};
use clob_ledger_core::Input;
use common::{acct, assert_locks_match_orders, Driver, BASE, QUOTE};
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum Op {
	/// A limit order, or a market order (well formed only with `price` 0 and not post-only).
	Place {
		account: u8,
		side: Side,
		kind: OrderKind,
		tif: TimeInForce,
		price: u64,
		qty: u64,
	},
	/// Cancels the `pick`-th order placed so far (modulo), as its owner.
	Cancel { pick: usize },
}

/// One op's outcome in a form both the exchange and the model produce.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
	Accepted(OrderId),
	Rejected,
	Fill {
		maker: OrderId,
		taker: OrderId,
		price: u64,
		qty: u64,
	},
	Rested(OrderId, u64),
	Cancelled(OrderId, u64),
	CancelRejected,
}

#[derive(Clone, Debug)]
struct ModelOrder {
	id: OrderId,
	account: u8,
	side: Side,
	price: u64,
	remaining: u64,
}

/// Orders in arrival order; every step scans the whole list.
struct Model {
	fill_cap: usize,
	orders: Vec<ModelOrder>,
}

impl Model {
	fn place(&mut self, id: OrderId, account: u8, op: &Op) -> Vec<Event> {
		let Op::Place {
			side,
			kind,
			tif,
			price,
			qty,
			..
		} = *op
		else {
			unreachable!()
		};
		// A limit order needs a price; a market order has price 0 and cannot be post-only.
		let well_formed = match kind {
			OrderKind::Limit => price > 0,
			OrderKind::Market => price == 0 && tif != TimeInForce::PostOnly,
		};
		if !well_formed {
			return vec![Event::Rejected];
		}
		// A market order crosses every opposite order.
		let crosses = |o: &ModelOrder| {
			o.side != side
				&& match (kind, side) {
					(OrderKind::Market, _) => true,
					(OrderKind::Limit, Side::Buy) => price >= o.price,
					(OrderKind::Limit, Side::Sell) => price <= o.price,
				}
		};
		if tif == TimeInForce::PostOnly && self.orders.iter().any(crosses) {
			return vec![Event::Rejected];
		}
		let mut events = vec![Event::Accepted(id)];
		let mut remaining = qty;
		let mut fills = 0;
		let mut capped = false;
		while remaining > 0 {
			let best = self
				.orders
				.iter()
				.enumerate()
				.filter(|(_, o)| crosses(o))
				.min_by_key(|(_, o)| {
					let rank = match side {
						Side::Buy => o.price,
						Side::Sell => u64::MAX - o.price,
					};
					(rank, o.id)
				})
				.map(|(i, _)| i);
			let Some(i) = best else { break };
			// Self-trade prevention: an own resting order is cancelled, not filled, and does
			// not count toward the fill limit.
			if self.orders[i].account == account {
				let own = self.orders.remove(i);
				events.push(Event::Cancelled(own.id, own.remaining));
				continue;
			}
			if fills == self.fill_cap {
				capped = true;
				break;
			}
			let maker = &mut self.orders[i];
			let lots = remaining.min(maker.remaining);
			events.push(Event::Fill {
				maker: maker.id,
				taker: id,
				price: maker.price,
				qty: lots,
			});
			maker.remaining -= lots;
			remaining -= lots;
			fills += 1;
			if maker.remaining == 0 {
				self.orders.remove(i);
			}
		}
		if remaining > 0 {
			if kind == OrderKind::Limit && tif != TimeInForce::Ioc && !capped {
				self.orders.push(ModelOrder {
					id,
					account,
					side,
					price,
					remaining,
				});
				events.push(Event::Rested(id, remaining));
			} else {
				events.push(Event::Cancelled(id, remaining));
			}
		}
		events
	}

	fn cancel(&mut self, id: OrderId, account: u8) -> Vec<Event> {
		match self
			.orders
			.iter()
			.position(|o| o.id == id && o.account == account)
		{
			Some(i) => {
				let order = self.orders.remove(i);
				vec![Event::Cancelled(id, order.remaining)]
			}
			None => vec![Event::CancelRejected],
		}
	}
}

fn normalise(outputs: &[Output]) -> Vec<Event> {
	outputs
		.iter()
		.map(|output| match output {
			Output::OrderAccepted { order_id, .. } => Event::Accepted(*order_id),
			Output::OrderRejected { .. } => Event::Rejected,
			Output::Fill(f) => Event::Fill {
				maker: f.maker_order,
				taker: f.taker_order,
				price: f.price_ticks,
				qty: f.qty_lots,
			},
			Output::OrderRested {
				order_id,
				remaining_lots,
			} => Event::Rested(*order_id, *remaining_lots),
			Output::OrderCancelled {
				order_id,
				remaining_lots,
				..
			} => Event::Cancelled(*order_id, *remaining_lots),
			Output::CancelRejected { .. } => Event::CancelRejected,
			other => panic!("unexpected output {other:?}"),
		})
		.collect()
}

fn op() -> impl Strategy<Value = Op> {
	let side = prop_oneof![Just(Side::Buy), Just(Side::Sell)];
	let tif = prop_oneof![
		Just(TimeInForce::Gtc),
		Just(TimeInForce::Ioc),
		Just(TimeInForce::PostOnly)
	];
	// Market orders are mostly IOC with price 0. GTC ones check that a market order never
	// rests; post-only ones and ones with a price check that they are rejected.
	let market_tif = prop_oneof![
		3 => Just(TimeInForce::Ioc),
		1 => Just(TimeInForce::Gtc),
		1 => Just(TimeInForce::PostOnly)
	];
	let market_price = prop_oneof![4 => Just(0u64), 1 => 1u64..=20];
	let limit = (0u8..4, side.clone(), tif, 1u64..=20, 1u64..=10).prop_map(
		|(account, side, tif, price, qty)| Op::Place {
			account,
			side,
			kind: OrderKind::Limit,
			tif,
			price,
			qty,
		},
	);
	let market = (0u8..4, side, market_tif, market_price, 1u64..=10).prop_map(
		|(account, side, tif, price, qty)| Op::Place {
			account,
			side,
			kind: OrderKind::Market,
			tif,
			price,
			qty,
		},
	);
	prop_oneof![
		6 => limit,
		1 => market,
		2 => any::<usize>().prop_map(|pick| Op::Cancel { pick }),
	]
}

proptest! {
	#[test]
	fn fused_matches_the_reference_model(
		// Low, so that orders often reach it: a case has far fewer makers than the default cap.
		fill_cap in 1usize..=4,
		ops in prop::collection::vec(op(), 1..200),
	) {
		let cap = FillCap::new(fill_cap).expect("a valid cap");
		let mut driver = Driver::capped(cap, 0, 0);
		for n in 0..4 {
			driver.apply(Input::Deposited { who: acct(n), asset: BASE, amount: 1 << 100 });
			driver.apply(Input::Deposited { who: acct(n), asset: QUOTE, amount: 1 << 100 });
		}
		let mut model = Model { fill_cap, orders: Vec::new() };
		let mut placed: Vec<(OrderId, u8)> = Vec::new();
		for (nonce, op) in (1u64..).zip(&ops) {
			let id = driver.next_seq();
			let (outputs, expected) = match *op {
				Op::Place { account, side, kind, tif, price, qty } => {
					placed.push((id, account));
					let order = PlaceOrder {
						account: acct(account),
						market: 0,
						side,
						price_ticks: price,
						qty_lots: qty,
						tif,
						kind,
						nonce,
						expiry: u64::MAX,
						signer: Signer::Account,
					};
					(driver.apply(Input::PlaceOrder(order)), model.place(id, account, op))
				}
				Op::Cancel { pick } => {
					if placed.is_empty() {
						continue;
					}
					let (target, account) = placed[pick % placed.len()];
					let cancel = CancelOrder {
						account: acct(account),
						market: 0,
						target: CancelTarget::Id(target),
						signer: Signer::Account,
					};
					(driver.apply(Input::CancelOrder(cancel)), model.cancel(target, account))
				}
			};
			prop_assert_eq!(normalise(&outputs), expected, "op {:?}", op);
			assert_locks_match_orders(&driver.fused);
		}
		let book: Vec<_> = driver
			.fused
			.matcher()
			.open_orders()
			.map(|o| (o.id, o.side, o.price_ticks, o.remaining_lots))
			.collect();
		let mut model_book: Vec<_> = model
			.orders
			.iter()
			.map(|o| (o.id, o.side, o.price, o.remaining))
			.collect();
		model_book.sort_by_key(|o| o.0);
		prop_assert_eq!(book, model_book);
	}
}
