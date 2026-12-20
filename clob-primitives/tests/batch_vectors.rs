//! Checks `check_shape` and `apply_delta` against the batch vectors that the Solidity vault
//! contract runs too, so both accept the same batches.
//!
//! `vectors/batches.jsonl` is written by hand, one case per line. `vectors/random.jsonl` holds small random batches,
//! most with one or more faults, labelled by this crate: after a change to the rules, rewrite it
//! with `UPDATE_VECTORS=1 cargo test --release -p clob-primitives --test batch_vectors`.

use clob_primitives::{
	apply_delta, check_shape, AssetKind, Batch, BatchShapeError, Delta, WithdrawAnswer,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf};

type Account = [u8; 20];
type Ledger = BTreeMap<(Account, AssetKind), u128>;

fn path(name: &str) -> PathBuf {
	PathBuf::from(env!("CARGO_MANIFEST_DIR"))
		.join("tests/vectors")
		.join(name)
}

fn load(name: &str) -> Vec<Value> {
	let text = std::fs::read_to_string(path(name)).expect("vector file is readable");
	text.lines()
		.map(|line| serde_json::from_str(line).expect("each line is a JSON object"))
		.collect()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
	value[key]
		.as_str()
		.unwrap_or_else(|| panic!("{key} is a string in {value}"))
}

fn number(value: &Value, key: &str) -> u64 {
	value[key]
		.as_u64()
		.unwrap_or_else(|| panic!("{key} is a number in {value}"))
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
	value[key]
		.as_array()
		.unwrap_or_else(|| panic!("{key} is an array in {value}"))
}

fn account(value: &Value) -> Account {
	let hex = text(value, "account")
		.strip_prefix("0x")
		.expect("0x prefix");
	assert_eq!(hex.len(), 40);
	core::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).expect("hex digits"))
}

/// The vault's ids: 0 is the native coin, and registered tokens count from 1.
fn asset(value: &Value) -> AssetKind {
	match number(value, "asset") {
		0 => AssetKind::Native,
		id => AssetKind::Asset(u32::try_from(id).expect("u32 asset id")),
	}
}

fn batch(case: &Value) -> Batch<Account> {
	Batch {
		epoch: 0,
		batch_id: 1,
		seq_start: number(case, "seqStart"),
		seq_end: number(case, "seqEnd"),
		deltas: list(case, "deltas")
			.iter()
			.map(|d| Delta {
				account: account(d),
				asset: asset(d),
				amount: text(d, "amount").parse().expect("i128 amount"),
			})
			.collect(),
		withdrawals: list(case, "withdrawals")
			.iter()
			.map(|w| WithdrawAnswer {
				id: number(w, "id"),
				paid: text(w, "paid").parse().expect("u128 paid"),
			})
			.collect(),
		inputs_root: [0; 32],
		fills_root: [0; 32],
	}
}

fn ledger(case: &Value, key: &str) -> Ledger {
	list(case, key)
		.iter()
		.map(|e| {
			let balance = text(e, "balance").parse().expect("u128 balance");
			((account(e), asset(e)), balance)
		})
		.collect()
}

fn shape_error(error: BatchShapeError) -> &'static str {
	match error {
		BatchShapeError::SeqRange => "SeqRange",
		BatchShapeError::DeltasNotSorted => "DeltasNotSorted",
		BatchShapeError::ZeroDelta => "ZeroDelta",
		BatchShapeError::Overflow => "Overflow",
		BatchShapeError::NotConserved => "NotConserved",
		BatchShapeError::DuplicateWithdrawal => "DuplicateWithdrawal",
	}
}

/// What the pallet's `settle_batch` does with a batch's deltas: the new ledger, or the name
/// of its error.
fn settle(before: &Ledger, batch: &Batch<Account>) -> Result<Ledger, &'static str> {
	check_shape(batch).map_err(shape_error)?;
	batch.deltas.iter().try_fold(before.clone(), |ledger, d| {
		let key = (d.account, d.asset);
		let balance = ledger.get(&key).copied().unwrap_or(0);
		let next = apply_delta(balance, d.amount).ok_or("NegativeBalance")?;
		Ok(ledger.into_iter().chain([(key, next)]).collect())
	})
}

fn check(file: &str) {
	let cases = load(file);
	assert!(!cases.is_empty());
	for case in &cases {
		let expected = match text(case, "error") {
			"" => Ok(ledger(case, "after")),
			error => Err(error),
		};
		let actual = settle(&ledger(case, "ledger"), &batch(case));
		assert_eq!(actual, expected, "{}", case["name"]);
	}
}

#[test]
fn hand_written_vectors_match() {
	check("batches.jsonl");
}

#[test]
fn every_shape_error_has_a_vector() {
	let cases = load("batches.jsonl");
	for error in [
		"SeqRange",
		"DeltasNotSorted",
		"ZeroDelta",
		"Overflow",
		"NotConserved",
		"DuplicateWithdrawal",
		"NegativeBalance",
	] {
		assert!(
			cases.iter().any(|case| text(case, "error") == error),
			"no vector for {error}"
		);
	}
}

/// A linear congruential generator (Knuth's MMIX constants): the vectors must not change with a
/// dependency.
struct Random(u64);

impl Random {
	fn below(&mut self, bound: u64) -> u64 {
		self.0 = self
			.0
			.wrapping_mul(6_364_136_223_846_793_005)
			.wrapping_add(1_442_695_040_888_963_407);
		(self.0 >> 33) % bound
	}

	fn amount(&mut self) -> i128 {
		match self.below(12) {
			0 => 0,
			1 => i128::MAX,
			2 => i128::MIN,
			_ => i128::from(self.below(21)) - 10,
		}
	}
}

const RANDOM_CASES: u64 = 300;

fn random_case(index: u64, random: &mut Random) -> Value {
	// Half of the cases start from a well-formed list of transfers; the rest are pure noise.
	let mut deltas: Vec<(u64, u64, i128)> = if random.below(2) == 0 {
		let mut net = BTreeMap::<(u64, u64), i128>::new();
		for _ in 0..random.below(6) {
			let (from, to) = (random.below(4), random.below(4));
			let (asset, amount) = (random.below(3), i128::from(random.below(10)));
			*net.entry((from, asset)).or_default() -= amount;
			*net.entry((to, asset)).or_default() += amount;
		}
		net.into_iter()
			.filter(|(_, amount)| *amount != 0)
			.map(|((account, asset), amount)| (account, asset, amount))
			.collect()
	} else {
		(0..random.below(5))
			.map(|_| (random.below(4), random.below(3), random.amount()))
			.collect()
	};
	if random.below(4) == 0 {
		deltas.sort_unstable();
	}
	if !deltas.is_empty() && random.below(6) == 0 {
		let at = random.below(deltas.len() as u64) as usize;
		deltas[at].2 = random.amount();
	}
	let account = |n: u64| format!("0x{:02x}{:038x}", n * 85, n + 1);
	let balances: Vec<Value> = (0..4u64)
		.flat_map(|a| (0..3u64).map(move |s| (a, s)))
		.filter_map(|(a, s)| {
			let balance = random.below(40);
			(balance > 0).then(
				|| json!({ "account": account(a), "asset": s, "balance": balance.to_string() }),
			)
		})
		.collect();
	let withdrawals: Vec<Value> = (0..random.below(4))
		.map(|_| json!({ "id": random.below(8), "paid": random.below(5).to_string() }))
		.collect();
	let deltas: Vec<Value> = deltas
		.iter()
		.map(
			|(a, s, amount)| json!({ "account": account(*a), "asset": s, "amount": amount.to_string() }),
		)
		.collect();
	let mut case = json!({
		"name": format!("random {index}"),
		"seqStart": 1,
		"seqEnd": if random.below(20) == 0 { 0 } else { 1 + random.below(3) },
		"ledger": balances,
		"deltas": deltas,
		"withdrawals": withdrawals,
		"error": "",
		"after": [],
	});
	match settle(&ledger(&case, "ledger"), &batch(&case)) {
		Err(error) => case["error"] = json!(error),
		Ok(after) => {
			case["after"] = after
				.iter()
				.map(|((who, kind), balance)| {
					let hex: String = who.iter().map(|b| format!("{b:02x}")).collect();
					let id = match kind {
						AssetKind::Native => 0,
						AssetKind::Asset(id) => *id,
					};
					json!({ "account": format!("0x{hex}"), "asset": id, "balance": balance.to_string() })
				})
				.collect()
		}
	}
	case
}

#[test]
fn random_vectors_match_and_are_current() {
	let mut random = Random(20_261_216);
	let cases: Vec<Value> = (0..RANDOM_CASES)
		.map(|index| random_case(index, &mut random))
		.collect();
	if std::env::var_os("UPDATE_VECTORS").is_some() {
		let text: String = cases.iter().map(|case| format!("{case}\n")).collect();
		std::fs::write(path("random.jsonl"), text).expect("vector file is writable");
	}
	assert_eq!(load("random.jsonl"), cases, "rerun with UPDATE_VECTORS=1");
	check("random.jsonl");
}
