use scale_codec::{Decode, Encode};

/// A 20-byte Ethereum-style account. It encodes (20 raw bytes) and orders (bytewise) exactly
/// like the runtime's `AccountId20`, so batches sorted here are sorted for the pallet too.
#[derive(
	Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Encode, Decode
)]
pub struct AccountId(
	/// The account's 20 bytes.
	pub [u8; 20],
);

/// Engine-assigned order id: the `seq` of the journal record that placed the order.
pub type OrderId = u64;

/// Milliseconds since the Unix epoch, carried in each journal record. The core never
/// reads a clock.
pub type Timestamp = u64;

/// An agent key's id: `keccak256` of its 65-byte uncompressed SEC1 P-256 public key. The
/// gateway derives it; the core only compares it.
pub type AgentId = [u8; 32];

/// An agent's 65-byte uncompressed SEC1 P-256 public key (`0x04 || x || y`). The core keeps it
/// beside the grant so the read model can name the key; it never parses or hashes it.
pub type AgentKey = [u8; 65];

/// Who signed a user input for its `account`: the account's own wallet, or an agent key the
/// account approved. The gateway checks the signature; the core checks the agent's grant when
/// it applies the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub enum Signer {
	/// The wallet signature recovered to `account`.
	Account,
	/// An agent key with this id signed.
	Agent(AgentId),
}

/// The side of an order. The SCALE variant order is the EIP-712 `side` encoding (0 buy,
/// 1 sell). Ordered (buy first) only so it can be part of the stop trigger index's key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Encode, Decode)]
pub enum Side {
	/// Buys base with quote.
	Buy,
	/// Sells base for quote.
	Sell,
}

impl Side {
	/// The other side.
	pub fn opposite(self) -> Side {
		match self {
			Side::Buy => Side::Sell,
			Side::Sell => Side::Buy,
		}
	}
}

/// How long an order may rest. `Ioc` orders and market orders never rest. The SCALE variant
/// order is the EIP-712 `tif` encoding (0 GTC, 1 IOC, 2 post-only, 3 FOK).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub enum TimeInForce {
	/// Good till cancelled: the unfilled rest goes on the book.
	Gtc,
	/// Immediate or cancel: the unfilled rest is cancelled.
	Ioc,
	/// Rests without taking: rejected if it would cross the book.
	PostOnly,
	/// Fill or kill: fills completely on arrival or is rejected; never rests.
	Fok,
}

/// How an order is priced. The SCALE variant order is the EIP-712 `orderType` encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub enum OrderKind {
	/// Trades at `price_ticks` or better; the unfilled rest follows the TIF.
	Limit,
	/// `price_ticks` is 0, so the order names no limit: it takes the best opposite prices,
	/// stopping only at the market's price band if one is set, and never rests, whatever its TIF (post-only is rejected). A market buy spends
	/// at most the buyer's available quote.
	Market,
}

/// What a stop order becomes when it triggers. The SCALE variant order is the EIP-712
/// `StopOrder.orderType` encoding (0 stop-limit, 1 stop-market).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub enum StopKind {
	/// A GTC limit order at the stop's `price_ticks`.
	Limit,
	/// An IOC market order; the stop's `price_ticks` is 0.
	Market,
}

#[cfg(test)]
mod tests {
	use super::*;
	use scale_codec::{Decode, Encode};

	#[test]
	fn account_encodes_as_raw_bytes_and_orders_bytewise() {
		let a = AccountId([1; 20]);
		assert_eq!(a.encode(), vec![1u8; 20]);
		assert_eq!(AccountId::decode(&mut &a.encode()[..]), Ok(a));
		let mut low = [0u8; 20];
		low[19] = 9;
		let mut high = [0u8; 20];
		high[0] = 1;
		assert!(AccountId(low) < AccountId(high));
	}

	#[test]
	fn opposite_side() {
		assert_eq!(Side::Buy.opposite(), Side::Sell);
		assert_eq!(Side::Sell.opposite(), Side::Buy);
	}

	#[test]
	fn time_in_force_indices_are_the_eip712_encoding() {
		let indices: Vec<u8> = [
			TimeInForce::Gtc,
			TimeInForce::Ioc,
			TimeInForce::PostOnly,
			TimeInForce::Fok,
		]
		.iter()
		.map(|tif| tif.encode()[0])
		.collect();
		assert_eq!(indices, vec![0, 1, 2, 3]);
		assert_eq!(Side::Buy.encode(), vec![0]);
		assert_eq!(OrderKind::Market.encode(), vec![1]);
		assert_eq!(StopKind::Limit.encode(), vec![0]);
		assert_eq!(StopKind::Market.encode(), vec![1]);
		assert!(Side::Buy < Side::Sell);
	}
}
