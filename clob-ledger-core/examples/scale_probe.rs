//! Scale probe: throughput, allocations, and memory of a fused exchange on books of several sizes.
//! Not a benchmark claim; a quick way to see where the time and the bytes go. Run:
//! `cargo run --release -p clob-ledger-core --example scale_probe`.

use clob_engine_core::{
	AccountId, CancelOrder, CancelTarget, FeeInterval, FillCap, OrderKind, Output, PlaceOrder,
	Side, Signer, TimeInForce,
};
use clob_ledger_core::{encode_fused_snapshot, Fused, Input, Record};
use clob_primitives::{AssetKind, MarketConfig};
use std::{
	alloc::{GlobalAlloc, Layout, System},
	hint::black_box,
	sync::atomic::{AtomicU64, Ordering},
	time::Instant,
};

/// Counts every allocation, so a scenario reports allocations and live bytes per order.
struct Counting;

static ALLOCS: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicU64 = AtomicU64::new(0);

// SAFETY: every call goes straight to `System`; the counters are only read for the report.
unsafe impl GlobalAlloc for Counting {
	unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
		ALLOCS.fetch_add(1, Ordering::Relaxed);
		LIVE.fetch_add(layout.size() as u64, Ordering::Relaxed);
		// SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract for `layout`.
		unsafe { System.alloc(layout) }
	}

	unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
		LIVE.fetch_sub(layout.size() as u64, Ordering::Relaxed);
		// SAFETY: `ptr` came from `alloc` above with this `layout`.
		unsafe { System.dealloc(ptr, layout) }
	}
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn account(n: u32) -> AccountId {
	let mut bytes = [0u8; 20];
	bytes[..4].copy_from_slice(&n.to_be_bytes());
	bytes[19] = 1;
	AccountId(bytes)
}

struct Scenario {
	name: &'static str,
	accounts: u32,
	orders: u64,
	/// Half-width of the price range around the mid, in ticks.
	spread: u64,
	/// Out of 100 actions, how many cancel an earlier order of the same account.
	cancel_pct: u64,
}

fn setup(accounts: u32) -> (Fused, u64) {
	let mut exchange = Fused::new(FillCap::default(), FeeInterval::default(), 20);
	let config = MarketConfig {
		band_up_bps: 0,
		band_down_bps: 0,
		max_open_orders: u32::MAX,
		base: AssetKind::Asset(1),
		quote: AssetKind::Native,
		tick_size: 10,
		lot_size: 100,
		maker_fee_bps: 10,
		taker_fee_bps: 20,
		enabled: true,
	};
	let mut inputs = vec![
		Input::TreasurySet {
			account: AccountId([200; 20]),
		},
		Input::FeeAccountSet {
			account: AccountId([201; 20]),
		},
		Input::MarketCreated {
			id: 0,
			config,
			initial_price_ticks: 100_000,
			base_amount: 1,
			quote_amount: 1,
			base_credited: 0,
			quote_credited: 0,
		},
	];
	for n in 0..accounts {
		for asset in [config.base, config.quote] {
			inputs.push(Input::Deposited {
				who: account(n),
				asset,
				amount: 1 << 100,
			});
		}
	}
	let mut seq = 0;
	for input in inputs {
		seq += 1;
		exchange
			.apply(&Record {
				seq,
				timestamp: seq,
				input,
			})
			.expect("setup applies");
	}
	(exchange, seq)
}

fn run(scenario: &Scenario) {
	let (mut exchange, first) = setup(scenario.accounts);
	let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
	let mut next = || {
		x ^= x << 13;
		x ^= x >> 7;
		x ^= x << 17;
		x
	};
	let records: Vec<Record> = (0..scenario.orders)
		.map(|i| {
			let r = next();
			let who = account((r % u64::from(scenario.accounts)) as u32);
			let seq = first + 1 + i;
			let input = if (r >> 40) % 100 < scenario.cancel_pct && i > 0 {
				Input::CancelOrder(CancelOrder {
					account: who,
					market: 0,
					target: CancelTarget::Nonce((r >> 20) % i),
					signer: Signer::Account,
				})
			} else {
				Input::PlaceOrder(PlaceOrder {
					account: who,
					market: 0,
					side: if (r >> 8) & 1 == 0 {
						Side::Buy
					} else {
						Side::Sell
					},
					price_ticks: 100_000 - scenario.spread + (r >> 16) % (2 * scenario.spread + 1),
					qty_lots: 1 + (r >> 32) % 10,
					tif: TimeInForce::Gtc,
					kind: OrderKind::Limit,
					nonce: i,
					expiry: u64::MAX,
					signer: Signer::Account,
				})
			};
			Record {
				seq,
				timestamp: seq,
				input,
			}
		})
		.collect();

	let live_before = LIVE.load(Ordering::Relaxed);
	let allocs_before = ALLOCS.load(Ordering::Relaxed);
	let mut fills = 0u64;
	let mut worst_ns = 0u128;
	let started = Instant::now();
	for (i, record) in records.iter().enumerate() {
		// Timing every record would cost more than the record; sample one in 64.
		let t = (i % 64 == 0).then(Instant::now);
		let outputs = exchange.apply(record).expect("record applies");
		if let Some(t) = t {
			worst_ns = worst_ns.max(t.elapsed().as_nanos());
		}
		fills += outputs
			.iter()
			.filter(|o| matches!(o, Output::Fill(_)))
			.count() as u64;
		black_box(outputs);
	}
	let elapsed = started.elapsed();
	let allocs = ALLOCS.load(Ordering::Relaxed) - allocs_before;
	let live = LIVE.load(Ordering::Relaxed).saturating_sub(live_before);
	let resting = exchange.matcher().open_orders().count() as u64;

	let t = Instant::now();
	let snapshot = encode_fused_snapshot(&exchange).expect("no record failed");
	let snapshot_ms = t.elapsed().as_millis();
	let t = Instant::now();
	let copy = black_box(exchange.clone());
	let clone_ms = t.elapsed().as_millis();
	drop(copy);

	// The first bytes of the state hash: two builds that print the same one matched the same.
	let state: String = exchange
		.state_hash()
		.iter()
		.take(8)
		.map(|byte| format!("{byte:02x}"))
		.collect();
	println!(
		"{:<28} {:>9.0} rec/s  {:>5.0} ns/rec  worst(sampled) {:>7} ns  fills {:>8}  resting {:>8}  \
		 allocs/rec {:.2}  live {:>5} MiB ({} B/resting)  snapshot {} MiB in {} ms  clone {} ms  \
		 state {}",
		scenario.name,
		scenario.orders as f64 / elapsed.as_secs_f64(),
		elapsed.as_nanos() as f64 / scenario.orders as f64,
		worst_ns,
		fills,
		resting,
		allocs as f64 / scenario.orders as f64,
		live >> 20,
		live.checked_div(resting).unwrap_or(0),
		snapshot.len() >> 20,
		snapshot_ms,
		clone_ms,
		state,
	);
}

fn main() {
	let scenarios = [
		Scenario {
			name: "bench-like 100 acct tight",
			accounts: 100,
			orders: 1_000_000,
			spread: 10,
			cancel_pct: 0,
		},
		Scenario {
			name: "10k acct tight",
			accounts: 10_000,
			orders: 2_000_000,
			spread: 10,
			cancel_pct: 0,
		},
		Scenario {
			name: "100k acct wide",
			accounts: 100_000,
			orders: 2_000_000,
			spread: 5_000,
			cancel_pct: 0,
		},
		Scenario {
			name: "100k acct wide 40% cancel",
			accounts: 100_000,
			orders: 2_000_000,
			spread: 5_000,
			cancel_pct: 40,
		},
		Scenario {
			name: "1M acct wide 40% cancel",
			accounts: 1_000_000,
			orders: 4_000_000,
			spread: 5_000,
			cancel_pct: 40,
		},
	];
	// An argument picks one scenario by its position; none runs them all.
	let only: Option<usize> = std::env::args().nth(1).and_then(|arg| arg.parse().ok());
	for (i, scenario) in scenarios.iter().enumerate() {
		if only.is_none_or(|only| only == i) {
			run(scenario);
		}
	}
}
