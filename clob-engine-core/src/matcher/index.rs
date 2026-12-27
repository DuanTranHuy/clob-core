//! An index of one account by order id or by nonce, for the one or two orders most accounts have
//! open and for the thousands a market maker may have.

use super::few::Few;
use std::collections::{btree_map::Entry, BTreeMap};

/// Values by a `u64` key, in key order. Up to [`MOST_FEW`] entries are a [`Few`], which is small
/// and quick. More are a map: moving the rest of a long list for every removal would make
/// cancelling all of it quadratic. It stays a map until it is empty, and then holds no memory.
///
/// Which of the two it is depends on what was in it before, so it is not a part of its value: `==`
/// compares the entries.
#[derive(Clone, Debug)]
pub(super) enum Index<V> {
	Few(Few<u64, V>),
	Many(BTreeMap<u64, V>),
}

/// The most entries that are kept as a list.
const MOST_FEW: usize = 64;

impl<V> Default for Index<V> {
	fn default() -> Index<V> {
		Index::Few(Few::default())
	}
}

impl<V: Copy> Index<V> {
	pub(super) fn get(&self, key: u64) -> Option<V> {
		match self {
			Index::Few(few) => few.get(key).copied(),
			Index::Many(many) => many.get(&key).copied(),
		}
	}

	/// Stores `value`, in place of the one that `key` had.
	pub(super) fn set(&mut self, key: u64, value: V) {
		match self {
			Index::Few(few) if few.iter().len() < MOST_FEW => few.set(key, value),
			Index::Few(few) => {
				let mut many: BTreeMap<u64, V> = few.iter().map(|(k, v)| (k, *v)).collect();
				many.insert(key, value);
				*self = Index::Many(many);
			}
			Index::Many(many) => {
				many.insert(key, value);
			}
		}
	}

	/// Takes the value of `key` out. The last one to go frees the memory.
	pub(super) fn remove(&mut self, key: u64) -> Option<V> {
		self.remove_if(key, |_| true)
	}

	/// The same if the value is `right`, and nothing otherwise. A long index is searched once.
	pub(super) fn remove_if(&mut self, key: u64, right: impl FnOnce(V) -> bool) -> Option<V> {
		let value = match self {
			Index::Few(few) => {
				let found = few.get(key).copied()?;
				right(found).then(|| few.remove(key)).flatten()
			}
			Index::Many(many) => match many.entry(key) {
				Entry::Occupied(place) if right(*place.get()) => Some(place.remove()),
				_ => None,
			},
		};
		if matches!(self, Index::Many(many) if many.is_empty()) {
			*self = Index::default();
		}
		value
	}

	/// Every entry, by ascending key.
	pub(super) fn iter(&self) -> impl Iterator<Item = (u64, V)> + '_ {
		let (few, many) = match self {
			Index::Few(few) => (Some(few.iter()), None),
			Index::Many(many) => (None, Some(many.iter())),
		};
		let few = few.into_iter().flatten().map(|(key, value)| (key, *value));
		let many = many.into_iter().flatten();
		few.chain(many.map(|(key, value)| (*key, *value)))
	}

	pub(super) fn len(&self) -> usize {
		match self {
			Index::Few(few) => few.iter().len(),
			Index::Many(many) => many.len(),
		}
	}

	pub(super) fn is_empty(&self) -> bool {
		self.len() == 0
	}
}

impl<V: Copy + PartialEq> PartialEq for Index<V> {
	fn eq(&self, other: &Index<V>) -> bool {
		self.len() == other.len() && self.iter().eq(other.iter())
	}
}

impl<V: Copy + Eq> Eq for Index<V> {}

#[cfg(test)]
mod tests {
	use super::*;
	use proptest::prelude::*;

	fn filled(entries: u64) -> Index<u64> {
		let mut index = Index::default();
		for key in 0..entries {
			index.set(key, key + 1);
		}
		index
	}

	#[test]
	fn a_long_index_is_a_map_until_it_is_empty() {
		let most = MOST_FEW as u64;
		assert!(matches!(filled(most), Index::Few(_)));
		let mut index = filled(most + 1);
		assert!(matches!(index, Index::Many(_)));
		for key in 1..=most {
			assert_eq!(index.remove(key), Some(key + 1));
		}
		// The same entry, come to in two ways.
		assert!(matches!(index, Index::Many(_)));
		assert_eq!(index, filled(1));
		assert_eq!(index.remove(0), Some(1));
		assert!(matches!(index, Index::Few(_)));
		assert!(index.is_empty());
	}

	proptest! {
		/// Enough keys to become a map, and enough removals to empty again.
		#[test]
		fn an_index_is_an_ordered_map(
			fill in 0u64..150,
			steps in prop::collection::vec((0u64..150, prop::option::weighted(0.3, 0u64..9)), 0..400),
		) {
			let mut index = filled(fill);
			let mut model: BTreeMap<u64, u64> = (0..fill).map(|key| (key, key + 1)).collect();
			for (key, value) in steps {
				if let Some(value) = value {
					index.set(key, value);
					model.insert(key, value);
				} else {
					let before = index.clone();
					prop_assert_eq!(index.remove_if(key, |_| false), None);
					prop_assert_eq!(&index, &before);
					prop_assert_eq!(index.remove(key), model.remove(&key));
				}
				prop_assert_eq!(index.get(key), model.get(&key).copied());
				prop_assert_eq!(index.len(), model.len());
				prop_assert_eq!(index.is_empty(), model.is_empty());
				let entries = model.iter().map(|(key, value)| (*key, *value));
				prop_assert!(index.iter().eq(entries));
			}
		}
	}
}
