//! Settlement batches from a fused journal.

use crate::Record;
use clob_engine_core::{hash::leaf_hash, BatchBuilder, BatchError, Output};
use scale_codec::Encode;

/// Shows `builder` one applied record and what [`Fused::apply`](crate::Fused::apply) returned for
/// it. The leaf in the batch's `inputs_root` is the hash of the record's SCALE encoding. See
/// [`BatchBuilder::observe_leaf`] for the order of the records and when a batch may be built.
pub fn observe(
	builder: &mut BatchBuilder,
	record: &Record,
	outputs: &[Output],
) -> Result<(), BatchError> {
	builder.observe_leaf(record.seq, leaf_hash(&record.encode()), outputs)
}
