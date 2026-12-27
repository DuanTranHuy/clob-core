//! A small sorted list, for the parts of an account's row that nearly always have one or two
//! entries.

/// A few values by key, in key order. One or two are kept in place, more in a list on the heap: a
/// search is a binary search, and an insert or a removal moves what comes after it. A list stays
/// one until it is empty, so that an account that goes back and forth does not allocate each time.
///
/// Which of these it is depends on what was in it before, so it is not a part of its value: `==`
/// compares the entries.
#[derive(Clone, Debug, Default)]
pub(crate) enum Few<K, V> {
	#[default]
	None,
	One([(K, V); 1]),
	Two([(K, V); 2]),
	Many(Vec<(K, V)>),
}

/// Room for this many entries is made with the third one.
const FIRST_LIST: usize = 4;

impl<K: Copy + Ord, V: Copy> Few<K, V> {
	fn entries(&self) -> &[(K, V)] {
		match self {
			Few::None => &[],
			Few::One(one) => one,
			Few::Two(two) => two,
			Few::Many(many) => many,
		}
	}

	fn entries_mut(&mut self) -> &mut [(K, V)] {
		match self {
			Few::None => &mut [],
			Few::One(one) => one,
			Few::Two(two) => two,
			Few::Many(many) => many,
		}
	}

	/// Where `key` is, or as an error where it would go.
	fn place(&self, key: K) -> Result<usize, usize> {
		self.entries().binary_search_by_key(&key, |(key, _)| *key)
	}

	pub(crate) fn get(&self, key: K) -> Option<&V> {
		let at = self.place(key).ok()?;
		self.entries().get(at).map(|(_, value)| value)
	}

	pub(crate) fn get_mut(&mut self, key: K) -> Option<&mut V> {
		let at = self.place(key).ok()?;
		self.entries_mut().get_mut(at).map(|(_, value)| value)
	}

	/// Stores `value`, in place of the one that `key` had. The caller does not store a value
	/// that says as much as having none: it removes the key instead.
	pub(crate) fn set(&mut self, key: K, value: V) {
		let at = match self.place(key) {
			Ok(at) => {
				if let Some((_, stored)) = self.entries_mut().get_mut(at) {
					*stored = value;
				}
				return;
			}
			Err(at) => at,
		};
		let new = (key, value);
		match self {
			Few::None => *self = Few::One([new]),
			Few::One([old]) => {
				let both = if at == 0 { [new, *old] } else { [*old, new] };
				*self = Few::Two(both);
			}
			Few::Two(two) => {
				let mut many = Vec::with_capacity(FIRST_LIST);
				many.extend_from_slice(two);
				many.insert(at, new);
				*self = Few::Many(many);
			}
			Few::Many(many) => many.insert(at, new),
		}
	}

	/// Takes the value of `key` out. The last one to go frees the memory.
	pub(crate) fn remove(&mut self, key: K) -> Option<V> {
		let at = self.place(key).ok()?;
		let (_, value) = *self.entries().get(at)?;
		match self {
			Few::None | Few::One(_) => *self = Few::None,
			Few::Two([first, second]) => {
				let left = if at == 0 { *second } else { *first };
				*self = Few::One([left]);
			}
			Few::Many(many) if many.len() == 1 => *self = Few::None,
			Few::Many(many) => {
				many.remove(at);
			}
		}
		Some(value)
	}

	/// Every entry, by ascending key.
	pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = (K, &V)> {
		self.entries().iter().map(|(key, value)| (*key, value))
	}

	pub(crate) fn is_empty(&self) -> bool {
		self.entries().is_empty()
	}
}

impl<K: Copy + Ord, V: Copy + PartialEq> PartialEq for Few<K, V> {
	fn eq(&self, other: &Few<K, V>) -> bool {
		self.entries() == other.entries()
	}
}

impl<K: Copy + Ord, V: Copy + Eq> Eq for Few<K, V> {}

#[cfg(test)]
mod tests {
	use super::*;
	use proptest::prelude::*;
	use std::collections::BTreeMap;

	#[test]
	fn the_last_removal_frees_the_memory() {
		let mut few = Few::default();
		for key in 0..10 {
			few.set(key, 'a');
		}
		for key in 0..9 {
			assert!(matches!(few, Few::Many(_)));
			assert_eq!(few.remove(key), Some('a'));
		}
		let mut one = Few::default();
		one.set(9, 'a');
		assert!(matches!(one, Few::One(_)));
		// The same entry, come to in two ways.
		assert_eq!(few, one);
		assert_eq!(few.remove(9), Some('a'));
		assert!(matches!(few, Few::None));
	}

	proptest! {
		/// Few keys, so that it grows into a list and empties again.
		#[test]
		fn it_is_an_ordered_map(
			steps in prop::collection::vec((0u32..6, prop::option::of(0u32..9)), 0..80),
		) {
			let mut few = Few::default();
			let mut model = BTreeMap::new();
			for (key, value) in steps {
				if let Some(value) = value {
					few.set(key, value);
					model.insert(key, value);
				} else {
					prop_assert_eq!(few.remove(key), model.remove(&key));
				}
				prop_assert_eq!(few.get(key), model.get(&key));
				prop_assert_eq!(few.get_mut(key), model.get_mut(&key));
				prop_assert_eq!(few.is_empty(), model.is_empty());
				prop_assert_eq!(few.iter().len(), model.len());
				prop_assert!(few.iter().eq(model.iter().map(|(key, value)| (*key, value))));
				let mut again = Few::default();
				for (key, value) in &model {
					again.set(*key, *value);
				}
				prop_assert_eq!(&few, &again);
			}
		}
	}
}
