//! `BatchBuilder::window` against `build_from`, its reference: the same batches byte for
//! byte from any start and after any history, and work that follows the batches asked for.

use super::*;

fn observe_spec(builder: &mut BatchBuilder, seq: Seq, spec: &Spec, epoch: &mut Epoch) {
	let mut outputs: Vec<Output> = spec
		.fills
		.iter()
		.map(|&(maker, taker, lots)| Output::Fill(fill(maker, taker, lots)))
		.collect();
	outputs.extend((0..spec.answers).map(|j| answered(seq * 4 + j as u64, 1)));
	if spec.reset {
		*epoch += 1;
		outputs.push(Output::EpochReset { epoch: *epoch });
	}
	builder.observe_leaf(seq, leaf(seq), &outputs).unwrap();
}

/// `window` must answer what `build_from` answers, cut to `max` batches.
fn assert_matches(
	builder: &mut BatchBuilder,
	next_batch_id: BatchId,
	seq_start: Seq,
	limits: BatchLimits,
	max: usize,
) -> Vec<Batch<AccountId>> {
	let reference = builder.build_from(next_batch_id, seq_start, limits);
	let window = builder.window(next_batch_id, seq_start, limits, max);
	match (reference, window) {
		(Ok(all), Ok(window)) => {
			let take = max.min(all.len());
			assert_eq!(window.batches, all[..take], "start {seq_start}, max {max}");
			assert!(window.exact, "small histories are scanned in one call");
			assert_eq!(window.needed, all.len(), "start {seq_start}");
			all
		}
		(Err(expected), Err(got)) => {
			assert_eq!(got, expected);
			Vec::new()
		}
		(reference, window) => panic!("build_from {reference:?}, window {window:?}"),
	}
}

/// Records `first..` with one fill each between a fresh pair of accounts, so every record
/// adds four keys (the fee account's two are shared).
fn spread(builder: &mut BatchBuilder, first: Seq, count: u64) {
	for seq in first..first + count {
		let maker = (seq % 100) as u8 + 10;
		let taker = ((seq / 100) % 100) as u8 + 120;
		builder
			.observe_leaf(seq, leaf(seq), &[Output::Fill(fill(maker, taker, 1))])
			.unwrap();
	}
}

#[test]
fn window_equals_build_from_at_every_start_and_size() {
	let specs = mixed_specs();
	for limits in [LIMITS, SPLIT] {
		for seq_start in 11..=17 {
			for max in 0..=4 {
				// A fresh builder and one that has already answered from the base.
				let mut fresh = builder_from(4, 10, &specs);
				assert_matches(&mut fresh, 7, seq_start, limits, max);
				let mut warm = builder_from(4, 10, &specs);
				assert_matches(&mut warm, 5, 11, limits, 1);
				assert_matches(&mut warm, 7, seq_start, limits, max);
			}
		}
	}
}

#[test]
fn window_keeps_the_start_errors() {
	let mut builder = builder_from(4, 10, &mixed_specs());
	assert_eq!(
		builder.window(5, 10, LIMITS, 1),
		Err(BatchError::StartSettled {
			seq_start: 10,
			first: 11
		})
	);
	assert_eq!(
		builder.window(5, 18, LIMITS, 1),
		Err(BatchError::StartBeyondJournal {
			seq_start: 18,
			next: 17
		})
	);
	assert_eq!(
		builder.window(11, 17, LIMITS, 1),
		Ok(Window {
			batches: Vec::new(),
			needed: 0,
			exact: true
		})
	);
}

#[test]
fn window_reports_a_record_too_large_like_build_from() {
	let mut builder = BatchBuilder::new(0, 0, 0);
	builder.observe_leaf(1, leaf(1), &[]).unwrap();
	builder
		.observe_leaf(2, leaf(2), &[Output::Fill(fill(1, 2, 1))])
		.unwrap();
	let tiny = BatchLimits {
		max_deltas: 5,
		..LIMITS
	};
	assert_eq!(
		builder.build_from(1, 1, tiny),
		Err(BatchError::RecordTooLarge(2))
	);
	assert_eq!(
		builder.window(1, 1, tiny, 1),
		Err(BatchError::RecordTooLarge(2))
	);
	assert_eq!(
		builder.window(1, 1, tiny, 0),
		Err(BatchError::RecordTooLarge(2))
	);
	// Other limits start over: the record fits.
	assert_matches(&mut builder, 1, 1, LIMITS, 1);
}

#[test]
fn a_repeated_window_scans_nothing_and_a_count_assembles_nothing() {
	let limits = BatchLimits {
		max_deltas: 42,
		..LIMITS
	};
	let mut builder = BatchBuilder::new(0, 0, 0);
	spread(&mut builder, 1, 500);
	let all = builder.build_from(1, 1, limits).unwrap();
	assert!(all.len() > 10);
	let first = builder.window(1, 1, limits, 1).unwrap();
	assert_eq!(first.batches, all[..1]);
	assert_eq!((first.needed, first.exact), (all.len(), true));
	let (scanned, assembled) = builder.cuts.work;
	assert_eq!(scanned, 500, "each record is scanned once");
	assert_eq!(assembled, all[0].seq_end - all[0].seq_start + 1);

	// The same block again, as while the batch is in flight: no scan, and no batch for a count.
	let count = builder.window(1, 1, limits, 0).unwrap();
	assert_eq!((count.batches.len(), count.needed), (0, all.len()));
	assert_eq!(builder.cuts.work, (scanned, assembled));

	// New records are scanned as they arrive, each once.
	spread(&mut builder, 501, 20);
	assert_eq!(builder.cuts.work.0, 520);

	// The chain took batch 1: the next start begins a chunk, so nothing is scanned again and
	// only the two batches asked for are assembled.
	let start = all[0].seq_end + 1;
	let next = builder.window(2, start, limits, 2).unwrap();
	let reference = builder.build_from(2, start, limits).unwrap();
	assert_eq!(next.batches, reference[..2]);
	assert_eq!(next.needed, reference.len());
	assert_eq!(builder.cuts.work.0, 520);
	let two = reference[1].seq_end - reference[0].seq_start + 1;
	assert_eq!(builder.cuts.work.1, assembled + two);

	// Finalizing what the chain took drops the records and keeps the cuts.
	builder.settled(1, all[0].seq_end).unwrap();
	assert_eq!(builder.window(2, start, limits, 2).unwrap(), next);
	assert_eq!(builder.cuts.work.0, 520);
}

#[test]
fn a_scan_that_starts_over_catches_up_a_bounded_number_of_records_per_call() {
	let limits = BatchLimits {
		max_deltas: 42,
		..LIMITS
	};
	let total = 3 * CATCH_UP_RECORDS as u64;
	let mut builder = BatchBuilder::new(0, 0, 0);
	spread(&mut builder, 1, total);
	let all = builder.build_from(1, 1, limits).unwrap();
	let mut calls = 0;
	loop {
		calls += 1;
		let before = builder.cuts.work.0;
		let window = builder.window(1, 1, limits, 1).unwrap();
		assert_eq!(window.batches, all[..1]);
		let first = all[0].seq_end - all[0].seq_start + 1;
		assert!(builder.cuts.work.0 - before <= CATCH_UP_RECORDS as u64 + first + 1);
		if window.exact {
			assert_eq!(window.needed, all.len());
			break;
		}
		assert!(window.needed >= 1 && window.needed <= all.len());
		assert!(calls < 10);
	}
	assert!(calls >= 3, "{calls}");
	assert_eq!(builder.cuts.work.0, total);
}

#[test]
fn an_epoch_reset_moves_the_cuts() {
	let limits = SPLIT;
	let mut builder = BatchBuilder::new(0, 0, 0);
	for (seq, (maker, taker)) in (1u64..).zip([(1, 2), (3, 4), (5, 6)]) {
		builder
			.observe_leaf(seq, leaf(seq), &[Output::Fill(fill(maker, taker, 1))])
			.unwrap();
	}
	assert_eq!(assert_matches(&mut builder, 1, 1, limits, 2).len(), 2);
	builder
		.observe_leaf(4, leaf(4), &[Output::EpochReset { epoch: 1 }])
		.unwrap();
	builder
		.observe_leaf(5, leaf(5), &[Output::Fill(fill(1, 2, 1))])
		.unwrap();
	let after = assert_matches(&mut builder, 1, 1, limits, 2);
	assert_eq!(after.len(), 1);
	assert_eq!((after[0].epoch, after[0].seq_end), (1, 5));
}

proptest! {
	#[test]
	fn window_matches_build_from_through_any_history(
		specs in prop::collection::vec(spec(), 1..60),
		steps in prop::collection::vec(
			(0usize..5, any::<prop::sample::Index>(), 0usize..4, 0u8..4),
			1..24,
		),
		max_deltas in 12usize..=30,
		max_withdrawals in 2usize..=6,
	) {
		let limits = BatchLimits { max_deltas, max_withdrawals };
		let mut builder = BatchBuilder::new(0, 4, 10);
		let mut epoch = 0;
		let mut feed = (11u64..).zip(&specs);
		let mut observed = 10u64;
		// The chain's best `LastBatchId` and `LastSeq`, at or ahead of the finalized ones.
		let (mut best_id, mut best_seq) = (4u64, 10u64);
		for (count, pick, max, action) in steps {
			for (seq, spec) in feed.by_ref().take(count) {
				observe_spec(&mut builder, seq, spec, &mut epoch);
				observed = seq;
			}
			let first = builder.next_seq();
			let (next_id, start) = match action {
				// Any start at all: a reorg, or a view from elsewhere.
				0 => (best_id + 1, first + pick.index((observed + 2 - first) as usize) as u64),
				_ => (best_id + 1, best_seq + 1),
			};
			let all = assert_matches(&mut builder, next_id, start, limits, max);
			match action {
				// The best chain takes the first batch, or the first two.
				1 | 2 => {
					if let Some(taken) = all.get(usize::from(action - 1)).or(all.first()) {
						if start == best_seq + 1 {
							best_id = taken.batch_id;
							best_seq = taken.seq_end;
						}
					}
				}
				// Finality catches up with the best chain.
				3 => builder.settled(best_id, best_seq).unwrap(),
				_ => {}
			}
		}
	}
}

/// A measurement, not a check: one best block's build over a large backlog, the old way and
/// the new. Run it by hand:
/// `cargo test --release --manifest-path clob-engine-core/Cargo.toml window_cost -- --ignored --nocapture`
#[test]
#[ignore = "prints timings"]
fn window_cost_over_a_large_backlog() {
	use std::time::Instant;
	for total in [50_000u64, 900_000] {
		let mut builder = BatchBuilder::new(0, 0, 0);
		for seq in 1..=total {
			let mut maker = [0u8; 20];
			maker[..8].copy_from_slice(&seq.to_be_bytes());
			let mut taker = [0xFFu8; 20];
			taker[..8].copy_from_slice(&seq.to_be_bytes());
			let trade = Fill {
				maker: AccountId(maker),
				taker: AccountId(taker),
				..fill(1, 2, 1)
			};
			builder
				.observe_leaf(seq, leaf(seq), &[Output::Fill(trade)])
				.unwrap();
		}
		let started = Instant::now();
		let all = builder.build_from(1, 1, LIMITS).unwrap();
		let old = started.elapsed();
		let mut calls = Vec::new();
		for max in [1, 1, 0, 1] {
			let started = Instant::now();
			let window = builder.window(1, 1, LIMITS, max).unwrap();
			calls.push((max, started.elapsed(), window.exact));
			assert_eq!(window.batches, all[..max]);
		}
		println!(
			"{total} records, {} batches: build_from {old:?}; window calls (max, time, exact) {calls:?}",
			all.len()
		);
	}
}

#[test]
fn window_while_stops_before_the_batch_the_budget_refuses() {
	let limits = BatchLimits {
		max_deltas: 42,
		..LIMITS
	};
	let mut builder = BatchBuilder::new(0, 0, 0);
	spread(&mut builder, 1, 200);
	let all = builder.build_from(1, 1, limits).unwrap();
	assert!(all.len() >= 4);

	// `fits` is asked of each batch in order, with bounds that cover the batch it would
	// assemble, and the first refusal ends the window.
	let mut asked = Vec::new();
	let window = builder
		.window_while(1, 1, limits, 4, |keys, withdrawals| {
			asked.push((keys, withdrawals));
			asked.len() < 3
		})
		.unwrap();
	assert_eq!(window.batches, all[..2]);
	assert_eq!(window.needed, all.len());
	assert_eq!(asked.len(), 3);
	for ((keys, withdrawals), batch) in asked.iter().zip(&all) {
		assert!(*keys >= batch.deltas.len() && *keys <= limits.max_deltas);
		assert_eq!(*withdrawals, batch.withdrawals.len());
	}
	// Only the two batches used were assembled.
	let two = all[1].seq_end - all[0].seq_start + 1;
	assert_eq!(builder.cuts.work.1, two);

	// The first batch goes whatever the budget says.
	let refused = builder.window_while(1, 1, limits, 4, |_, _| false).unwrap();
	assert_eq!(refused.batches, all[..1]);
}

/// With a bound, the batches stop at the bound: they are those of a builder that has seen the
/// records only up to it (the off-host archive holds no later record), whatever came after.
#[test]
fn window_through_a_bound_equals_a_builder_that_stops_there() {
	let specs = mixed_specs();
	let full = builder_from(4, 10, &specs);
	let last = full.next_seq() + specs.len() as u64 - 1;
	for limits in [LIMITS, SPLIT] {
		for through in 10..=last + 1 {
			let mut bounded = builder_from(4, 10, &specs);
			let prefix = builder_from(4, 10, &specs[..(through.min(last) - 10) as usize]);
			for max in [1, 2, 8] {
				let got = bounded
					.window_through(5, 11, limits, max, through, |_, _| true)
					.unwrap();
				let all = prefix.build_from(5, 11, limits).unwrap();
				let take = max.min(all.len());
				assert_eq!(got.batches, all[..take], "through {through}, max {max}");
				assert!(got.batches.iter().all(|batch| batch.seq_end <= through));
			}
		}
	}
	// Under the start, nothing.
	let mut bounded = builder_from(4, 10, &specs);
	let got = bounded
		.window_through(5, 11, LIMITS, 8, 10, |_, _| true)
		.unwrap();
	assert!(got.batches.is_empty());
	assert_eq!(got.needed, 1);
}

/// A bound in the middle of a long backlog: the scan has passed it, though not the end.
#[test]
fn window_through_cuts_the_open_chunk_before_the_scan_ends() {
	let mut builder = BatchBuilder::new(0, 0, 0);
	spread(&mut builder, 1, (CATCH_UP_RECORDS * 3) as u64);
	let got = builder
		.window_through(1, 1, SPLIT, 4, 7, |_, _| true)
		.unwrap();
	assert!(!got.exact);
	let ends: Vec<Seq> = got.batches.iter().map(|batch| batch.seq_end).collect();
	assert_eq!(ends.last(), Some(&7), "{ends:?}");
	let mut prefix = BatchBuilder::new(0, 0, 0);
	spread(&mut prefix, 1, 7);
	assert_eq!(got.batches, prefix.build_from(1, 1, SPLIT).unwrap());
}
