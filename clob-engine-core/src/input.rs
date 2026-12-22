//! Journal records. Every input the core reacts to is a `Record` with a `seq` and a
//! `timestamp`, so replaying the journal reproduces every decision.

use crate::{
	AccountId, AgentId, AgentKey, OrderId, OrderKind, Side, Signer, StopKind, TimeInForce,
	Timestamp,
};
use clob_primitives::{AssetKind, BatchId, Epoch, MarketConfig, MarketId, Seq, WithdrawId};
use scale_codec::{Decode, Encode};

/// One journal record. Its SCALE encoding is the journal payload and the `inputs_root` leaf.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Record {
	/// Journal sequence number, strictly increasing by one per record.
	pub seq: Seq,
	/// Unix milliseconds assigned when the record was sequenced.
	pub timestamp: Timestamp,
	/// What happened.
	pub input: Input,
}

/// The on-chain pallet's `Mode` without the draining deadline, which the engine does not need.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub enum EngineMode {
	/// Normal trading: orders are accepted and matched.
	#[default]
	Active,
	/// Winding down before a freeze: no new orders; cancels and withdrawals still work.
	Draining,
	/// Halted until `Unfrozen`: no trading; accounts exit through emergency withdrawals.
	Frozen,
}

/// Which order a cancel targets: by engine order id or by the nonce it was placed with.
/// The signed EIP-712 `Cancel` names the nonce.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub enum CancelTarget {
	/// The engine-assigned order id.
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

/// A wallet-signed approval of an agent key for `account`, valid while
/// `timestamp < expiry`. Only the wallet may sign it, so it carries no signer. `nonce` is
/// consumed like an order's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct ApproveAgent {
	/// The account granting the agent.
	pub account: AccountId,
	/// 1 is P-256; the gateway refuses any other value.
	pub key_type: u8,
	/// The agent's id: `keccak256` of `agent_key`.
	pub agent_id: AgentId,
	/// Unix milliseconds, at most `MAX_AGENT_TTL_MS` after the record's timestamp.
	pub expiry: Timestamp,
	/// Replay-protection nonce, consumed like an order's.
	pub nonce: u64,
	/// The key `agent_id` hashes (`keccak256`). The gateway derives one from the other.
	pub agent_key: AgentKey,
}

/// Removes `account`'s grant for `agent_id`. Signed by the account, or by that agent itself.
/// `nonce` is consumed like an order's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct RevokeAgent {
	/// The account whose grant is removed.
	pub account: AccountId,
	/// The agent to revoke.
	pub agent_id: AgentId,
	/// Replay-protection nonce, consumed like an order's.
	pub nonce: u64,
	/// Not part of the signed message: who signed it, the account or the agent.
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

/// What the core reacts to. Chain inputs mirror the on-chain pallet's events from finalized
/// blocks; user inputs come from the gateway after signature checks and carry the
/// recovered account. Variants are only ever appended: the index is the journal format.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub enum Input {
	/// A treasury-funded market was listed; the treasury is credited with the funding.
	MarketCreated {
		/// The new market's id.
		id: MarketId,
		/// Assets, tick and lot sizes, fees, bands, and limits.
		config: MarketConfig,
		/// Reference price in ticks until the first trade, never 0.
		initial_price_ticks: u64,
		/// Base units the treasury funded the market with.
		base_amount: u128,
		/// Quote units the treasury funded the market with.
		quote_amount: u128,
		/// Base units credited to the treasury's ledger, at most `base_amount`.
		base_credited: u128,
		/// Quote units credited to the treasury's ledger, at most `quote_amount`.
		quote_credited: u128,
	},
	/// A market's fees, bands, limits, or `enabled` flag changed; its units may not. Before
	/// removing a price band, disable the market: that drops its waiting stops. A stop-market
	/// that is still waiting would run with no limit on its price.
	MarketUpdated {
		/// The market.
		id: MarketId,
		/// The new configuration.
		config: MarketConfig,
	},
	/// An account deposited funds on chain.
	Deposited {
		/// The depositor.
		who: AccountId,
		/// The deposited asset.
		asset: AssetKind,
		/// Amount in the asset's base units.
		amount: u128,
	},
	/// The exchange mode changed.
	ModeChanged {
		/// The new mode.
		mode: EngineMode,
	},
	/// The treasury account was set.
	TreasurySet {
		/// The new treasury.
		account: AccountId,
	},
	/// The fee account was set.
	FeeAccountSet {
		/// The new fee account.
		account: AccountId,
	},
	/// Places an order; a user input.
	PlaceOrder(PlaceOrder),
	/// Cancels one order or stop; a user input.
	CancelOrder(CancelOrder),
	/// An account asked to withdraw; the engine answers with the amount it can pay.
	WithdrawRequested {
		/// The request id.
		id: WithdrawId,
		/// The requesting account.
		who: AccountId,
		/// The asset to withdraw.
		asset: AssetKind,
		/// Requested amount in the asset's base units.
		amount: u128,
	},
	/// The pallet paid out a request the engine answered with a non-zero amount.
	Withdrawn {
		/// The request id.
		id: WithdrawId,
	},
	/// The pallet's payout failed and it credited the `Ledger` back.
	WithdrawFailed {
		/// The request id.
		id: WithdrawId,
	},
	/// While frozen, an account withdrew its whole on-chain balance of an asset directly.
	EmergencyWithdrawn {
		/// The withdrawing account.
		who: AccountId,
		/// The withdrawn asset.
		asset: AssetKind,
		/// Amount paid out, in the asset's base units.
		amount: u128,
	},
	/// `unfreeze` started `epoch`. `ledger` is every non-zero `Ledger` entry, strictly sorted
	/// by `(account, asset)`, exactly as of the `Unfrozen` event: the parent block's `Ledger`
	/// plus that block's `Ledger`-changing events before `Unfrozen`, not the state at the end
	/// of the block. Events after `Unfrozen` in that block (a `deposit` or `create_market`,
	/// allowed at once) are separate records after this one and apply on top; an end-of-block
	/// `Ledger` would count them twice. The chain watcher builds it.
	Unfrozen {
		/// The new epoch.
		epoch: Epoch,
		/// `(account, asset, amount)` entries, amounts in the asset's base units.
		ledger: Vec<(AccountId, AssetKind, u128)>,
	},
	/// Marks finalized block `number`; exactly `inputs` chain inputs of that block follow it
	/// (other records may interleave). Journalled only for blocks with inputs and for
	/// checkpoints.
	ChainBlock {
		/// Block number.
		number: u32,
		/// Block hash.
		hash: [u8; 32],
		/// Block timestamp, Unix milliseconds.
		timestamp_ms: u64,
		/// How many chain inputs of this block follow.
		inputs: u32,
	},
	/// The pallet rejected a withdraw request (a zero answer settled). The core ignores it.
	WithdrawRejected {
		/// The request id.
		id: WithdrawId,
	},
	/// A batch settled on chain. The core ignores it.
	BatchSettled {
		/// The epoch the batch belongs to.
		epoch: Epoch,
		/// The batch id.
		batch_id: BatchId,
		/// The last journal `seq` the batch covers.
		seq_end: Seq,
	},
	/// Cancels all of an account's open orders; a user input like `CancelOrder`.
	CancelAll(CancelAll),
	/// Approves an agent key for an account; a user input.
	ApproveAgent(ApproveAgent),
	/// Revokes an agent key; a user input.
	RevokeAgent(RevokeAgent),
	/// Changes the price or quantity of a resting order; a user input.
	Amend(Amend),
	/// Places a stop order; a user input.
	PlaceStop(PlaceStop),
	/// Runs the triggered stop at the head of the queue as an order. The sequencer appends
	/// them in bounded turns between other records while `Engine::has_triggered` and the
	/// exchange is active; it comes from neither the gateway nor the chain. With an empty
	/// queue, or while the exchange is not active, it changes nothing.
	RunTriggeredStop,
}

impl Input {
	/// Whether this is one of a finalized block's chain inputs, which a `ChainBlock` marker
	/// counts. The gateway's `PlaceOrder`, `CancelOrder`, `CancelAll`, `ApproveAgent`,
	/// `RevokeAgent`, `Amend`, and `PlaceStop` are not, and nor are the sequencer's
	/// `RunTriggeredStop` and the marker itself; every other variant is.
	pub fn is_chain(&self) -> bool {
		match self {
			Input::PlaceOrder(_)
			| Input::CancelOrder(_)
			| Input::CancelAll(_)
			| Input::ApproveAgent(_)
			| Input::RevokeAgent(_)
			| Input::Amend(_)
			| Input::PlaceStop(_)
			| Input::RunTriggeredStop
			| Input::ChainBlock { .. } => false,
			Input::MarketCreated { .. }
			| Input::MarketUpdated { .. }
			| Input::Deposited { .. }
			| Input::ModeChanged { .. }
			| Input::TreasurySet { .. }
			| Input::FeeAccountSet { .. }
			| Input::WithdrawRequested { .. }
			| Input::Withdrawn { .. }
			| Input::WithdrawFailed { .. }
			| Input::EmergencyWithdrawn { .. }
			| Input::Unfrozen { .. }
			| Input::WithdrawRejected { .. }
			| Input::BatchSettled { .. } => true,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{OrderKind, Side, TimeInForce};
	use clob_primitives::AssetKind;

	fn approve() -> ApproveAgent {
		ApproveAgent {
			account: AccountId([1; 20]),
			key_type: 1,
			agent_id: [2; 32],
			expiry: 9,
			nonce: 3,
			agent_key: [4; 65],
		}
	}

	fn amend(signer: Signer) -> Amend {
		Amend {
			account: AccountId([1; 20]),
			market: 3,
			order_nonce: 5,
			price_ticks: 6,
			qty_lots: 7,
			nonce: 8,
			expiry: 9,
			signer,
		}
	}

	fn stop(signer: Signer) -> PlaceStop {
		PlaceStop {
			account: AccountId([1; 20]),
			market: 3,
			side: Side::Sell,
			kind: StopKind::Market,
			trigger_ticks: 5,
			price_ticks: 6,
			qty_lots: 7,
			nonce: 8,
			expiry: 9,
			signer,
		}
	}

	fn revoke(signer: Signer) -> RevokeAgent {
		RevokeAgent {
			account: AccountId([1; 20]),
			agent_id: [2; 32],
			nonce: 4,
			signer,
		}
	}

	#[test]
	fn record_codec_roundtrip() {
		let record = Record {
			seq: 7,
			timestamp: 1_700_000_000_000,
			input: Input::Deposited {
				who: AccountId([3; 20]),
				asset: AssetKind::Asset(9),
				amount: 42,
			},
		};
		let decoded = Record::decode(&mut &record.encode()[..]).unwrap();
		assert_eq!(decoded, record);
	}

	#[test]
	fn is_chain_excludes_user_inputs_and_markers() {
		let who = AccountId([1; 20]);
		let order = PlaceOrder {
			account: who,
			market: 0,
			side: Side::Buy,
			kind: OrderKind::Limit,
			tif: TimeInForce::Gtc,
			price_ticks: 1,
			qty_lots: 1,
			nonce: 1,
			expiry: 1,
			signer: Signer::Account,
		};
		let cancel = CancelOrder {
			account: who,
			market: 0,
			target: CancelTarget::Nonce(1),
			signer: Signer::Account,
		};
		let marker = Input::ChainBlock {
			number: 1,
			hash: [0; 32],
			timestamp_ms: 0,
			inputs: 0,
		};
		let cancel_all = Input::CancelAll(CancelAll {
			account: who,
			market: None,
			nonce: 1,
			signer: Signer::Account,
		});
		for user in [
			Input::PlaceOrder(order),
			Input::CancelOrder(cancel),
			cancel_all,
			marker,
			Input::ApproveAgent(approve()),
			Input::RevokeAgent(revoke(Signer::Account)),
			Input::Amend(amend(Signer::Account)),
			Input::PlaceStop(stop(Signer::Account)),
			Input::RunTriggeredStop,
		] {
			assert!(!user.is_chain(), "{user:?}");
		}
		let config = MarketConfig {
			band_up_bps: 1_000,
			band_down_bps: 1_000,
			max_open_orders: 200,
			base: AssetKind::Asset(1),
			quote: AssetKind::Native,
			tick_size: 1,
			lot_size: 1,
			maker_fee_bps: 0,
			taker_fee_bps: 0,
			enabled: true,
		};
		let chain = [
			Input::MarketCreated {
				id: 0,
				config,
				initial_price_ticks: 1,
				base_amount: 0,
				quote_amount: 0,
				base_credited: 0,
				quote_credited: 0,
			},
			Input::MarketUpdated { id: 0, config },
			Input::Deposited {
				who,
				asset: AssetKind::Native,
				amount: 1,
			},
			Input::ModeChanged {
				mode: EngineMode::Draining,
			},
			Input::TreasurySet { account: who },
			Input::FeeAccountSet { account: who },
			Input::WithdrawRequested {
				id: 0,
				who,
				asset: AssetKind::Native,
				amount: 1,
			},
			Input::Withdrawn { id: 0 },
			Input::WithdrawFailed { id: 0 },
			Input::EmergencyWithdrawn {
				who,
				asset: AssetKind::Native,
				amount: 1,
			},
			Input::Unfrozen {
				epoch: 1,
				ledger: vec![],
			},
			Input::WithdrawRejected { id: 0 },
			Input::BatchSettled {
				epoch: 0,
				batch_id: 1,
				seq_end: 1,
			},
		];
		for input in chain {
			assert!(input.is_chain(), "{input:?}");
		}
	}

	#[test]
	fn input_variant_indices_are_the_journal_format() {
		let who = AccountId([1; 20]);
		let approve = approve();
		let revoke = revoke(Signer::Agent([2; 32]));
		let config = MarketConfig {
			band_up_bps: 1,
			band_down_bps: 1,
			max_open_orders: 1,
			base: AssetKind::Asset(1),
			quote: AssetKind::Native,
			tick_size: 1,
			lot_size: 1,
			maker_fee_bps: 0,
			taker_fee_bps: 0,
			enabled: true,
		};
		let order = PlaceOrder {
			account: who,
			market: 0,
			side: Side::Buy,
			kind: OrderKind::Limit,
			tif: TimeInForce::Gtc,
			price_ticks: 1,
			qty_lots: 1,
			nonce: 1,
			expiry: 1,
			signer: Signer::Account,
		};
		let inputs = [
			Input::MarketCreated {
				id: 0,
				config,
				initial_price_ticks: 1,
				base_amount: 0,
				quote_amount: 0,
				base_credited: 0,
				quote_credited: 0,
			},
			Input::MarketUpdated { id: 0, config },
			Input::Deposited {
				who,
				asset: AssetKind::Native,
				amount: 1,
			},
			Input::ModeChanged {
				mode: EngineMode::Active,
			},
			Input::TreasurySet { account: who },
			Input::FeeAccountSet { account: who },
			Input::PlaceOrder(order),
			Input::CancelOrder(CancelOrder {
				account: who,
				market: 0,
				target: CancelTarget::Id(1),
				signer: Signer::Account,
			}),
			Input::WithdrawRequested {
				id: 0,
				who,
				asset: AssetKind::Native,
				amount: 1,
			},
			Input::Withdrawn { id: 0 },
			Input::WithdrawFailed { id: 0 },
			Input::EmergencyWithdrawn {
				who,
				asset: AssetKind::Native,
				amount: 1,
			},
			Input::Unfrozen {
				epoch: 1,
				ledger: vec![],
			},
			Input::ChainBlock {
				number: 1,
				hash: [0; 32],
				timestamp_ms: 0,
				inputs: 0,
			},
			Input::WithdrawRejected { id: 0 },
			Input::BatchSettled {
				epoch: 0,
				batch_id: 1,
				seq_end: 1,
			},
			Input::CancelAll(CancelAll {
				account: who,
				market: None,
				nonce: 1,
				signer: Signer::Account,
			}),
			Input::ApproveAgent(approve),
			Input::RevokeAgent(revoke),
			Input::Amend(amend(Signer::Account)),
			Input::PlaceStop(stop(Signer::Account)),
			Input::RunTriggeredStop,
		];
		let indices: Vec<u8> = inputs.iter().map(|input| input.encode()[0]).collect();
		assert_eq!(indices, (0..=21).collect::<Vec<u8>>());
	}

	#[test]
	fn cancel_all_roundtrips_with_golden_bytes() {
		let all = Input::CancelAll(CancelAll {
			account: AccountId([7; 20]),
			market: Some(3),
			nonce: 5,
			signer: Signer::Account,
		});
		let mut expected = vec![16u8];
		expected.extend_from_slice(&[7; 20]);
		expected.extend_from_slice(&[1, 3, 0, 0, 0]);
		expected.extend_from_slice(&5u64.to_le_bytes());
		expected.push(0);
		assert_eq!(all.encode(), expected);
		assert_eq!(Input::decode(&mut &expected[..]), Ok(all));
		let none = CancelAll {
			account: AccountId([7; 20]),
			market: None,
			nonce: 5,
			signer: Signer::Agent([8; 32]),
		};
		assert_eq!(CancelAll::decode(&mut &none.encode()[..]), Ok(none));
		assert_eq!(none.encode()[20], 0);
	}

	#[test]
	fn agent_inputs_roundtrip_with_golden_bytes() {
		let mut expected = vec![17u8];
		expected.extend_from_slice(&[1; 20]);
		expected.push(1);
		expected.extend_from_slice(&[2; 32]);
		expected.extend_from_slice(&9u64.to_le_bytes());
		expected.extend_from_slice(&3u64.to_le_bytes());
		expected.extend_from_slice(&[4; 65]);
		let input = Input::ApproveAgent(approve());
		assert_eq!(input.encode(), expected);
		assert_eq!(Input::decode(&mut &expected[..]), Ok(input));

		let mut expected = vec![18u8];
		expected.extend_from_slice(&[1; 20]);
		expected.extend_from_slice(&[2; 32]);
		expected.extend_from_slice(&4u64.to_le_bytes());
		expected.push(1);
		expected.extend_from_slice(&[5; 32]);
		let input = Input::RevokeAgent(revoke(Signer::Agent([5; 32])));
		assert_eq!(input.encode(), expected);
		assert_eq!(Input::decode(&mut &expected[..]), Ok(input));
		assert_eq!(Signer::Account.encode(), vec![0]);
	}

	#[test]
	fn amend_roundtrips_with_golden_bytes() {
		let mut expected = vec![19u8];
		expected.extend_from_slice(&[1; 20]);
		expected.extend_from_slice(&3u32.to_le_bytes());
		for field in [5u64, 6, 7, 8, 9] {
			expected.extend_from_slice(&field.to_le_bytes());
		}
		expected.push(1);
		expected.extend_from_slice(&[5; 32]);
		let input = Input::Amend(amend(Signer::Agent([5; 32])));
		assert_eq!(input.encode(), expected);
		assert_eq!(Input::decode(&mut &expected[..]), Ok(input));
	}

	#[test]
	fn place_stop_roundtrips_with_golden_bytes() {
		let mut expected = vec![20u8];
		expected.extend_from_slice(&[1; 20]);
		expected.extend_from_slice(&3u32.to_le_bytes());
		// Sell, stop-market.
		expected.extend_from_slice(&[1, 1]);
		for field in [5u64, 6, 7, 8, 9] {
			expected.extend_from_slice(&field.to_le_bytes());
		}
		expected.push(1);
		expected.extend_from_slice(&[5; 32]);
		let input = Input::PlaceStop(stop(Signer::Agent([5; 32])));
		assert_eq!(input.encode(), expected);
		assert_eq!(Input::decode(&mut &expected[..]), Ok(input));
	}

	#[test]
	fn run_triggered_stop_roundtrips_with_golden_bytes() {
		// No payload: the variant index is the whole input.
		assert_eq!(Input::RunTriggeredStop.encode(), vec![21u8]);
		assert_eq!(Input::decode(&mut &[21u8][..]), Ok(Input::RunTriggeredStop));
		let record = Record {
			seq: 2,
			timestamp: 3,
			input: Input::RunTriggeredStop,
		};
		let mut expected = 2u64.to_le_bytes().to_vec();
		expected.extend_from_slice(&3u64.to_le_bytes());
		expected.push(21);
		assert_eq!(record.encode(), expected);
		assert_eq!(Record::decode(&mut &expected[..]), Ok(record));
	}
}
