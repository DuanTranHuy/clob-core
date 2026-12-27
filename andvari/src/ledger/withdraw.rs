//! Withdraw requests, from the chain's request to what the chain reports about the payout.
//!
//! A request that the free balance does not cover waits while the matcher groups that may hold
//! more cancel orders, one group at a time. It is looked at again only when the group asked last
//! answers (`Released`): then it is paid if there is enough or no group is left to ask, and
//! otherwise the next group is asked. After `LedgerConfig::withdraw_blocks` chain blocks it is
//! paid what is free, at most `LedgerConfig::withdraw_answers` requests per `ChainBlock` record. A
//! deposit or a failed payout does not answer it early.

use super::{Ledger, LedgerError, Outbound, Step};
use crate::{rows::Row, Routes};
use clob_engine_core::{AccountId, GroupId, Message, Output};
use clob_primitives::{AssetKind, MarketConfig, MarketId, WithdrawId};
use scale_codec::{Decode, Encode};
use std::collections::BTreeMap;

/// A withdraw request the ledger answered with `amount > 0`, already debited, until the chain
/// reports the payout (`Withdrawn`) or its failure (`WithdrawFailed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Payout {
	/// The account paid.
	pub who: AccountId,
	/// The asset paid.
	pub asset: AssetKind,
	/// The amount paid, in the asset's smallest units.
	pub amount: u128,
}

/// A withdraw request the free balance did not cover, while matcher groups cancel orders for it.
/// It holds no money: the answer debits what is free by then.
///
/// So it can be paid short while an order in another group still locks the asset: a second
/// request may take the freed money first, and a group already asked is not asked again. The
/// owner can send another request for the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Waiting {
	/// The requesting account.
	pub who: AccountId,
	/// The asset to withdraw.
	pub asset: AssetKind,
	/// The requested amount, in the asset's smallest units.
	pub amount: u128,
	/// The last chain block marked before the request; 0 if there was none.
	pub block: u32,
	/// The group asked last. Groups are asked one at a time, in ascending id.
	pub asked: GroupId,
}

impl Ledger {
	/// The payout for withdraw request `id` while the chain has not reported it.
	pub fn payout(&self, id: WithdrawId) -> Option<&Payout> {
		self.payouts.get(&id)
	}

	/// Withdraw request `id` while it waits for a matcher group. In a [`Fused`](crate::Fused)
	/// nothing waits between records.
	pub fn waiting(&self, id: WithdrawId) -> Option<&Waiting> {
		self.waiting.get(&id)
	}

	/// Answers a request that the free balance covers, or for which no matcher group can hold
	/// more. Any other request waits, and the first group is asked for what is missing.
	pub(super) fn withdraw_requested(
		&mut self,
		id: WithdrawId,
		who: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<Step, LedgerError> {
		if self.payouts.contains_key(&id) || self.waiting.contains_key(&id) {
			return Err(LedgerError::DuplicateWithdrawal(id));
		}
		let mut step = Step::default();
		match self.ask_or_pay(id, who, asset, amount, None) {
			Reply::Ask(ask) => {
				let request = Waiting {
					who: *who,
					asset,
					amount,
					block: self.chain.map_or(0, |cursor| cursor.number),
					asked: ask.to,
				};
				self.waiting.insert(id, request);
				step.messages.push(ask);
			}
			Reply::Answer(answer) => step.outputs.push(answer),
		}
		Ok(step)
	}

	/// The groups asked for these requests are done, and what they freed is credited. Each
	/// request that still waits is answered, or the next group is asked. One that the block
	/// bound answered before its group did is no longer here and is skipped. `receive` passes at
	/// most one, so this sends at most one message.
	pub(super) fn released(&mut self, ids: &[WithdrawId]) -> Step {
		let mut step = Step::default();
		for id in ids {
			let Some(request) = self.waiting.get(id).copied() else {
				continue;
			};
			let Waiting {
				who,
				asset,
				amount,
				asked,
				..
			} = request;
			match self.ask_or_pay(*id, &who, asset, amount, Some(asked)) {
				Reply::Ask(ask) => {
					let asked = ask.to;
					self.waiting.insert(*id, Waiting { asked, ..request });
					step.messages.push(ask);
				}
				Reply::Answer(answer) => {
					self.waiting.remove(id);
					step.outputs.push(answer);
				}
			}
		}
		step
	}

	/// Chain block `number` was finalized: answers the requests that waited their
	/// `withdraw_blocks`, in ascending id and at most `withdraw_answers` of them. The others wait
	/// for the next marker. A wait whose end does not fit a block number never ends here, since
	/// no block gets there.
	pub(super) fn end_waits(&mut self, number: u32) -> Step {
		let blocks = self.config.withdraw_blocks;
		let ended = |request: &Waiting| {
			let end = request.block.checked_add(blocks);
			end.is_some_and(|end| number >= end)
		};
		let most = usize::try_from(self.config.withdraw_answers).unwrap_or(usize::MAX);
		let requests: Vec<_> = self
			.waiting
			.iter()
			.filter(|(_, request)| ended(request))
			.take(most)
			.map(|(id, request)| (*id, *request))
			.collect();
		let mut step = Step::default();
		for (id, request) in requests {
			self.waiting.remove(&id);
			let Waiting {
				who, asset, amount, ..
			} = request;
			let paid = self.rows.change(&who, |row| row.take_up_to(asset, amount));
			step.outputs
				.push(self.answer(id, &who, asset, amount, paid));
		}
		step
	}

	/// The payout happened; forget it. A request that still waits has none: the chain reports
	/// only on answers.
	pub(super) fn withdrawn(&mut self, id: WithdrawId) -> Result<(), LedgerError> {
		self.payouts
			.remove(&id)
			.map(|_| ())
			.ok_or(LedgerError::UnknownWithdrawal(id))
	}

	/// The pallet credited its `Ledger` back; do the same.
	pub(super) fn withdraw_failed(&mut self, id: WithdrawId) -> Result<(), LedgerError> {
		let payout = self
			.payouts
			.get(&id)
			.ok_or(LedgerError::UnknownWithdrawal(id))?;
		self.rows
			.change(&payout.who, |row| row.credit(payout.asset, payout.amount))?;
		self.payouts.remove(&id);
		Ok(())
	}

	/// The pallet rejected the request, which it does only for an answer of zero. That left
	/// nothing here, so there is nothing to do. If money is out for the request, or it still
	/// waits, the two sides disagree.
	pub(super) fn withdraw_rejected(&self, id: WithdrawId) -> Result<(), LedgerError> {
		if self.payouts.contains_key(&id) || self.waiting.contains_key(&id) {
			return Err(LedgerError::WrongRejection(id));
		}
		Ok(())
	}

	/// Asks the next group for what the free balance lacks. If it lacks nothing or no group is left
	/// to ask, pays `min(amount, free balance)`, debited now so that it cannot be traded while the
	/// batch settles.
	fn ask_or_pay(
		&mut self,
		id: WithdrawId,
		who: &AccountId,
		asset: AssetKind,
		amount: u128,
		asked: Option<GroupId>,
	) -> Reply {
		let (markets, routes) = (&self.markets, &self.config.routes);
		let paid = self.rows.change(who, |row| {
			let need = amount.checked_sub(row.free(asset));
			let ask = need.filter(|need| *need > 0).and_then(|need| {
				let to = next_group(row, markets, routes, asset, asked)?;
				Some((to, need))
			});
			match ask {
				Some(ask) => Err(ask),
				None => Ok(row.take_up_to(asset, amount)),
			}
		});
		match paid {
			Ok(paid) => Reply::Answer(self.answer(id, who, asset, amount, paid)),
			Err((to, need)) => Reply::Ask(Outbound {
				to,
				message: Message::ReleaseFor {
					withdraw_id: id,
					account: *who,
					asset,
					need,
				},
			}),
		}
	}

	/// The answer to a request for which `paid` was debited. Opens the payout, unless it is zero.
	fn answer(
		&mut self,
		id: WithdrawId,
		who: &AccountId,
		asset: AssetKind,
		requested: u128,
		paid: u128,
	) -> Output {
		if paid > 0 {
			let payout = Payout {
				who: *who,
				asset,
				amount: paid,
			};
			self.payouts.insert(id, payout);
		}
		Output::WithdrawAnswered {
			id,
			account: *who,
			asset,
			requested,
			paid,
		}
	}
}

/// What becomes of a withdraw request.
enum Reply {
	/// It waits for this group.
	Ask(Outbound),
	/// It is answered.
	Answer(Output),
}

/// The lowest group above `asked` that may hold some of `asset` for the account of `row`: one of a
/// market that trades it and in which the account has open legs. The ledger does not know which
/// side a leg is on.
fn next_group(
	row: &Row,
	markets: &BTreeMap<MarketId, MarketConfig>,
	routes: &Routes,
	asset: AssetKind,
	asked: Option<GroupId>,
) -> Option<GroupId> {
	row.legs
		.iter()
		.map(|(market, _)| market)
		.filter(|market| {
			let config = markets.get(market);
			config.is_some_and(|config| config.base == asset || config.quote == asset)
		})
		.map(|market| routes.group_of(market))
		.filter(|group| asked.is_none_or(|asked| *group > asked))
		.min()
}
