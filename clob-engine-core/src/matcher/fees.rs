//! When the accrued fees are paid out.

use super::{Matcher, MatcherError};
use crate::Timestamp;

/// How often a [`Matcher`] pays its accrued fees out, in milliseconds. It decides in which
/// record the fee account is credited, so it is fixed for the life of a journal, and whoever
/// stores the records must store it beside them. The default is 1,000.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeeInterval(u64);

impl FeeInterval {
	/// `None` if `ms` is 0.
	pub fn new(ms: u64) -> Option<FeeInterval> {
		(ms > 0).then_some(FeeInterval(ms))
	}

	/// The interval in milliseconds.
	pub fn get(self) -> u64 {
		self.0
	}
}

impl Default for FeeInterval {
	fn default() -> FeeInterval {
		FeeInterval(1_000)
	}
}

impl Matcher {
	/// The same state with another fee interval. Set it before the first record: a matcher
	/// that replays a journal must pay fees with the interval the journal was written with.
	pub fn with_fee_interval(self, interval: FeeInterval) -> Matcher {
		Matcher {
			fee_interval: interval,
			..self
		}
	}

	/// Releases every accrued fee if the record stamped `now` is in a later interval than the
	/// record before it. The first record compares with time 0.
	///
	/// Runs after the record's own fills and before the sweep, which then sends a fee account
	/// its fees and anything else it gets of that asset as one credit, in the usual order.
	pub(super) fn release_due_fees(&mut self, now: Timestamp) -> Result<(), MatcherError> {
		let FeeInterval(ms) = self.fee_interval;
		// `last_timestamp` is part of the encoded state, so replay finds the same boundary.
		if now / ms > self.last_timestamp / ms {
			self.pool.release_accrued()?;
		}
		Ok(())
	}
}
