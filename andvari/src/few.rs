//! A small sorted list, for the parts of an account's row that nearly always have one or two
//! entries.

/// A few values by key, in key order. A search is a binary search, and an insert or a removal
/// moves what comes after it. It holds no heap memory while it is empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Few<K, V> {
	entries: Vec<(K, V)>,
}

impl<K, V> Default for Few<K, V> {
	fn default() -> Few<K, V> {
		Few {
			entries: Vec::new(),
		}
	}
}

/// Room for this many entries is made with the first one. `Vec` would make room for four, and
/// an account seldom has more than the two assets of one market.
const FIRST_ROOM: usize = 2;

impl<K: Copy + Ord, V> Few<K, V> {
	/// Where `key` is, or as an error where it would go.
	fn place(&self, key: K) -> Result<usize, usize> {
		self.entries.binary_search_by_key(&key, |(key, _)| *key)
	}

	pub(crate) fn get(&self, key: K) -> Option<&V> {
		let at = self.place(key).ok()?;
		self.entries.get(at).map(|(_, value)| value)
	}

	pub(crate) fn get_mut(&mut self, key: K) -> Option<&mut V> {
		let at = self.place(key).ok()?;
		self.entries.get_mut(at).map(|(_, value)| value)
	}

	/// Stores `value`, in place of the one that `key` had. The caller does not store a value
	/// that says as much as having none: it removes the key instead.
	pub(crate) fn set(&mut self, key: K, value: V) {
		match self.place(key) {
			Ok(at) => {
				if let Some((_, stored)) = self.entries.get_mut(at) {
					*stored = value;
				}
			}
			Err(at) => {
				if self.entries.capacity() == 0 {
					self.entries.reserve_exact(FIRST_ROOM);
				}
				self.entries.insert(at, (key, value));
			}
		}
	}

	/// Takes the value of `key` out. The last one to go frees the memory.
	pub(crate) fn remove(&mut self, key: K) -> Option<V> {
		let at = self.place(key).ok()?;
		let (_, value) = self.entries.remove(at);
		if self.entries.is_empty() {
			self.entries = Vec::new();
		}
		Some(value)
	}

	/// Every entry, by ascending key.
	pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = (K, &V)> {
		self.entries.iter().map(|(key, value)| (*key, value))
	}

	pub(crate) fn is_empty(&self) -> bool {
		self.entries.is_empty()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn entries(few: &Few<u32, char>) -> Vec<(u32, char)> {
		few.iter().map(|(key, value)| (key, *value)).collect()
	}

	#[test]
	fn entries_stay_in_key_order() {
		let mut few = Few::default();
		for (key, value) in [(5, 'e'), (1, 'a'), (9, 'i'), (3, 'c')] {
			few.set(key, value);
		}
		assert_eq!(entries(&few), [(1, 'a'), (3, 'c'), (5, 'e'), (9, 'i')]);
		assert_eq!(few.remove(3), Some('c'));
		assert_eq!(entries(&few), [(1, 'a'), (5, 'e'), (9, 'i')]);
	}

	#[test]
	fn a_key_has_one_value() {
		let mut few = Few::default();
		few.set(1, 'a');
		few.set(2, 'b');
		few.set(1, 'c');
		assert_eq!(entries(&few), [(1, 'c'), (2, 'b')]);
		assert_eq!((few.get(1), few.get(3)), (Some(&'c'), None));
		*few.get_mut(2).unwrap() = 'd';
		assert_eq!(few.get(2), Some(&'d'));
		assert_eq!(few.get_mut(3), None);
		assert_eq!(few.remove(3), None);
		assert_eq!(entries(&few), [(1, 'c'), (2, 'd')]);
	}

	#[test]
	fn the_last_removal_frees_the_memory() {
		let mut few = Few::default();
		for key in 0..10 {
			few.set(key, 'a');
		}
		for key in 0..9 {
			few.remove(key);
		}
		assert!(!few.is_empty());
		assert_eq!(few.remove(9), Some('a'));
		assert!(few.is_empty());
		assert_eq!(few.entries.capacity(), 0);
		assert_eq!(few, Few::default());
	}
}
