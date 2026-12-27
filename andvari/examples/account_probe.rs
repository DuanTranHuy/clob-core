//! What one account costs a fused exchange: live bytes per account, the slowest record while
//! accounts come, trade, and leave, and the time to hash the state, to write a snapshot, and to
//! read it back. Addresses are hashes, so the accounts come in no order. Not a benchmark claim.
//! Run: `cargo run --release -p andvari --example account_probe -- [accounts] [rounds]`.
//!
//! A machine that does something else for a moment makes any record slow. So with more than one
//! round the same records run again, and the time of a record is its fastest one: a pause that
//! comes back every time at the same record is the exchange's own. One that does not may be the
//! system's allocator giving memory back, all of it in the one `free` that sets it off.

use andvari::{decode_fused_snapshot, encode_fused_snapshot, Fused, Input, Record};
use clob_engine_core::{
	hash::keccak256, AccountId, CancelOrder, CancelTarget, FeeInterval, FillCap, OrderKind,
	PlaceOrder, Side, Signer, TimeInForce,
};
use clob_primitives::{AssetKind, MarketConfig};
use std::{
	alloc::{GlobalAlloc, Layout, System},
	hint::black_box,
	sync::atomic::{AtomicU64, Ordering::Relaxed},
	time::Instant,
};

/// Adds up the requested sizes of the allocations that are live, and keeps the highest sum.
struct Counting;

static ALLOCS: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);

fn grown(bytes: usize) {
	ALLOCS.fetch_add(1, Relaxed);
	let live = LIVE.fetch_add(bytes as u64, Relaxed) + bytes as u64;
	PEAK.fetch_max(live, Relaxed);
}

// SAFETY: every call goes straight to `System`; the counters are only read for the report.
unsafe impl GlobalAlloc for Counting {
	unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
		grown(layout.size());
		// SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract for `layout`.
		unsafe { System.alloc(layout) }
	}

	unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
		LIVE.fetch_sub(layout.size() as u64, Relaxed);
		// SAFETY: `ptr` came from `System` with this `layout`.
		unsafe { System.dealloc(ptr, layout) }
	}

	unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
		LIVE.fetch_sub(layout.size() as u64, Relaxed);
		grown(size);
		// SAFETY: `ptr` came from `System` with this `layout`, and the caller upholds the rest.
		unsafe { System.realloc(ptr, layout, size) }
	}
}

#[global_allocator]
static GLOBAL: Counting = Counting;

const BASE: AssetKind = AssetKind::Asset(1);
const QUOTE: AssetKind = AssetKind::Native;
/// What each account deposits, which is what its order locks.
const AMOUNT: u128 = 1_000;

fn account(n: u32) -> AccountId {
	let mut bytes = [0u8; 20];
	bytes.copy_from_slice(&keccak256(&n.to_be_bytes())[..20]);
	AccountId(bytes)
}

fn deposit(n: u32) -> Vec<Input> {
	vec![Input::Deposited {
		who: account(n),
		asset: QUOTE,
		amount: AMOUNT,
	}]
}

fn withdraw(n: u32) -> Vec<Input> {
	let id = n.into();
	let request = Input::WithdrawRequested {
		id,
		who: account(n),
		asset: QUOTE,
		amount: AMOUNT,
	};
	vec![request, Input::Withdrawn { id }]
}

fn order(n: u32) -> Vec<Input> {
	vec![Input::PlaceOrder(PlaceOrder {
		account: account(n),
		market: 0,
		side: Side::Buy,
		price_ticks: 1,
		qty_lots: 100,
		tif: TimeInForce::Gtc,
		kind: OrderKind::Limit,
		nonce: 1,
		expiry: u64::MAX,
		signer: Signer::Account,
	})]
}

fn leave(n: u32) -> Vec<Input> {
	let cancel = Input::CancelOrder(CancelOrder {
		account: account(n),
		market: 0,
		target: CancelTarget::Nonce(1),
		signer: Signer::Account,
	});
	[vec![cancel], withdraw(n)].concat()
}

fn listing() -> [Input; 3] {
	let treasury = account(u32::MAX);
	[
		Input::TreasurySet { account: treasury },
		Input::FeeAccountSet { account: treasury },
		Input::MarketCreated {
			id: 0,
			config: MarketConfig {
				band_up_bps: 0,
				band_down_bps: 0,
				max_open_orders: u32::MAX,
				base: BASE,
				quote: QUOTE,
				tick_size: 10,
				lot_size: 100,
				maker_fee_bps: 10,
				taker_fee_bps: 20,
				enabled: true,
			},
			initial_price_ticks: 100,
			base_amount: 1,
			quote_amount: 1,
			base_credited: 0,
			quote_credited: 0,
		},
	]
}

/// Every account does what `inputs` says, one account after the other.
struct Phase {
	name: &'static str,
	inputs: fn(u32) -> Vec<Input>,
	/// Records per account.
	each: usize,
	/// Whether to encode the state after it.
	encode: bool,
}

const PHASES: [Phase; 5] = [
	Phase {
		name: "deposit",
		inputs: deposit,
		each: 1,
		encode: true,
	},
	Phase {
		name: "withdraw all",
		inputs: withdraw,
		each: 2,
		encode: false,
	},
	Phase {
		name: "deposit again",
		inputs: deposit,
		each: 1,
		encode: false,
	},
	Phase {
		name: "rest one order",
		inputs: order,
		each: 1,
		encode: true,
	},
	Phase {
		name: "cancel, withdraw all",
		inputs: leave,
		each: 3,
		encode: false,
	},
];

struct Run {
	exchange: Fused,
	seq: u64,
	accounts: u32,
	/// What was live before the first account came.
	empty: u64,
}

impl Run {
	/// Applies the next record and says how many ns it took.
	fn apply(&mut self, input: Input) -> u32 {
		self.seq += 1;
		let record = Record {
			seq: self.seq,
			timestamp: self.seq,
			input,
		};
		let started = Instant::now();
		black_box(self.exchange.apply(&record).expect("record applies"));
		u32::try_from(started.elapsed().as_nanos()).unwrap_or(u32::MAX)
	}

	/// Runs `phase` and lowers `fastest`, the best time of each of its records so far.
	fn phase(&mut self, phase: &Phase, fastest: &mut [u32]) {
		let allocs = ALLOCS.load(Relaxed);
		let mut worst = 0;
		let mut sum = 0u64;
		let mut times = fastest.iter_mut();
		for n in 0..self.accounts {
			for input in (phase.inputs)(n) {
				let took = self.apply(input);
				worst = worst.max(took);
				sum += u64::from(took);
				let best = times.next().expect("a place for every record");
				*best = took.min(*best);
			}
		}
		let accounts = u64::from(self.accounts);
		let allocs = ALLOCS.load(Relaxed) - allocs;
		println!(
			"{:<21} {:>5} ns/record  worst {:>6} us  live {:>4} B/account  {:>5.2} allocs/account",
			phase.name,
			sum / fastest.len() as u64,
			worst / 1_000,
			LIVE.load(Relaxed).saturating_sub(self.empty) / accounts,
			allocs as f64 / accounts as f64,
		);
	}

	fn encode(&self) {
		let started = Instant::now();
		let hash = self.exchange.state_hash();
		let hash_ms = started.elapsed().as_millis();
		let started = Instant::now();
		let bytes = encode_fused_snapshot(&self.exchange).expect("no record failed");
		let encode_ms = started.elapsed().as_millis();
		let live = LIVE.load(Relaxed);
		PEAK.store(live, Relaxed);
		let started = Instant::now();
		let (cap, interval) = (FillCap::default(), FeeInterval::default());
		let copy = decode_fused_snapshot(&bytes, self.seq, cap, interval, 20).expect("it decodes");
		let decode_ms = started.elapsed().as_millis();
		println!(
			"  state_hash {hash_ms} ms  snapshot {encode_ms} ms, {} MiB  decode {decode_ms} ms, at \
			 most {} MiB more  state {:02x}{:02x}{:02x}{:02x}",
			bytes.len() >> 20,
			PEAK.load(Relaxed).saturating_sub(live) >> 20,
			hash[0],
			hash[1],
			hash[2],
			hash[3],
		);
		assert!(copy == self.exchange, "it reads back as another state");
	}
}

fn main() {
	let mut args = std::env::args().skip(1);
	let mut number = |default: u32| {
		args.next()
			.and_then(|arg| arg.parse().ok())
			.unwrap_or(default)
	};
	let accounts = number(1_000_000).max(1);
	let rounds = number(1);
	let mut fastest = PHASES.map(|phase| vec![u32::MAX; phase.each * accounts as usize]);
	for _ in 0..rounds {
		let mut run = Run {
			exchange: Fused::new(FillCap::default(), FeeInterval::default(), 20),
			seq: 0,
			accounts,
			empty: 0,
		};
		for input in listing() {
			run.apply(input);
		}
		run.empty = LIVE.load(Relaxed);
		for (phase, fastest) in PHASES.iter().zip(&mut fastest) {
			run.phase(phase, fastest);
			if phase.encode {
				run.encode();
			}
		}
	}
	println!("slowest records, each at its fastest of {rounds} rounds:");
	for (phase, fastest) in PHASES.iter().zip(&fastest) {
		let mut slowest: Vec<_> = fastest
			.iter()
			.enumerate()
			.map(|(at, ns)| (*ns, at))
			.collect();
		slowest.sort_unstable_by(|a, b| b.cmp(a));
		let slowest: Vec<_> = slowest
			.iter()
			.take(4)
			.map(|(ns, at)| {
				let (n, step) = (at / phase.each, at % phase.each);
				format!(
					"{:.1} us (step {step} of account {n})",
					f64::from(*ns) / 1e3
				)
			})
			.collect();
		println!("{:<21} {}", phase.name, slowest.join(", "));
	}
}
