//! Replay protection for signed orders, in bounded memory.

use scale_codec::{Decode, Encode, Error, Input};

/// How many recent nonces each account remembers.
pub(crate) const NONCE_WINDOW: usize = 256;

/// The highest `NONCE_WINDOW` nonces an account has used. A nonce is fresh if it is not in
/// the window and, once the window is full, above its lowest entry. Nonces need not be
/// consecutive, so a client may sign several orders at once.
///
/// The nonces are one strictly ascending `Vec`: a full window is one allocation of
/// `NONCE_WINDOW` words, less than half of what a `BTreeSet` of them takes, and there is one
/// window per account that ever signed. It encodes as the `BTreeSet<u64>` it replaces did
/// (the compact length, then the nonces ascending), so snapshots and `state_hash` are the
/// same bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Encode)]
pub(crate) struct NonceWindow {
	used: Vec<u64>,
}

impl NonceWindow {
	pub(crate) fn is_fresh(&self, nonce: u64) -> bool {
		if self.used.binary_search(&nonce).is_ok() {
			return false;
		}
		self.used.len() < NONCE_WINDOW || self.used.first().is_some_and(|low| nonce > *low)
	}

	/// Records `nonce` as used, dropping the lowest entry once the window is full. A nonce
	/// at or below the lowest entry of a full window is not fresh, and recording it changes
	/// nothing.
	pub(crate) fn record(&mut self, nonce: u64) {
		let Err(at) = self.used.binary_search(&nonce) else {
			return;
		};
		if self.used.len() < NONCE_WINDOW {
			self.used.insert(at, nonce);
			return;
		}
		// Full: the lowest entry leaves and the entries below `nonce` move down one place,
		// which leaves the slot before `at` for it. `at == 0` is a nonce below every entry.
		if let Some(slot) = at.checked_sub(1) {
			self.used.copy_within(1..at, 0);
			if let Some(entry) = self.used.get_mut(slot) {
				*entry = nonce;
			}
		}
	}
}

/// Refuses what no ledger stores: nonces that are not strictly ascending, which the lookups above
/// rely on, more than the window holds, or none at all.
impl Decode for NonceWindow {
	fn decode<I: Input>(input: &mut I) -> Result<Self, Error> {
		let used = Vec::<u64>::decode(input)?;
		if !used.is_sorted_by(|a, b| a < b) {
			return Err("a nonce window is not strictly ascending".into());
		}
		if used.is_empty() || used.len() > NONCE_WINDOW {
			return Err("a nonce window is empty or too long".into());
		}
		Ok(NonceWindow { used })
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn rejects_reuse() {
		let mut w = NonceWindow::default();
		assert!(w.is_fresh(7));
		w.record(7);
		assert!(!w.is_fresh(7));
		assert!(w.is_fresh(3));
		assert!(w.is_fresh(8));
	}

	#[test]
	fn full_window_rejects_nonces_at_or_below_its_lowest() {
		let mut w = NonceWindow::default();
		for n in 1..=NONCE_WINDOW as u64 {
			w.record(n);
		}
		assert!(!w.is_fresh(0));
		assert!(w.is_fresh(NONCE_WINDOW as u64 + 1));
		w.record(NONCE_WINDOW as u64 + 1);
		// Nonce 1 fell out of the window and is now too old.
		assert!(!w.is_fresh(1));
		assert!(!w.is_fresh(2));
		assert!(w.is_fresh(NONCE_WINDOW as u64 + 5));
	}

	#[test]
	fn a_nonce_below_a_full_window_changes_nothing() {
		let mut w = NonceWindow::default();
		for n in 10..10 + NONCE_WINDOW as u64 {
			w.record(n);
		}
		let before = w.clone();
		w.record(3);
		w.record(10);
		assert_eq!(w, before);
	}

	#[test]
	fn a_nonce_inside_a_full_window_drops_only_the_lowest() {
		let mut w = NonceWindow::default();
		// Even nonces 2, 4, .. fill the window; 7 then lands between 6 and 8.
		for n in 1..=NONCE_WINDOW as u64 {
			w.record(2 * n);
		}
		w.record(7);
		assert!(!w.is_fresh(2));
		assert!(!w.is_fresh(7));
		assert!(!w.is_fresh(4));
		assert!(w.is_fresh(9));
		assert_eq!(w.used.len(), NONCE_WINDOW);
		assert!(w.used.is_sorted_by(|a, b| a < b));
	}

	#[test]
	fn out_of_order_nonces_stay_sorted() {
		let mut w = NonceWindow::default();
		for n in [5, 1, 9, 3, 7] {
			w.record(n);
		}
		assert_eq!(w.used, vec![1, 3, 5, 7, 9]);
	}

	#[test]
	fn nonce_window_encodes_as_before() {
		use std::collections::BTreeSet;
		let nonces = [9u64, 2, 5, u64::MAX, 0];
		let mut w = NonceWindow::default();
		let mut set = BTreeSet::new();
		for n in nonces {
			w.record(n);
			set.insert(n);
		}
		let bytes = w.encode();
		assert_eq!(bytes, set.encode());
		assert_eq!(NonceWindow::decode(&mut &bytes[..]).unwrap(), w);
	}

	#[test]
	fn decode_refuses_nonces_out_of_order_or_repeated() {
		for bad in [vec![2u64, 1], vec![1, 1]] {
			let bytes = bad.encode();
			assert!(NonceWindow::decode(&mut &bytes[..]).is_err());
		}
	}

	#[test]
	fn decode_refuses_a_window_that_is_empty_or_too_long() {
		let full = NONCE_WINDOW as u64;
		for (len, good) in [(0, false), (1, true), (full, true), (full + 1, false)] {
			let bytes = (0..len).collect::<Vec<u64>>().encode();
			assert_eq!(NonceWindow::decode(&mut &bytes[..]).is_ok(), good, "{len}");
		}
	}

	/// The window against the set it replaces, on nonces in any order with repeats.
	#[test]
	fn matches_the_set_model() {
		use std::collections::BTreeSet;
		let mut w = NonceWindow::default();
		let mut model: BTreeSet<u64> = BTreeSet::new();
		let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
		for _ in 0..20_000 {
			x ^= x << 13;
			x ^= x >> 7;
			x ^= x << 17;
			let nonce = x % 1_000;
			let fresh = !model.contains(&nonce)
				&& (model.len() < NONCE_WINDOW || model.first().is_some_and(|low| nonce > *low));
			assert_eq!(w.is_fresh(nonce), fresh, "nonce {nonce}");
			// The ledger records only a fresh nonce.
			if fresh {
				w.record(nonce);
				model.insert(nonce);
				while model.len() > NONCE_WINDOW {
					model.pop_first();
				}
			}
			assert!(w.used.iter().eq(model.iter()));
		}
	}
}
