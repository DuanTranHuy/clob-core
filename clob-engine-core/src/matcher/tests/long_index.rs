//! An account with more orders than the list form of its indexes holds, through all it can do. The
//! map form must keep every order that shows: of what a record cancels, and of the bytes.

use super::{
	cap_timing::{apply_next, loaded},
	*,
};
use crate::{
	matcher::{decode_matcher_snapshot, encode_matcher_snapshot},
	FillCap, OrderId,
};

/// The first has never been read back. The others were at some point, and got every record since.
struct Twins(Vec<Matcher>);

fn read_back(matcher: &Matcher) -> Result<Matcher, &'static str> {
	let bytes = encode_matcher_snapshot(matcher);
	let (cap, interval) = (FillCap::default(), FeeInterval::default());
	decode_matcher_snapshot(&bytes, matcher.last_seq(), cap, interval)
}

impl Twins {
	fn first(&self) -> &Matcher {
		&self.0[0]
	}

	/// Adds one that is read back now.
	fn split(&mut self) {
		self.0.push(read_back(self.first()).unwrap());
	}

	/// Applies `sent` to each, and checks that they, and one read back after it, are the same.
	fn send(&mut self, sent: Message) -> Applied {
		let input = message(self.first().last_seq() + 1, sent);
		let twins = self.0.iter_mut();
		let answers: Vec<_> = twins.map(|m| apply_next(m, input.clone())).collect();
		assert!(answers.iter().all(|answer| *answer == answers[0]));
		let first = self.first();
		let now = read_back(first).unwrap();
		for other in self.0[1..].iter().chain([&now]) {
			assert!(other == first);
			assert_eq!(
				encode_matcher_snapshot(other),
				encode_matcher_snapshot(first)
			);
			assert_eq!(other.state_hash(), first.state_hash());
		}
		answers[0].clone()
	}

	/// Rests a buy of account 1. A later one has a higher id and a lower nonce.
	fn rest(&mut self) -> (OrderId, u64) {
		let id = self.first().last_seq() + 1;
		let nonce = 1_000 - id;
		let order = limit(acct(1), Side::Buy, 46, 1, nonce);
		let funds = quote(460);
		self.send(Message::Place { order, funds });
		(id, nonce)
	}
}

/// The orders that `applied` cancelled, in the order it did.
fn cancelled(applied: &Applied) -> Vec<OrderId> {
	let ids = applied.outputs.iter().filter_map(|output| match output {
		Output::OrderCancelled { order_id, .. } => Some(*order_id),
		_ => None,
	});
	ids.collect()
}

#[test]
fn an_account_with_many_orders_keeps_them_in_order() {
	let mut twins = Twins(vec![loaded(1, 0)]);
	let mut open: Vec<_> = (0..70).map(|_| twins.rest()).collect();
	twins.split();

	// 29 and 70 have no common factor, so this goes through all of them, here and there.
	let (kept, gone): (Vec<_>, Vec<_>) = (0..70).map(|n| n * 29 % 70).partition(|at| at % 6 == 1);
	assert_eq!(kept.len(), 12);
	for at in gone {
		let (id, nonce) = open[at];
		let target = if at % 2 == 0 {
			CancelTarget::Id(id)
		} else {
			CancelTarget::Nonce(nonce)
		};
		let cancel = cancel_order(acct(1), 0, target);
		assert_eq!(cancelled(&twins.send(Message::Cancel { cancel })), [id]);
	}
	open = (0..70)
		.filter(|at| at % 6 == 1)
		.map(|at| open[at])
		.collect();
	assert_eq!(twins.first().open_order_count(&acct(1), 0), 12);

	// This one has a short index where the others still have a long one.
	twins.split();
	open.extend((0..60).map(|_| twins.rest()));
	twins.split();
	let mut ids: Vec<_> = open.iter().map(|(id, _)| *id).collect();
	assert_eq!(ids.len(), 72);
	assert!(ids.is_sorted());

	let copy = || Twins(twins.0.clone());
	let mut all = copy();
	let cancel = cancel_all(acct(1), None);
	let applied = all.send(Message::CancelAll { cancel });
	assert_eq!(cancelled(&applied), ids, "the oldest first");
	assert_eq!(all.first().rows, Rows::default());

	ids.reverse();
	// Each order locks 460.
	for (need, count) in [(461, 2), (460 * 65, 65), (u128::MAX, 72)] {
		let mut some = copy();
		let applied = some.send(Message::ReleaseFor {
			withdraw_id: 1,
			account: acct(1),
			asset: QUOTE,
			need,
		});
		assert_eq!(cancelled(&applied), ids[..count], "the newest first");
	}
}

#[test]
fn an_entry_too_many_in_a_long_index_is_refused() {
	let matcher = loaded(1, 70);
	assert_eq!(read_back(&matcher).as_ref(), Ok(&matcher));
	// Neither of the first two records placed an order, and no order has a nonce of 0.
	let faults: [fn(&mut Matcher); 2] = [
		|m| m.rows.change(&acct(1), |row| row.ids.set(1, ())),
		|m| m.rows.change(&acct(1), |row| row.nonces.set(0, 9)),
	];
	for fault in faults {
		let mut broken = matcher.clone();
		fault(&mut broken);
		assert_eq!(
			read_back(&broken),
			Err("an index does not list exactly the orders and stops")
		);
	}
}
