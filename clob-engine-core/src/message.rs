//! What the ledger sends the matcher, and what the matcher sends back.

use crate::{AccountId, Amend, CancelAll, CancelOrder, PlaceOrder, PlaceStop};
use clob_primitives::{AssetKind, MarketId, Seq, WithdrawId};
use scale_codec::{Decode, Encode};

/// A matcher group's number.
pub type GroupId = u32;

/// Where a parcel of messages comes from.
///
/// It carries neither the epoch nor the seq of the message before it, and the matcher refuses only
/// a message that is not after the last one it applied from the group. So whoever delivers
/// messages must:
///
/// - refuse a message of an epoch other than the matcher's: a new epoch forgets the last message,
///   and an old one would then bring money of the old epoch;
/// - find gaps: a message that is lost is an order and its funds that are lost;
/// - when it packs what the matcher returns into runs, end a run at a [`Return::Released`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Source {
	/// The group that sent it.
	pub from: GroupId,
	/// The seq of the sender's record that produced it.
	pub seq: Seq,
}

/// Funds that travel with a message, already debited from the account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Funds {
	/// The asset.
	pub asset: AssetKind,
	/// Amount in the asset's base units.
	pub amount: u128,
}

/// What the ledger sends the matcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub enum Message {
	/// Places an order.
	Place {
		/// The order.
		order: PlaceOrder,
		/// What pays for it.
		funds: Funds,
	},
	/// Places a stop order.
	PlaceStop {
		/// The stop.
		stop: PlaceStop,
		/// What pays for its lock.
		funds: Funds,
	},
	/// Changes a resting order, with funds in case the new lock is larger.
	///
	/// The matcher must already list the market. The message does not name the assets of its
	/// funds, so a matcher that does not know the market could not refund them: it answers with
	/// the fatal [`MatcherError::UnknownMarket`](crate::MatcherError::UnknownMarket), not with a
	/// rejection. `Place` and `PlaceStop` have no such condition.
	Amend {
		/// The amend.
		amend: Amend,
		/// Base units attached.
		base: u128,
		/// Quote units attached.
		quote: u128,
	},
	/// Cancels one order or stop.
	Cancel {
		/// The cancel.
		cancel: CancelOrder,
	},
	/// Cancels all of an account's orders and stops in scope.
	CancelAll {
		/// The cancel.
		cancel: CancelAll,
	},
	/// Cancels orders of an account until `need` of `asset` is free for a withdrawal.
	ReleaseFor {
		/// The withdraw request.
		withdraw_id: WithdrawId,
		/// The requesting account.
		account: AccountId,
		/// The asset to free.
		asset: AssetKind,
		/// How much is still missing, in the asset's base units.
		need: u128,
	},
}

/// What the matcher sends back to the ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub enum Return {
	/// Funds the matcher no longer holds for an account.
	Credit {
		/// The account.
		account: AccountId,
		/// The asset.
		asset: AssetKind,
		/// Amount in the asset's base units.
		amount: u128,
	},
	/// Open legs of an account in a market that closed.
	Closed {
		/// The account.
		account: AccountId,
		/// The market.
		market: MarketId,
		/// How many closed.
		legs: u32,
	},
	/// A `ReleaseFor` is done; its credits come before this.
	Released {
		/// The withdraw request.
		withdraw_id: WithdrawId,
	},
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		AccountId, Amend, CancelAll, CancelOrder, CancelTarget, OrderKind, PlaceOrder, PlaceStop,
		Side, Signer, StopKind, TimeInForce,
	};
	use clob_primitives::AssetKind;
	use scale_codec::{Decode, Encode};

	fn roundtrips<T: Encode + Decode + PartialEq + core::fmt::Debug>(value: T) {
		let encoded = value.encode();
		let input = &mut &encoded[..];
		assert_eq!(T::decode(input), Ok(value));
		assert!(input.is_empty());
	}

	#[test]
	fn messages_roundtrip_scale() {
		let account = AccountId([1; 20]);
		let signer = Signer::Agent([2; 32]);
		let asset = AssetKind::Asset(3);
		let funds = Funds {
			asset,
			amount: u128::MAX,
		};
		let order = PlaceOrder {
			account,
			market: 4,
			side: Side::Buy,
			kind: OrderKind::Limit,
			tif: TimeInForce::Gtc,
			price_ticks: 5,
			qty_lots: 6,
			nonce: 7,
			expiry: 8,
			signer,
		};
		let stop = PlaceStop {
			account,
			market: 4,
			side: Side::Sell,
			kind: StopKind::Market,
			trigger_ticks: 5,
			price_ticks: 0,
			qty_lots: 6,
			nonce: 7,
			expiry: 8,
			signer,
		};
		let amend = Amend {
			account,
			market: 4,
			order_nonce: 7,
			price_ticks: 5,
			qty_lots: 6,
			nonce: 9,
			expiry: 8,
			signer,
		};
		let cancel = CancelOrder {
			account,
			market: 4,
			target: CancelTarget::Nonce(7),
			signer,
		};
		let all = CancelAll {
			account,
			market: None,
			nonce: 10,
			signer,
		};
		for message in [
			Message::Place { order, funds },
			Message::PlaceStop { stop, funds },
			Message::Amend {
				amend,
				base: 11,
				quote: 12,
			},
			Message::Cancel { cancel },
			Message::CancelAll { cancel: all },
			Message::ReleaseFor {
				withdraw_id: 13,
				account,
				asset,
				need: 14,
			},
		] {
			roundtrips(message);
		}
		for returned in [
			Return::Credit {
				account,
				asset,
				amount: 15,
			},
			Return::Closed {
				account,
				market: 4,
				legs: 2,
			},
			Return::Released { withdraw_id: 13 },
		] {
			roundtrips(returned);
		}
		roundtrips(Source { from: 16, seq: 17 });
	}
}
