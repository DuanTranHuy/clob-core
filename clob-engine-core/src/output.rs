//! What the core emits for each record, in order. Consumers: user acks and market data,
//! and the batch builder (fills and withdraw answers).

use crate::{AccountId, AgentId, CancelTarget, OrderId, Side, Stop, Timestamp};
use clob_primitives::{AssetKind, Epoch, MarketId, WithdrawId};
use scale_codec::{Decode, Encode};

/// Why a `PlaceOrder` (or an agent input) was rejected. For an order, checks run in this
/// order, after the signer check (`UnknownAgent`, `AgentExpired`) and `NonceTooFar`, but
/// `TooManyOpenOrders` comes before `PriceOutOfBand`. The variant names are the gateway's wire
/// error codes verbatim: renaming one is a wire change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
	/// The nonce was used before or is below the account's nonce window.
	NonceReused,
	/// `timestamp >= expiry`, both in Unix milliseconds.
	Expired,
	/// The exchange is draining or frozen.
	NotActive,
	/// No market has the given id.
	UnknownMarket,
	/// The market exists but is disabled, so it takes no new orders or stops.
	MarketDisabled,
	/// No fee account is set, so fees would have nowhere to go.
	FeeAccountUnset,
	/// Zero quantity, a limit order with price 0, a market order with a price, or a
	/// post-only market order.
	InvalidOrder,
	/// The order's amounts do not fit in `u128`.
	Overflow,
	/// `available` does not cover what the order locks; a market buy needs some quote.
	InsufficientBalance,
	/// A post-only order would trade on arrival.
	WouldCross,
	/// The limit price is outside the market's price band around the reference price.
	PriceOutOfBand,
	/// The account already holds the market's maximum number of open orders.
	TooManyOpenOrders,
	/// A fill-or-kill order could not be filled completely.
	FokNotFilled,
	/// The input is agent-signed and the account has no grant for that agent; or an agent
	/// tried to revoke a key other than its own.
	UnknownAgent,
	/// The input is agent-signed and the grant expired: `timestamp >= expiry`.
	AgentExpired,
	/// The account already holds `MAX_AGENTS` live grants.
	TooManyAgents,
	/// An approval's expiry is not in `(timestamp, timestamp + MAX_AGENT_TTL_MS]`.
	InvalidAgentExpiry,
	/// An amend names no resting order of the account in that market.
	UnknownOrder,
	/// The market's reference price already satisfies the stop's trigger.
	StopWouldTrigger,
	/// The nonce is too far ahead of the record's `timestamp`: more than a day if the wallet
	/// signed it, more than an hour if an agent did. It is not used up.
	NonceTooFar,
}

/// Why an open order (or the unfilled rest of a new one) was cancelled. The variant names,
/// in camelCase, are the gateway's order `reason` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelReason {
	/// The owner cancelled it.
	User,
	/// IOC or market order: the rest does not rest.
	Unfilled,
	/// The order reached the matcher's `FillCap` with more crossing liquidity left.
	FillLimit,
	/// Cancelled to free funds for a withdraw request.
	Withdraw,
	/// Not emitted since 0.3: an emergency withdrawal no longer cancels orders, and they go with
	/// the next epoch. Up to 0.2 it cancelled those that locked the withdrawn asset. The variant
	/// stays for code that maps every reason to a wire value.
	Emergency,
	/// Self-trade prevention removed the resting order.
	SelfTrade,
	/// A stop failed a check after it was placed. The core reports that as
	/// `Output::StopRejected`, which carries the check; this is the order `reason` the wire
	/// shows for it.
	StopRejected,
}

/// One trade between a resting maker order and an incoming taker order, at the maker's
/// price. Each fee is paid in the asset its payer receives: the buyer's in base, the
/// seller's in quote. Its SCALE encoding is the `fills_root` leaf.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Fill {
	/// The market the trade happened in.
	pub market: MarketId,
	/// The market's base asset.
	pub base: AssetKind,
	/// The market's quote asset.
	pub quote: AssetKind,
	/// Id of the resting order.
	pub maker_order: OrderId,
	/// Id of the incoming order.
	pub taker_order: OrderId,
	/// Owner of the resting order.
	pub maker: AccountId,
	/// Owner of the incoming order.
	pub taker: AccountId,
	/// The incoming order's side.
	pub taker_side: Side,
	/// Trade price in ticks: the maker's limit price.
	pub price_ticks: u64,
	/// Traded quantity in lots.
	pub qty_lots: u64,
	/// Traded quantity in base units, before fees.
	pub base_amount: u128,
	/// Traded value in quote units, before fees.
	pub quote_amount: u128,
	/// The maker's fee, in the asset the maker receives (base or quote units).
	pub maker_fee: u128,
	/// The taker's fee, in the asset the taker receives (base or quote units).
	pub taker_fee: u128,
	/// The account both fees are paid to.
	pub fee_account: AccountId,
}

impl Fill {
	/// The account that bought base: the taker on a buy, else the maker.
	pub fn buyer(&self) -> AccountId {
		match self.taker_side {
			Side::Buy => self.taker,
			Side::Sell => self.maker,
		}
	}

	/// The account that sold base: the taker on a sell, else the maker.
	pub fn seller(&self) -> AccountId {
		match self.taker_side {
			Side::Buy => self.maker,
			Side::Sell => self.taker,
		}
	}

	/// The buyer's fee, in base units.
	pub(crate) fn buyer_fee(&self) -> u128 {
		match self.taker_side {
			Side::Buy => self.taker_fee,
			Side::Sell => self.maker_fee,
		}
	}

	/// The seller's fee, in quote units.
	pub(crate) fn seller_fee(&self) -> u128 {
		match self.taker_side {
			Side::Buy => self.maker_fee,
			Side::Sell => self.taker_fee,
		}
	}

	/// The six ledger changes this fill makes. Each asset sums to zero. `None` if an amount
	/// does not fit in `i128` or a fee exceeds what its payer receives.
	pub(crate) fn deltas(&self) -> Option<[(AccountId, AssetKind, i128); 6]> {
		let base = i128::try_from(self.base_amount).ok()?;
		let quote = i128::try_from(self.quote_amount).ok()?;
		let buyer_fee = i128::try_from(self.buyer_fee()).ok()?;
		let seller_fee = i128::try_from(self.seller_fee()).ok()?;
		if buyer_fee > base || seller_fee > quote {
			return None;
		}
		Some([
			(self.buyer(), self.base, base - buyer_fee),
			(self.buyer(), self.quote, -quote),
			(self.seller(), self.base, -base),
			(self.seller(), self.quote, quote - seller_fee),
			(self.fee_account, self.base, buyer_fee),
			(self.fee_account, self.quote, seller_fee),
		])
	}
}

/// One event the core emits while applying a record. A record yields zero or more outputs,
/// in the order they happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
	/// An order passed its checks and its funds are locked; matching follows.
	OrderAccepted {
		/// The id the core assigned to the order.
		order_id: OrderId,
		/// The order's owner.
		account: AccountId,
		/// The market the order trades in.
		market: MarketId,
		/// Buy or sell.
		side: Side,
		/// Limit price in ticks; 0 for a market order.
		price_ticks: u64,
		/// Ordered quantity in lots.
		qty_lots: u64,
		/// The nonce the order was signed with. The gateway and the UI name orders by nonce;
		/// later outputs name them by `order_id`.
		nonce: u64,
	},
	/// An order (or a stop at placement) failed a check; nothing changed but, after the
	/// signer check, its nonce.
	OrderRejected {
		/// The account that signed the order.
		account: AccountId,
		/// The order's nonce.
		nonce: u64,
		/// The check that failed.
		reason: RejectReason,
	},
	/// One trade between a resting and an incoming order.
	Fill(Fill),
	/// The unfilled rest of an accepted order is now on the book.
	OrderRested {
		/// The order's id.
		order_id: OrderId,
		/// Unfilled quantity now on the book, in lots.
		remaining_lots: u64,
	},
	/// An open order, or the unfilled rest of a new one, was removed and its lock released.
	OrderCancelled {
		/// The order's id.
		order_id: OrderId,
		/// The order's owner.
		account: AccountId,
		/// The order's market.
		market: MarketId,
		/// Quantity left unfilled when it was cancelled, in lots.
		remaining_lots: u64,
		/// Why it was cancelled.
		reason: CancelReason,
	},
	/// No open order of this account in this market matches the target (`reason: None`); a
	/// cancel-all's nonce was used (`None`) or is too far ahead (`Some(NonceTooFar)`); or the
	/// agent signer has no live grant (`Some(UnknownAgent)` or `Some(AgentExpired)`).
	CancelRejected {
		/// The account that asked for the cancel.
		account: AccountId,
		/// What the cancel named.
		target: CancelTarget,
		/// The check that failed, or `None` when nothing matched or the nonce was used.
		reason: Option<RejectReason>,
	},
	/// The answer for the next batch. `paid == 0` rejects the request.
	WithdrawAnswered {
		/// The withdraw request's id.
		id: WithdrawId,
		/// The account that asked to withdraw.
		account: AccountId,
		/// The asset asked for.
		asset: AssetKind,
		/// Amount asked for, in the asset's units.
		requested: u128,
		/// Amount paid out, in the asset's units; 0 rejects the request.
		paid: u128,
	},
	/// A new epoch began: every open order and unsettled change is gone.
	EpochReset {
		/// The new epoch.
		epoch: Epoch,
	},
	/// A cancel-all removed `count` open orders of `account` (in `market`, or in every
	/// market when `None`).
	CancelledAll {
		/// The account whose orders were cancelled.
		account: AccountId,
		/// The market cancelled in, or `None` for every market.
		market: Option<MarketId>,
		/// Number of open orders removed.
		count: u32,
	},
	/// `account` approved `agent_id` until `expiry`, or replaced its expiry.
	AgentApproved {
		/// The account granting the agent.
		account: AccountId,
		/// The agent's key id.
		agent_id: AgentId,
		/// When the grant ends, in Unix ms.
		expiry: Timestamp,
	},
	/// `account` no longer has a grant for `agent_id` (also when it had none).
	AgentRevoked {
		/// The account that revoked the grant.
		account: AccountId,
		/// The agent's key id.
		agent_id: AgentId,
	},
	/// An `ApproveAgent` or `RevokeAgent` was refused and changed nothing but, after the
	/// signer check, its nonce.
	AgentRejected {
		/// The account the input was for.
		account: AccountId,
		/// The agent's key id the input named.
		agent_id: AgentId,
		/// The input's nonce.
		nonce: u64,
		/// The check that failed.
		reason: RejectReason,
	},
	/// An amend took effect: order `order_id` now asks for `qty_lots` at `price_ticks`.
	/// `kept_priority` is true for a reduction in place, which emits nothing else. Otherwise
	/// the order went through matching again as a taker, and the fills, self-trade cancels,
	/// and its `OrderRested` (or `OrderCancelled` at the fill limit) follow, as for a new
	/// order; no `OrderRested` means it filled whole.
	Amended {
		/// The amended order's id.
		order_id: OrderId,
		/// The order's owner.
		account: AccountId,
		/// The order's market.
		market: MarketId,
		/// The new limit price, in ticks.
		price_ticks: u64,
		/// The new quantity, in lots.
		qty_lots: u64,
		/// True if the order kept its place in the queue.
		kept_priority: bool,
	},
	/// An `Amend` was refused. The order is unchanged; after the signer check, the amend's
	/// nonce is spent.
	AmendRejected {
		/// The account that sent the amend.
		account: AccountId,
		/// The market the amend named.
		market: MarketId,
		/// The nonce of the order the amend named.
		order_nonce: u64,
		/// The amend's own nonce.
		nonce: u64,
		/// The check that failed.
		reason: RejectReason,
	},
	/// A stop order is pending and holds `stop.locked`. A refused `PlaceStop` is an
	/// `OrderRejected` instead.
	StopPlaced {
		/// The pending stop.
		stop: Stop,
	},
	/// A pending or queued stop is gone and its lock released: its owner cancelled it
	/// (`User`), or the core did to free funds (`Withdraw`).
	StopCancelled {
		/// The stop's id.
		stop_id: OrderId,
		/// The stop's owner.
		account: AccountId,
		/// The stop's market.
		market: MarketId,
		/// Why it was cancelled: `User` or `Withdraw`.
		reason: CancelReason,
	},
	/// A pending or queued stop failed a check after it was placed, so it is gone and its
	/// lock released: its market was disabled (`MarketDisabled`), or a check failed when it
	/// triggered.
	StopRejected {
		/// The stop's id.
		stop_id: OrderId,
		/// The stop's owner.
		account: AccountId,
		/// The stop's market.
		market: MarketId,
		/// The check that failed.
		reason: RejectReason,
	},
	/// A triggered stop passed its checks and now runs as an order under the same id and
	/// nonce: a GTC limit order for a stop-limit, an IOC market order for a stop-market. Its
	/// `OrderAccepted` follows, then its fills and order updates, as for a placed order. A
	/// stop that fails a check when it runs is a `StopRejected` alone.
	StopTriggered {
		/// The stop's id, which the resulting order keeps.
		stop_id: OrderId,
	},
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::collections::BTreeMap;

	fn fill(taker_side: Side) -> Fill {
		Fill {
			market: 0,
			base: AssetKind::Asset(1),
			quote: AssetKind::Native,
			maker_order: 1,
			taker_order: 2,
			maker: AccountId([1; 20]),
			taker: AccountId([2; 20]),
			taker_side,
			price_ticks: 50,
			qty_lots: 2,
			base_amount: 200,
			quote_amount: 1_000,
			maker_fee: 1,
			taker_fee: 3,
			fee_account: AccountId([9; 20]),
		}
	}

	#[test]
	fn roles_follow_the_taker_side() {
		let buy = fill(Side::Buy);
		assert_eq!(
			(buy.buyer(), buy.seller()),
			(AccountId([2; 20]), AccountId([1; 20]))
		);
		assert_eq!((buy.buyer_fee(), buy.seller_fee()), (3, 1));
		let sell = fill(Side::Sell);
		assert_eq!(
			(sell.buyer(), sell.seller()),
			(AccountId([1; 20]), AccountId([2; 20]))
		);
		assert_eq!((sell.buyer_fee(), sell.seller_fee()), (1, 3));
	}

	#[test]
	fn deltas_conserve_each_asset() {
		for side in [Side::Buy, Side::Sell] {
			let deltas = fill(side).deltas().unwrap();
			let mut sums: BTreeMap<AssetKind, i128> = BTreeMap::new();
			for (_, asset, amount) in deltas {
				*sums.entry(asset).or_default() += amount;
			}
			assert!(sums.values().all(|s| *s == 0));
		}
		let buy = fill(Side::Buy).deltas().unwrap();
		assert_eq!(buy[0], (AccountId([2; 20]), AssetKind::Asset(1), 197));
		assert_eq!(buy[3], (AccountId([1; 20]), AssetKind::Native, 999));
	}

	#[test]
	fn deltas_reject_oversized_amounts() {
		let mut f = fill(Side::Buy);
		f.base_amount = u128::MAX;
		assert_eq!(f.deltas(), None);
		let mut f = fill(Side::Buy);
		f.taker_fee = 201;
		assert_eq!(f.deltas(), None);
	}
}
