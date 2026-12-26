//! How many fills one order may make.

/// The highest [`FillCap`], and the default. A trade's id is `seq * MAX_FILLS_PER_ORDER + index`,
/// so a higher cap would give two trades one id.
pub const MAX_FILLS_PER_ORDER: usize = 1024;

/// Most fills one incoming order may make; the unfilled rest is cancelled. It changes matching
/// results, so it is fixed for the life of a journal, and whoever stores the records must
/// store it beside them. A chain with small blocks needs a low one: see `max_deltas`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FillCap(u16);

impl FillCap {
	/// `None` unless `fills` is from 1 to `MAX_FILLS_PER_ORDER`.
	pub fn new(fills: usize) -> Option<FillCap> {
		let in_range = (1..=MAX_FILLS_PER_ORDER).contains(&fills);
		u16::try_from(fills).ok().filter(|_| in_range).map(FillCap)
	}

	/// The cap as a number of fills.
	pub fn get(self) -> usize {
		usize::from(self.0)
	}

	/// The most `(account, asset)` balances one record can change: two per fill for the maker,
	/// and two each for the taker and the fee account. With the default cap that is 2052, well
	/// under a chain limit of 10_000 deltas per batch.
	pub fn max_deltas(self) -> usize {
		2 * self.get() + 4
	}
}

impl Default for FillCap {
	fn default() -> FillCap {
		FillCap(MAX_FILLS_PER_ORDER as u16)
	}
}
