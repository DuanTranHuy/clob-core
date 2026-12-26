//! Opens a market and makes one trade, printing the balances after each step. Run:
//! `cargo run -p clob-ledger-core --example first_trade`.

use clob_engine_core::{
	AccountId, CancelOrder, CancelTarget, FeeInterval, FillCap, OrderKind, Output, PlaceOrder,
	Side, Signer, TimeInForce,
};
use clob_ledger_core::{Fused, Input, Record};
use clob_primitives::{AssetKind, MarketConfig};

const COIN: AssetKind = AssetKind::Asset(1);
const CASH: AssetKind = AssetKind::Native;
const ALICE: AccountId = AccountId([1; 20]);
const BOB: AccountId = AccountId([2; 20]);

fn main() {
	let mut exchange = Fused::new(FillCap::default(), FeeInterval::default(), 20);
	open_market(&mut exchange);

	send(
		&mut exchange,
		Input::Deposited {
			who: ALICE,
			asset: COIN,
			amount: 10,
		},
	);
	send(
		&mut exchange,
		Input::Deposited {
			who: BOB,
			asset: CASH,
			amount: 1_000,
		},
	);
	show(&exchange);

	println!("\nAlice sells 5 at 50");
	send(&mut exchange, order(ALICE, Side::Sell, 5, 50));
	show(&exchange);

	println!("\nBob buys 2, paying up to 52");
	send(&mut exchange, order(BOB, Side::Buy, 2, 52));
	show(&exchange);

	println!("\nAlice cancels the rest");
	send(&mut exchange, cancel(ALICE));
	show(&exchange);
}

/// Gives the input the next number, runs it, and prints any trade.
fn send(exchange: &mut Fused, input: Input) {
	let seq = exchange.ledger().last_seq() + 1;
	let record = Record {
		seq,
		timestamp: seq,
		input,
	};
	for output in exchange.apply(&record).expect("fatal: stop the exchange") {
		if let Output::Fill(fill) = output {
			println!("traded {} coins at {}", fill.qty_lots, fill.price_ticks);
		}
	}
}

/// Prints what Alice and Bob have.
fn show(exchange: &Fused) {
	for (name, account) in [("Alice", ALICE), ("Bob", BOB)] {
		let coins = exchange.ledger().available(&account, COIN);
		let locked = exchange.matcher().held(&account, COIN);
		let cash = exchange.ledger().available(&account, CASH);
		println!("{name}: {coins} coins free, {locked} locked, {cash} cash");
	}
}

/// Lists one market: coins, priced in cash, with no fees.
fn open_market(exchange: &mut Fused) {
	send(
		exchange,
		Input::TreasurySet {
			account: AccountId([9; 20]),
		},
	);
	send(
		exchange,
		Input::FeeAccountSet {
			account: AccountId([8; 20]),
		},
	);
	let config = MarketConfig {
		base: COIN,
		quote: CASH,
		tick_size: 1,
		lot_size: 1,
		maker_fee_bps: 0,
		taker_fee_bps: 0,
		enabled: true,
		band_up_bps: 0,
		band_down_bps: 0,
		max_open_orders: 100,
	};
	send(
		exchange,
		Input::MarketCreated {
			id: 0,
			config,
			initial_price_ticks: 50,
			base_amount: 1,
			quote_amount: 1,
			base_credited: 0,
			quote_credited: 0,
		},
	);
}

/// An order for `quantity` coins at `price` or better.
fn order(account: AccountId, side: Side, quantity: u64, price: u64) -> Input {
	Input::PlaceOrder(PlaceOrder {
		account,
		market: 0,
		side,
		kind: OrderKind::Limit,
		tif: TimeInForce::Gtc,
		price_ticks: price,
		qty_lots: quantity,
		nonce: 1,
		expiry: u64::MAX,
		signer: Signer::Account,
	})
}

/// Cancels the account's order from this example.
fn cancel(account: AccountId) -> Input {
	Input::CancelOrder(CancelOrder {
		account,
		market: 0,
		target: CancelTarget::Nonce(1),
		signer: Signer::Account,
	})
}
