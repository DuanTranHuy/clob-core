use super::*;
use crate::{hash::EMPTY_ROOT, Input, Side};
use clob_primitives::check_shape;
use proptest::prelude::*;

mod window;

const BASE: AssetKind = AssetKind::Asset(1);
const QUOTE: AssetKind = AssetKind::Native;
const LIMITS: BatchLimits = BatchLimits {
	max_deltas: 10_000,
	max_withdrawals: 256,
};

fn acct(n: u8) -> AccountId {
	AccountId([n; 20])
}

/// `taker` buys `lots` lots from `maker` at 50 ticks (100 base units per lot, 500 quote
/// units per lot), each paying a fee of 1.
fn fill(maker: u8, taker: u8, lots: u64) -> Fill {
	Fill {
		market: 0,
		base: BASE,
		quote: QUOTE,
		maker_order: 1,
		taker_order: 2,
		maker: acct(maker),
		taker: acct(taker),
		taker_side: Side::Buy,
		price_ticks: 50,
		qty_lots: lots,
		base_amount: 100 * u128::from(lots),
		quote_amount: 500 * u128::from(lots),
		maker_fee: 1,
		taker_fee: 1,
		fee_account: acct(9),
	}
}

/// A stand-in for the hash of record `seq`: the builder only passes leaves on.
fn leaf(seq: Seq) -> Root {
	leaf_hash(&seq.encode())
}

fn answered(id: u64, paid: u128) -> Output {
	Output::WithdrawAnswered {
		id,
		account: acct(1),
		asset: QUOTE,
		requested: 10,
		paid,
	}
}

fn delta(account: u8, asset: AssetKind, amount: i128) -> Delta<AccountId> {
	Delta {
		account: acct(account),
		asset,
		amount,
	}
}

#[test]
fn builds_nothing_when_nothing_is_pending() {
	let builder = BatchBuilder::new(0, 0, 0);
	assert_eq!(builder.build(LIMITS), Ok(vec![]));
}

/// Fills, withdraw answers, an epoch reset, and a settled prefix, through both entry points.
#[test]
fn observe_leaf_builds_what_observe_built() {
	let steps = [
		vec![Output::Fill(fill(1, 2, 2)), answered(1, 5)],
		vec![],
		vec![Output::EpochReset { epoch: 4 }],
		vec![answered(2, 0), Output::Fill(fill(3, 4, 1))],
		vec![Output::Fill(fill(5, 6, 1)), Output::Fill(fill(7, 8, 1))],
	];
	let mut by_record = BatchBuilder::new(3, 4, 10);
	let mut by_leaf = BatchBuilder::new(3, 4, 10);
	for (seq, outputs) in (11u64..).zip(&steps) {
		let record = Record {
			seq,
			timestamp: 1_000 + seq,
			input: Input::Withdrawn { id: seq },
		};
		let leaf = leaf_hash(&record.encode());
		assert_eq!(by_record.observe(&record, outputs), Ok(()));
		assert_eq!(by_leaf.observe_leaf(seq, leaf, outputs), Ok(()));
		for limits in [LIMITS, SPLIT] {
			let batches = by_leaf.build(limits).unwrap();
			assert_eq!(by_record.build(limits), Ok(batches.clone()));
			// The leaves are what the root commits to.
			if seq == 11 {
				assert_eq!(batches[0].inputs_root, leaf);
			}
		}
	}
	assert_eq!(by_leaf.build(SPLIT).unwrap().len(), 2);
	for builder in [&mut by_record, &mut by_leaf] {
		builder.settled(5, 13).unwrap();
	}
	assert_eq!(by_record.build(LIMITS), by_leaf.build(LIMITS));
	// Both refuse a gap alike.
	let gap = Record {
		seq: 17,
		timestamp: 0,
		input: Input::RunTriggeredStop,
	};
	assert_eq!(
		by_record.observe(&gap, &[]),
		by_leaf.observe_leaf(17, leaf(17), &[])
	);
}

#[test]
fn nets_fills_into_sorted_conserved_deltas() {
	let mut builder = BatchBuilder::new(0, 0, 0);
	builder
		.observe_leaf(1, leaf(1), &[Output::Fill(fill(1, 2, 2))])
		.unwrap();
	builder
		.observe_leaf(2, leaf(2), &[Output::Fill(fill(2, 1, 2))])
		.unwrap();
	let batches = builder.build(LIMITS).unwrap();
	assert_eq!(batches.len(), 1);
	let batch = &batches[0];
	assert_eq!(check_shape(batch), Ok(()));
	// The two trades cancel out except for fees: each account paid 1 base and 1 quote.
	assert_eq!(
		batch.deltas,
		vec![
			delta(1, QUOTE, -1),
			delta(1, BASE, -1),
			delta(2, QUOTE, -1),
			delta(2, BASE, -1),
			delta(9, QUOTE, 2),
			delta(9, BASE, 2),
		]
	);
	assert_eq!((batch.seq_start, batch.seq_end, batch.batch_id), (1, 2, 1));
}

#[test]
fn drops_keys_that_net_to_zero() {
	// Fee-free trades back and forth: accounts 1 and 2 end where they started, and the
	// fee account receives nothing.
	let free = |maker, taker| Fill {
		maker_fee: 0,
		taker_fee: 0,
		..fill(maker, taker, 2)
	};
	let mut builder = BatchBuilder::new(0, 0, 0);
	builder
		.observe_leaf(1, leaf(1), &[Output::Fill(free(1, 2))])
		.unwrap();
	builder
		.observe_leaf(2, leaf(2), &[Output::Fill(free(2, 1))])
		.unwrap();
	builder
		.observe_leaf(3, leaf(3), &[Output::Fill(fill(3, 4, 1))])
		.unwrap();
	let batch = builder.build(LIMITS).unwrap().remove(0);
	assert_eq!(check_shape(&batch), Ok(()));
	assert_eq!(
		batch.deltas,
		vec![
			delta(3, QUOTE, 499),
			delta(3, BASE, -100),
			delta(4, QUOTE, -500),
			delta(4, BASE, 99),
			delta(9, QUOTE, 1),
			delta(9, BASE, 1),
		]
	);
}

#[test]
fn lists_withdraw_answers_in_order_and_commits_to_inputs_and_fills() {
	let mut builder = BatchBuilder::new(3, 4, 10);
	let fills = [fill(1, 2, 1), fill(3, 2, 1)];
	builder
		.observe_leaf(
			11,
			leaf(11),
			&[answered(7, 5), Output::Fill(fills[0].clone())],
		)
		.unwrap();
	builder
		.observe_leaf(
			12,
			leaf(12),
			&[answered(8, 0), Output::Fill(fills[1].clone())],
		)
		.unwrap();
	let batch = builder.build(LIMITS).unwrap().remove(0);
	assert_eq!(
		(batch.epoch, batch.batch_id, batch.seq_start, batch.seq_end),
		(3, 5, 11, 12)
	);
	assert_eq!(
		batch.withdrawals,
		vec![
			WithdrawAnswer { id: 7, paid: 5 },
			WithdrawAnswer { id: 8, paid: 0 }
		]
	);
	let leaves = [leaf(11), leaf(12)];
	assert_eq!(batch.inputs_root, merkle_root(&leaves));
	assert_eq!(batch.fills_root, root_of(&fills));
}

#[test]
fn a_batch_without_fills_has_the_empty_fills_root() {
	let mut builder = BatchBuilder::new(0, 0, 0);
	builder.observe_leaf(1, leaf(1), &[]).unwrap();
	let batch = builder.build(LIMITS).unwrap().remove(0);
	assert!(batch.deltas.is_empty());
	assert_eq!(batch.fills_root, EMPTY_ROOT);
	assert_eq!(batch.inputs_root, leaf(1));
}

#[test]
fn keeps_records_until_the_chain_settles_them() {
	let mut builder = BatchBuilder::new(0, 0, 0);
	builder.observe_leaf(1, leaf(1), &[]).unwrap();
	let first = builder.build(LIMITS).unwrap().remove(0);
	// Building again before the chain settles gives the same batch.
	assert_eq!(builder.build(LIMITS).unwrap(), vec![first.clone()]);
	assert_eq!(builder.pending(), 1);
	builder.settled(first.batch_id, first.seq_end).unwrap();
	assert_eq!(builder.pending(), 0);
	builder.observe_leaf(2, leaf(2), &[]).unwrap();
	builder.observe_leaf(3, leaf(3), &[]).unwrap();
	let second = builder.build(LIMITS).unwrap().remove(0);
	assert_eq!(second.batch_id, first.batch_id + 1);
	assert_eq!(second.seq_start, first.seq_end + 1);
	assert_eq!(second.seq_end, 3);
	// The chain can settle part of what was observed: a batch built earlier ended at 2.
	builder.settled(second.batch_id, 2).unwrap();
	assert_eq!(builder.pending(), 1);
	let third = builder.build(LIMITS).unwrap().remove(0);
	assert_eq!((third.batch_id, third.seq_start, third.seq_end), (3, 3, 3));
}

#[test]
fn settled_rejects_a_seq_outside_the_observed_range() {
	let mut builder = BatchBuilder::new(0, 4, 10);
	builder.observe_leaf(11, leaf(11), &[]).unwrap();
	builder.observe_leaf(12, leaf(12), &[]).unwrap();
	for last_seq in [9, 13] {
		assert_eq!(
			builder.settled(5, last_seq),
			Err(BatchError::SettledOutOfRange {
				last_seq,
				base: 10,
				observed: 12
			})
		);
	}
	assert_eq!(builder.pending(), 2);
}

#[test]
fn a_seq_gap_is_refused_and_changes_nothing() {
	let mut builder = BatchBuilder::new(0, 0, 5);
	builder
		.observe_leaf(6, leaf(6), &[Output::Fill(fill(1, 2, 1))])
		.unwrap();
	let before = builder.build(LIMITS).unwrap();
	for got in [6, 8] {
		assert_eq!(
			builder.observe_leaf(got, leaf(got), &[Output::EpochReset { epoch: 1 }]),
			Err(BatchError::SeqGap { expected: 7, got })
		);
	}
	assert_eq!(builder.pending(), 1);
	assert_eq!(builder.build(LIMITS), Ok(before));
}

#[test]
fn splits_on_max_deltas() {
	let mut builder = BatchBuilder::new(0, 0, 0);
	// Each fill touches 6 keys; the fee account's two keys are shared.
	for (seq, (maker, taker)) in (1u64..).zip([(1, 2), (3, 4), (5, 6)]) {
		builder
			.observe_leaf(seq, leaf(seq), &[Output::Fill(fill(maker, taker, 1))])
			.unwrap();
	}
	let limits = BatchLimits {
		max_deltas: 10,
		..LIMITS
	};
	let batches = builder.build(limits).unwrap();
	assert_eq!(batches.len(), 2);
	assert_eq!((batches[0].seq_start, batches[0].seq_end), (1, 2));
	assert_eq!((batches[1].seq_start, batches[1].seq_end), (3, 3));
	assert_eq!((batches[0].batch_id, batches[1].batch_id), (1, 2));
	for batch in &batches {
		assert_eq!(check_shape(batch), Ok(()));
		assert!(batch.deltas.len() <= limits.max_deltas);
	}
}

#[test]
fn splits_on_max_withdrawals() {
	let mut builder = BatchBuilder::new(0, 0, 0);
	for seq in 1..=5 {
		builder
			.observe_leaf(seq, leaf(seq), &[answered(seq, 1)])
			.unwrap();
	}
	let limits = BatchLimits {
		max_withdrawals: 2,
		..LIMITS
	};
	let sizes: Vec<_> = builder
		.build(limits)
		.unwrap()
		.iter()
		.map(|b| b.withdrawals.len())
		.collect();
	assert_eq!(sizes, vec![2, 2, 1]);
}

#[test]
fn fails_without_changes_when_one_record_is_too_large() {
	let mut builder = BatchBuilder::new(0, 0, 0);
	builder
		.observe_leaf(1, leaf(1), &[Output::Fill(fill(1, 2, 1))])
		.unwrap();
	let tiny = BatchLimits {
		max_deltas: 5,
		..LIMITS
	};
	assert_eq!(builder.build(tiny), Err(BatchError::RecordTooLarge(1)));
	assert_eq!(builder.pending(), 1);
	assert_eq!(builder.build(LIMITS).unwrap().len(), 1);
}

#[test]
fn epoch_reset_drops_unsettled_effects_but_keeps_the_range() {
	let mut builder = BatchBuilder::new(0, 0, 0);
	builder
		.observe_leaf(1, leaf(1), &[Output::Fill(fill(1, 2, 1)), answered(1, 3)])
		.unwrap();
	builder
		.observe_leaf(2, leaf(2), &[Output::EpochReset { epoch: 1 }])
		.unwrap();
	builder
		.observe_leaf(3, leaf(3), &[Output::Fill(fill(3, 4, 1))])
		.unwrap();
	let batch = builder.build(LIMITS).unwrap().remove(0);
	assert_eq!((batch.epoch, batch.seq_start, batch.seq_end), (1, 1, 3));
	assert!(batch.withdrawals.is_empty());
	assert!(batch.deltas.iter().all(|d| d.account != acct(1)));
	assert_eq!(batch.fills_root, root_of(&[fill(3, 4, 1)]));
}

#[test]
fn an_epoch_reset_rebuilds_an_unsettled_batch_in_the_new_epoch() {
	let mut builder = BatchBuilder::new(0, 0, 0);
	builder
		.observe_leaf(1, leaf(1), &[Output::Fill(fill(1, 2, 1)), answered(1, 3)])
		.unwrap();
	// Built, then frozen before the chain settled it.
	let stale = builder.build(LIMITS).unwrap().remove(0);
	assert_eq!((stale.epoch, stale.seq_start, stale.seq_end), (0, 1, 1));
	builder
		.observe_leaf(2, leaf(2), &[Output::EpochReset { epoch: 1 }])
		.unwrap();
	let batch = builder.build(LIMITS).unwrap().remove(0);
	assert_eq!(
		(batch.epoch, batch.batch_id, batch.seq_start, batch.seq_end),
		(1, 1, 1, 2)
	);
	assert!(batch.deltas.is_empty() && batch.withdrawals.is_empty());
	assert_eq!(batch.fills_root, EMPTY_ROOT);
	assert_eq!(check_shape(&batch), Ok(()));
}

/// What one record emitted: its fills as `(maker, taker, lots)`, its withdraw answer
/// count, and whether it reset the epoch.
#[derive(Clone, Debug)]
struct Spec {
	fills: Vec<(u8, u8, u64)>,
	answers: usize,
	reset: bool,
}

/// A builder resumed after `(last_batch_id, last_seq)` that observed one record per spec.
/// Withdraw ids are unique across the run, and each reset moves to the next epoch.
fn builder_from(last_batch_id: BatchId, last_seq: Seq, specs: &[Spec]) -> BatchBuilder {
	let mut builder = BatchBuilder::new(0, last_batch_id, last_seq);
	let mut epoch = 0;
	for (seq, spec) in (last_seq + 1..).zip(specs) {
		let mut outputs: Vec<Output> = spec
			.fills
			.iter()
			.map(|&(maker, taker, lots)| Output::Fill(fill(maker, taker, lots)))
			.collect();
		outputs.extend((0..spec.answers).map(|j| answered(seq * 4 + j as u64, 1)));
		if spec.reset {
			epoch += 1;
			outputs.push(Output::EpochReset { epoch });
		}
		builder.observe_leaf(seq, leaf(seq), &outputs).unwrap();
	}
	builder
}

/// Six records with fills, withdraw answers, and enough keys to need several batches
/// under `max_deltas: 10`.
fn mixed_specs() -> Vec<Spec> {
	[(1, 2), (3, 4), (5, 6), (1, 3), (2, 4), (5, 1)]
		.into_iter()
		.enumerate()
		.map(|(i, (maker, taker))| Spec {
			fills: vec![(maker, taker, 1 + i as u64)],
			answers: i % 2,
			reset: false,
		})
		.collect()
}

const SPLIT: BatchLimits = BatchLimits {
	max_deltas: 10,
	max_withdrawals: 256,
};

#[test]
fn build_from_base_equals_build() {
	let builder = builder_from(4, 10, &mixed_specs());
	assert_eq!(builder.next_seq(), 11);
	for limits in [LIMITS, SPLIT] {
		let built = builder.build(limits).unwrap();
		assert!(!built.is_empty());
		assert_eq!(builder.build_from(5, 11, limits), Ok(built));
	}
	let empty = BatchBuilder::new(0, 4, 10);
	assert_eq!(empty.build_from(5, 11, LIMITS), empty.build(LIMITS));
}

#[test]
fn build_from_mid_range_equals_settled_builder() {
	let specs = mixed_specs();
	let a = builder_from(4, 10, &specs);
	for (k, s) in (4u64..).zip(10u64..=16) {
		let mut b = builder_from(4, 10, &specs);
		b.settled(k, s).unwrap();
		assert_eq!(b.next_seq(), s + 1);
		for limits in [LIMITS, SPLIT] {
			let expected = b.build(limits).unwrap();
			assert_eq!(a.build_from(k + 1, s + 1, limits), Ok(expected), "s = {s}");
		}
	}
	// Building from a later start changes nothing: the full range still builds.
	assert_eq!(a.pending(), specs.len());
	assert_eq!(a.build_from(5, 11, LIMITS), a.build(LIMITS));
}

#[test]
fn build_from_at_end_is_empty() {
	let builder = builder_from(4, 10, &mixed_specs());
	assert_eq!(builder.build_from(11, 17, LIMITS), Ok(vec![]));
	let empty = BatchBuilder::new(0, 4, 10);
	assert_eq!(empty.build_from(5, 11, LIMITS), Ok(vec![]));
}

#[test]
fn build_from_below_first_is_start_settled() {
	let mut builder = builder_from(4, 10, &mixed_specs());
	assert_eq!(
		builder.build_from(5, 10, LIMITS),
		Err(BatchError::StartSettled {
			seq_start: 10,
			first: 11
		})
	);
	// After the chain finalizes through 13, a best-block view still at 12 is stale.
	builder.settled(6, 13).unwrap();
	assert_eq!(
		builder.build_from(6, 13, LIMITS),
		Err(BatchError::StartSettled {
			seq_start: 13,
			first: 14
		})
	);
	assert!(builder.build_from(7, 14, LIMITS).is_ok());
}

#[test]
fn build_from_beyond_observed_is_start_beyond_journal() {
	let builder = builder_from(4, 10, &mixed_specs());
	for seq_start in [18, 100] {
		assert_eq!(
			builder.build_from(12, seq_start, LIMITS),
			Err(BatchError::StartBeyondJournal {
				seq_start,
				next: 17
			})
		);
	}
	let empty = BatchBuilder::new(0, 4, 10);
	assert_eq!(
		empty.build_from(5, 12, LIMITS),
		Err(BatchError::StartBeyondJournal {
			seq_start: 12,
			next: 11
		})
	);
}

#[test]
fn build_from_keeps_epoch_reset_rule() {
	let mut builder = BatchBuilder::new(0, 0, 0);
	builder
		.observe_leaf(1, leaf(1), &[Output::Fill(fill(1, 2, 1)), answered(1, 3)])
		.unwrap();
	builder
		.observe_leaf(2, leaf(2), &[Output::Fill(fill(3, 4, 1)), answered(2, 3)])
		.unwrap();
	builder
		.observe_leaf(3, leaf(3), &[Output::EpochReset { epoch: 1 }])
		.unwrap();
	builder
		.observe_leaf(4, leaf(4), &[Output::Fill(fill(5, 6, 1))])
		.unwrap();
	let batch = builder.build_from(1, 2, LIMITS).unwrap().remove(0);
	assert_eq!(
		(batch.epoch, batch.batch_id, batch.seq_start, batch.seq_end),
		(1, 1, 2, 4)
	);
	// Record 2 came before the reset, so only record 4's fill settles.
	assert!(batch.withdrawals.is_empty());
	assert_eq!(batch.fills_root, root_of(&[fill(5, 6, 1)]));
	assert!(batch
		.deltas
		.iter()
		.all(|d| [acct(5), acct(6), acct(9)].contains(&d.account)));
	assert_eq!(check_shape(&batch), Ok(()));
}

fn spec() -> impl Strategy<Value = Spec> {
	(
		prop::collection::vec((1u8..7, 1u8..7, 1u64..5), 0..=2),
		0usize..=2,
		prop::bool::weighted(0.1),
	)
		.prop_map(|(fills, answers, reset)| Spec {
			fills,
			answers,
			reset,
		})
}

proptest! {
	#[test]
	fn build_from_batches_pass_check_shape(
		specs in prop::collection::vec(spec(), 0..40),
		last_batch_id in 0u64..50,
		last_seq in 0u64..100,
		start in any::<prop::sample::Index>(),
		next_batch_id in 1u64..1_000,
		max_deltas in 12usize..=30,
		max_withdrawals in 2usize..=6,
	) {
		let limits = BatchLimits { max_deltas, max_withdrawals };
		let builder = builder_from(last_batch_id, last_seq, &specs);
		let first = builder.next_seq();
		let next = first + specs.len() as u64;
		let seq_start = first + start.index(specs.len() + 1) as u64;
		let batches = builder.build_from(next_batch_id, seq_start, limits).unwrap();
		prop_assert_eq!(batches.is_empty(), seq_start == next);
		let mut expected_start = seq_start;
		for (batch, batch_id) in batches.iter().zip(next_batch_id..) {
			prop_assert_eq!(check_shape(batch), Ok(()));
			prop_assert!(batch.deltas.len() <= limits.max_deltas);
			prop_assert!(batch.withdrawals.len() <= limits.max_withdrawals);
			prop_assert_eq!(batch.batch_id, batch_id);
			prop_assert_eq!(batch.seq_start, expected_start);
			expected_start = batch.seq_end + 1;
		}
		prop_assert_eq!(expected_start, next);
		// The same batches as a builder the chain settled up to `seq_start - 1`.
		let mut settled = builder_from(last_batch_id, last_seq, &specs);
		settled.settled(next_batch_id - 1, seq_start - 1).unwrap();
		prop_assert_eq!(settled.build(limits), Ok(batches));
	}
}
