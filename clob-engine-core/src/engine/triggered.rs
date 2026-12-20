//! The triggered queue: stops whose trigger was reached, waiting to run, first in first out.
//!
//! A queued stop can leave from the middle (a cancel, a disabled market, an emergency
//! withdrawal), and a cascade can queue every pending stop of a market at once, so the queue
//! finds a stop by id instead of walking itself: each entry has a position, and a second map
//! goes from id to position. Positions only say who is ahead of whom. They are not state: the
//! encoding is the ids in queue order, exactly what the `VecDeque<OrderId>` it replaces
//! wrote, and two queues are equal when they hold the same ids in the same order.

use crate::OrderId;
use scale_codec::{Compact, Decode, Encode, Error, Input, Output};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub(super) struct TriggeredQueue {
	by_position: BTreeMap<u64, OrderId>,
	position_of: BTreeMap<OrderId, u64>,
	/// The position the next stop gets: above every one in use.
	next: u64,
}

impl TriggeredQueue {
	/// Adds `id` at the back. A stop already queued keeps its place.
	pub(super) fn push_back(&mut self, id: OrderId) {
		if self.position_of.contains_key(&id) {
			return;
		}
		self.by_position.insert(self.next, id);
		self.position_of.insert(id, self.next);
		// One position per triggered stop: a u64 does not run out.
		self.next = self.next.saturating_add(1);
	}

	pub(super) fn pop_front(&mut self) -> Option<OrderId> {
		let (_, id) = self.by_position.pop_first()?;
		self.position_of.remove(&id);
		self.rewind();
		Some(id)
	}

	/// Takes `id` out, wherever it waits. Returns whether it was queued.
	pub(super) fn remove(&mut self, id: OrderId) -> bool {
		let Some(position) = self.position_of.remove(&id) else {
			return false;
		};
		self.by_position.remove(&position);
		self.rewind();
		true
	}

	pub(super) fn extend(&mut self, ids: impl IntoIterator<Item = OrderId>) {
		for id in ids {
			self.push_back(id);
		}
	}

	pub(super) fn contains(&self, id: OrderId) -> bool {
		self.position_of.contains_key(&id)
	}

	/// The queued ids, front first.
	pub(super) fn iter(&self) -> impl Iterator<Item = &OrderId> {
		self.by_position.values()
	}

	pub(super) fn len(&self) -> usize {
		self.by_position.len()
	}

	pub(super) fn is_empty(&self) -> bool {
		self.by_position.is_empty()
	}

	pub(super) fn clear(&mut self) {
		self.by_position.clear();
		self.position_of.clear();
		self.next = 0;
	}

	/// An empty queue starts counting again.
	fn rewind(&mut self) {
		if self.by_position.is_empty() {
			self.next = 0;
		}
	}
}

impl PartialEq for TriggeredQueue {
	fn eq(&self, other: &Self) -> bool {
		self.iter().eq(other.iter())
	}
}

impl Eq for TriggeredQueue {}

/// The compact length and then each id, front first: the bytes of a `VecDeque<OrderId>`.
impl Encode for TriggeredQueue {
	fn size_hint(&self) -> usize {
		// The compact length takes at most 5 bytes.
		5 + self.len() * core::mem::size_of::<OrderId>()
	}

	fn encode_to<T: Output + ?Sized>(&self, dest: &mut T) {
		// `Vec` writes its length the same way, and refuses to be longer than `u32::MAX`.
		Compact(u32::try_from(self.len()).unwrap_or(u32::MAX)).encode_to(dest);
		for id in self.iter() {
			id.encode_to(dest);
		}
	}
}

impl Decode for TriggeredQueue {
	fn decode<I: Input>(input: &mut I) -> Result<Self, Error> {
		let ids = Vec::<OrderId>::decode(input)?;
		let mut queue = TriggeredQueue::default();
		for id in ids {
			if queue.contains(id) {
				return Err("a stop is in the triggered queue twice".into());
			}
			queue.push_back(id);
		}
		Ok(queue)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use proptest::prelude::*;
	use std::collections::VecDeque;

	#[derive(Clone, Debug)]
	enum Op {
		Push(OrderId),
		Pop,
		Remove(OrderId),
	}

	fn op() -> impl Strategy<Value = Op> {
		prop_oneof![
			4 => (0u64..40).prop_map(Op::Push),
			2 => Just(Op::Pop),
			3 => (0u64..40).prop_map(Op::Remove),
		]
	}

	proptest! {
		/// The queue is the `VecDeque` it replaced: same order, same bytes, and it decodes
		/// to an equal queue whatever positions the two hold.
		#[test]
		fn behaves_and_encodes_like_a_vecdeque(ops in prop::collection::vec(op(), 0..200)) {
			let mut queue = TriggeredQueue::default();
			let mut model: VecDeque<OrderId> = VecDeque::new();
			for op in ops {
				match op {
					Op::Push(id) => {
						if !model.contains(&id) {
							model.push_back(id);
						}
						queue.push_back(id);
					}
					Op::Pop => prop_assert_eq!(queue.pop_front(), model.pop_front()),
					Op::Remove(id) => {
						let was = model.contains(&id);
						model.retain(|queued| *queued != id);
						prop_assert_eq!(queue.remove(id), was);
					}
				}
				prop_assert_eq!(queue.iter().copied().collect::<Vec<_>>(), Vec::from(model.clone()));
				prop_assert_eq!(queue.len(), model.len());
				prop_assert_eq!(queue.is_empty(), model.is_empty());
				let bytes = queue.encode();
				prop_assert_eq!(&bytes, &model.encode());
				let decoded = TriggeredQueue::decode(&mut bytes.as_slice()).unwrap();
				prop_assert_eq!(&decoded, &queue);
				prop_assert!(model.iter().all(|id| decoded.contains(*id)));
			}
		}
	}

	#[test]
	fn decode_refuses_a_repeated_id() {
		let bytes = vec![7u64, 8, 7].encode();
		assert!(TriggeredQueue::decode(&mut bytes.as_slice()).is_err());
	}
}
