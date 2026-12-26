//! What a user may ask the matcher for. The gateway checked the signature and recovered the
//! account; the ledger checked the signer, the nonce, and the expiry.

use crate::{AccountId, OrderId, OrderKind, Side, Signer, StopKind, TimeInForce, Timestamp};
use clob_primitives::MarketId;
use scale_codec::{Decode, Encode};

/// Which order a cancel targets: by order id or by the nonce it was placed with.
/// The signed EIP-712 `Cancel` names the nonce.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub enum CancelTarget {
	/// The order id.
	Id(OrderId),
	/// The nonce the order or stop was placed with.
	Nonce(u64),
}

/// A signed order, after the gateway recovered `account` from its signature. The fields are
/// the EIP-712 `Order`, in the same order and as signed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PlaceOrder {
	/// The account that owns the order.
	pub account: AccountId,
	/// The market the order trades in.
	pub market: MarketId,
	/// Buy or sell of the base asset.
	pub side: Side,
	/// Limit or market.
	pub kind: OrderKind,
	/// A market order may be GTC or IOC (it never rests either way), but not post-only.
	pub tif: TimeInForce,
	/// Limit price in ticks, never 0; exactly 0 for a market order.
	pub price_ticks: u64,
	/// Quantity in lots of the base asset, never 0.
	pub qty_lots: u64,
	/// Replay-protection nonce, consumed on placement; unique per account.
	pub nonce: u64,
	/// Unix milliseconds, as signed, like the record's `timestamp`. The order may be placed
	/// while `timestamp < expiry`. It bounds the signature's validity; a resting order does
	/// not expire.
	pub expiry: Timestamp,
	/// Not part of the signed message: who signed it.
	pub signer: Signer,
}

/// A signed cancel of one of `account`'s open orders in `market`. Cancels use no nonce:
/// replaying one finds nothing left to cancel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct CancelOrder {
	/// The account that owns the order.
	pub account: AccountId,
	/// The market the order rests in.
	pub market: MarketId,
	/// The order or stop to cancel.
	pub target: CancelTarget,
	/// Not part of the signed message: who signed it.
	pub signer: Signer,
}

/// A signed cancel of all of `account`'s open orders, in `market` or in every market
/// (`None`). `nonce` is signed and consumed like an order's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct CancelAll {
	/// The account whose orders are cancelled.
	pub account: AccountId,
	/// The market to clear, or `None` for every market.
	pub market: Option<MarketId>,
	/// Replay-protection nonce, consumed like an order's.
	pub nonce: u64,
	/// Not part of the signed message: who signed it.
	pub signer: Signer,
}

/// A signed change of one of `account`'s resting orders in `market`, named by the nonce it
/// was placed with, like a `Cancel`. The fields are the EIP-712 `Amend`, in the same order
/// and as signed. `nonce` is the amend's own and is consumed like an order's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Amend {
	/// The account that owns the order.
	pub account: AccountId,
	/// The market the order rests in.
	pub market: MarketId,
	/// The nonce the target order was placed with.
	pub order_nonce: u64,
	/// The new limit price in ticks, never 0. The order's current price leaves it in place.
	pub price_ticks: u64,
	/// The new remaining quantity in lots, never 0.
	pub qty_lots: u64,
	/// The amend's own replay-protection nonce, consumed like an order's.
	pub nonce: u64,
	/// Unix milliseconds, as signed. The amend applies while `timestamp < expiry`.
	pub expiry: Timestamp,
	/// Not part of the signed message: who signed it.
	pub signer: Signer,
}

/// A signed stop order: it waits off the book until the market trades at `trigger_ticks` or
/// beyond (at or above for a buy, at or below for a sell), then runs as an order. The fields
/// are the EIP-712 `StopOrder`, in the same order and as signed (`kind` is its `orderType`).
/// `nonce` is consumed like an order's, and names the stop in a `Cancel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct PlaceStop {
	/// The account that owns the stop.
	pub account: AccountId,
	/// The market the stop trades in.
	pub market: MarketId,
	/// Buy or sell of the base asset.
	pub side: Side,
	/// Stop-limit or stop-market.
	pub kind: StopKind,
	/// The price in ticks that triggers the stop, never 0.
	pub trigger_ticks: u64,
	/// The limit price of a stop-limit, never 0; exactly 0 for a stop-market.
	pub price_ticks: u64,
	/// Quantity in lots of the base asset, never 0.
	pub qty_lots: u64,
	/// Replay-protection nonce, consumed on placement; names the stop in a cancel.
	pub nonce: u64,
	/// Unix milliseconds, as signed. The stop may be placed while `timestamp < expiry`; a
	/// pending stop does not expire.
	pub expiry: Timestamp,
	/// Not part of the signed message: who signed it.
	pub signer: Signer,
}
