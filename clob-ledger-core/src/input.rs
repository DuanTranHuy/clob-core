//! Journal records. Every input the ledger reacts to is a `Record` with a `seq` and a
//! `timestamp`, so replaying the journal reproduces every decision.

use clob_engine_core::{
	AccountId, AgentId, AgentKey, Amend, CancelAll, CancelOrder, EngineMode, GroupId, PlaceOrder,
	PlaceStop, Signer, Timestamp,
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

/// What a matcher group sent back over a run of its records, summed up. Not a chain input.
///
/// It carries neither the epoch nor the seq of the run before it, and the ledger refuses only a
/// run that does not start after the last one it applied. So whoever delivers runs must:
///
/// - refuse a run of an epoch other than the ledger's: a new epoch forgets the last run, and an
///   old one would then pay in money of the old epoch;
/// - find gaps: a run that is lost is credits and closed legs that are lost;
/// - end a run at the first [`Released`](clob_engine_core::Return::Released).
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct Returns {
	/// The matcher group that sent it.
	pub from: GroupId,
	/// The seq of the first matcher record of the run.
	pub first: Seq,
	/// The seq of the last matcher record of the run.
	pub last: Seq,
	/// `(account, asset, amount)` to add to the free balances, amounts in the asset's base units.
	pub credits: Vec<(AccountId, AssetKind, u128)>,
	/// `(account, market, legs)`: how many of the account's orders and stops there are finished.
	pub closed: Vec<(AccountId, MarketId, u32)>,
	/// The withdraw request whose `ReleaseFor` is done, if any. More than one is refused: the
	/// sender ends a run at a `Released`.
	pub released: Vec<WithdrawId>,
}

/// What the ledger reacts to. Chain inputs mirror the on-chain pallet's events from finalized
/// blocks; user inputs come from the gateway after signature checks and carry the
/// recovered account; `Returns` comes from a matcher. Variants are only ever appended: the
/// index is the journal format.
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
	/// The exchange mode changed. Ignored while frozen: only `Unfrozen` ends that.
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
	/// An account asked to withdraw. The ledger answers with the amount it can pay, at once or
	/// after matcher groups cancelled orders to free more.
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
	/// The pallet paid out a request the ledger answered with a non-zero amount.
	Withdrawn {
		/// The request id.
		id: WithdrawId,
	},
	/// The pallet's payout failed and it credited the `Ledger` back.
	WithdrawFailed {
		/// The request id.
		id: WithdrawId,
	},
	/// While frozen, an account withdrew its whole on-chain balance of an asset directly. Its
	/// free balance of the asset is then zero. Its orders and stops stay, and cancelling one
	/// makes what it held free again. That money is not there any more, which is safe only
	/// because the chain settles nothing while frozen, and because only `Unfrozen` ends the
	/// freeze, whose `ledger` replaces every balance.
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
	/// The pallet rejected a withdraw request (a zero answer settled). It changes nothing, but
	/// for a request that is paid or still waits it is an error.
	WithdrawRejected {
		/// The request id.
		id: WithdrawId,
	},
	/// A batch settled on chain. The ledger ignores it.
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
	/// them in bounded turns between other records while stops wait and the exchange is active;
	/// it comes from neither the gateway nor the chain. With an empty queue, or while the
	/// exchange is not active, it changes nothing.
	RunTriggeredStop,
	/// What a matcher group sent back.
	Returns(Returns),
}

impl Input {
	/// Whether this is one of a finalized block's chain inputs, which a `ChainBlock` marker
	/// counts. The gateway's `PlaceOrder`, `CancelOrder`, `CancelAll`, `ApproveAgent`,
	/// `RevokeAgent`, `Amend`, and `PlaceStop` are not, and nor are the sequencer's
	/// `RunTriggeredStop`, a matcher's `Returns`, and the marker itself; every other variant is.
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
			| Input::Returns(_)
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
	use clob_engine_core::{CancelTarget, OrderKind, Side, StopKind, TimeInForce};

	/// One of every variant, in declaration order.
	fn one_of_each() -> Vec<Input> {
		let who = AccountId([1; 20]);
		let signer = Signer::Agent([2; 32]);
		let asset = AssetKind::Asset(3);
		let config = MarketConfig {
			base: asset,
			quote: AssetKind::Native,
			tick_size: 1,
			lot_size: 2,
			maker_fee_bps: 3,
			taker_fee_bps: 4,
			enabled: true,
			band_up_bps: 5,
			band_down_bps: 6,
			max_open_orders: 7,
		};
		vec![
			Input::MarketCreated {
				id: 1,
				config,
				initial_price_ticks: 2,
				base_amount: 3,
				quote_amount: 4,
				base_credited: 5,
				quote_credited: 6,
			},
			Input::MarketUpdated { id: 1, config },
			Input::Deposited {
				who,
				asset,
				amount: 2,
			},
			Input::ModeChanged {
				mode: EngineMode::Draining,
			},
			Input::TreasurySet { account: who },
			Input::FeeAccountSet { account: who },
			Input::PlaceOrder(PlaceOrder {
				account: who,
				market: 1,
				side: Side::Sell,
				kind: OrderKind::Limit,
				tif: TimeInForce::Gtc,
				price_ticks: 2,
				qty_lots: 3,
				nonce: 4,
				expiry: 5,
				signer,
			}),
			Input::CancelOrder(CancelOrder {
				account: who,
				market: 1,
				target: CancelTarget::Nonce(2),
				signer,
			}),
			Input::WithdrawRequested {
				id: 1,
				who,
				asset,
				amount: 2,
			},
			Input::Withdrawn { id: 1 },
			Input::WithdrawFailed { id: 1 },
			Input::EmergencyWithdrawn {
				who,
				asset,
				amount: 1,
			},
			Input::Unfrozen {
				epoch: 1,
				ledger: vec![(who, asset, 2)],
			},
			Input::ChainBlock {
				number: 1,
				hash: [2; 32],
				timestamp_ms: 3,
				inputs: 4,
			},
			Input::WithdrawRejected { id: 1 },
			Input::BatchSettled {
				epoch: 1,
				batch_id: 2,
				seq_end: 3,
			},
			Input::CancelAll(CancelAll {
				account: who,
				market: Some(1),
				nonce: 2,
				signer,
			}),
			Input::ApproveAgent(ApproveAgent {
				account: who,
				key_type: 1,
				agent_id: [2; 32],
				expiry: 3,
				nonce: 4,
				agent_key: [5; 65],
			}),
			Input::RevokeAgent(RevokeAgent {
				account: who,
				agent_id: [2; 32],
				nonce: 3,
				signer,
			}),
			Input::Amend(Amend {
				account: who,
				market: 1,
				order_nonce: 2,
				price_ticks: 3,
				qty_lots: 4,
				nonce: 5,
				expiry: 6,
				signer,
			}),
			Input::PlaceStop(PlaceStop {
				account: who,
				market: 1,
				side: Side::Sell,
				kind: StopKind::Market,
				trigger_ticks: 2,
				price_ticks: 0,
				qty_lots: 3,
				nonce: 4,
				expiry: 5,
				signer,
			}),
			Input::RunTriggeredStop,
			Input::Returns(Returns {
				from: 1,
				first: 2,
				last: 3,
				credits: vec![(who, asset, 4)],
				closed: vec![(who, 5, 6)],
				released: vec![7],
			}),
		]
	}

	#[test]
	fn input_keeps_the_0_2_1_variant_indices() {
		let indices: Vec<u8> = one_of_each()
			.iter()
			.map(|input| input.encode()[0])
			.collect();
		assert_eq!(indices, (0..=22).collect::<Vec<u8>>());
	}

	/// The differential test hands records to the published engine this way. Its `Debug` text
	/// names every field, so equal text means equal fields in order.
	#[test]
	fn records_transcode_to_v02() {
		for input in one_of_each() {
			if matches!(input, Input::Returns(_)) {
				continue;
			}
			let record = Record {
				seq: 8,
				timestamp: 9,
				input,
			};
			let bytes = record.encode();
			let unread = &mut &bytes[..];
			let theirs = clob_engine_core_v02::Record::decode(unread).unwrap();
			assert!(unread.is_empty());
			assert_eq!(format!("{theirs:?}"), format!("{record:?}"));
		}
	}

	#[test]
	fn records_roundtrip_scale() {
		for input in one_of_each() {
			let record = Record {
				seq: 8,
				timestamp: 9,
				input,
			};
			let bytes = record.encode();
			assert_eq!(Record::decode(&mut &bytes[..]), Ok(record));
		}
	}

	#[test]
	fn only_events_of_a_block_are_chain_inputs() {
		let not_chain: Vec<u8> = one_of_each()
			.iter()
			.filter(|input| !input.is_chain())
			.map(|input| input.encode()[0])
			.collect();
		assert_eq!(not_chain, [6, 7, 13, 16, 17, 18, 19, 20, 21, 22]);
	}

	/// Encodes to exactly `parts`, and back.
	fn assert_golden(input: Input, parts: &[&[u8]]) {
		let expected = parts.concat();
		assert_eq!(input.encode(), expected);
		assert_eq!(Input::decode(&mut &expected[..]), Ok(input));
	}

	#[test]
	fn user_inputs_have_golden_bytes() {
		let account = AccountId([1; 20]);
		let signer = Signer::Agent([5; 32]);
		let fields = [5u64, 6, 7, 8, 9].map(u64::to_le_bytes).concat();
		let all = CancelAll {
			account,
			market: Some(3),
			nonce: 5,
			signer: Signer::Account,
		};
		assert_golden(
			Input::CancelAll(all),
			&[&[16], &[1; 20], &[1, 3, 0, 0, 0], &5u64.to_le_bytes(), &[0]],
		);
		assert_golden(
			Input::CancelAll(CancelAll {
				market: None,
				signer,
				..all
			}),
			&[&[16], &[1; 20], &[0], &5u64.to_le_bytes(), &[1], &[5; 32]],
		);
		assert_golden(
			Input::ApproveAgent(ApproveAgent {
				account,
				key_type: 1,
				agent_id: [2; 32],
				expiry: 9,
				nonce: 3,
				agent_key: [4; 65],
			}),
			&[
				&[17],
				&[1; 20],
				&[1],
				&[2; 32],
				&9u64.to_le_bytes(),
				&3u64.to_le_bytes(),
				&[4; 65],
			],
		);
		assert_golden(
			Input::RevokeAgent(RevokeAgent {
				account,
				agent_id: [2; 32],
				nonce: 4,
				signer,
			}),
			&[
				&[18],
				&[1; 20],
				&[2; 32],
				&4u64.to_le_bytes(),
				&[1],
				&[5; 32],
			],
		);
		assert_golden(
			Input::Amend(Amend {
				account,
				market: 3,
				order_nonce: 5,
				price_ticks: 6,
				qty_lots: 7,
				nonce: 8,
				expiry: 9,
				signer,
			}),
			&[
				&[19],
				&[1; 20],
				&3u32.to_le_bytes(),
				&fields,
				&[1],
				&[5; 32],
			],
		);
		assert_golden(
			Input::PlaceStop(PlaceStop {
				account,
				market: 3,
				side: Side::Sell,
				kind: StopKind::Market,
				trigger_ticks: 5,
				price_ticks: 6,
				qty_lots: 7,
				nonce: 8,
				expiry: 9,
				signer,
			}),
			&[
				&[20],
				&[1; 20],
				&3u32.to_le_bytes(),
				// Sell, stop-market.
				&[1, 1],
				&fields,
				&[1],
				&[5; 32],
			],
		);
	}

	#[test]
	fn a_record_is_its_seq_its_time_and_its_input() {
		let record = Record {
			seq: 2,
			timestamp: 3,
			input: Input::RunTriggeredStop,
		};
		// This input has no payload: the variant index is all of it.
		let expected = [&2u64.to_le_bytes()[..], &3u64.to_le_bytes(), &[21]].concat();
		assert_eq!(record.encode(), expected);
	}
}
