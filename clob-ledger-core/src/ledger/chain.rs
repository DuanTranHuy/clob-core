//! Chain inputs: events from finalized blocks that change markets, balances, or mode, and
//! the cursor that `ChainBlock` markers keep over them.

use super::{Ledger, LedgerError};
use crate::Input;
use clob_engine_core::{AccountId, EngineMode};
use clob_primitives::{AssetKind, MarketConfig, MarketId};
use scale_codec::{Decode, Encode};

/// The last journalled `ChainBlock` marker and how many of its block's chain inputs have
/// been applied since. Recovery reads it to resume the chain watcher exactly, even inside a
/// block that a crash cut short.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub struct ChainCursor {
	/// The marker's finalized block number.
	pub number: u32,
	/// The marker's block hash.
	pub hash: [u8; 32],
	/// The marker's block timestamp, Unix milliseconds.
	pub timestamp_ms: u64,
	/// The marker's `inputs`.
	pub expected: u32,
	/// Chain inputs applied since the marker.
	pub seen: u32,
}

impl ChainCursor {
	/// Every chain input the marker announced has been applied.
	pub fn is_complete(&self) -> bool {
		self.seen == self.expected
	}
}

impl Ledger {
	/// The chain cursor after `input`, checked before its handler runs. A `ChainBlock` needs
	/// the previous block complete and a higher number, and starts a new cursor. Any other
	/// chain input counts against the cursor; before the first marker there is none, and
	/// nothing is counted. Other inputs never count.
	pub(super) fn next_cursor(&self, input: &Input) -> Result<Option<ChainCursor>, LedgerError> {
		if let Input::ChainBlock {
			number,
			hash,
			timestamp_ms,
			inputs,
		} = *input
		{
			if let Some(last) = self.chain {
				if !last.is_complete() {
					return Err(LedgerError::ChainBlockIncomplete {
						number: last.number,
						expected: last.expected,
						seen: last.seen,
					});
				}
				if number <= last.number {
					return Err(LedgerError::ChainBlockOutOfOrder {
						last: last.number,
						got: number,
					});
				}
			}
			return Ok(Some(ChainCursor {
				number,
				hash,
				timestamp_ms,
				expected: inputs,
				seen: 0,
			}));
		}
		match self.chain {
			Some(cursor) if input.is_chain() => {
				if cursor.is_complete() {
					return Err(LedgerError::UnexpectedChainInput {
						number: cursor.number,
					});
				}
				let seen = cursor.seen.checked_add(1).ok_or(LedgerError::Overflow)?;
				Ok(Some(ChainCursor { seen, ..cursor }))
			}
			unchanged => Ok(unchanged),
		}
	}

	/// Keeps a new market's rules and credits the treasury with the funding the pallet
	/// credited to its `Ledger`. `amounts` and `credited` are `(base, quote)`.
	pub(super) fn market_created(
		&mut self,
		id: MarketId,
		config: &MarketConfig,
		initial_price_ticks: u64,
		amounts: (u128, u128),
		credited: (u128, u128),
	) -> Result<(), LedgerError> {
		if self.markets.contains_key(&id) {
			return Err(LedgerError::MarketExists(id));
		}
		let valid = config.is_valid()
			&& initial_price_ticks > 0
			&& credited.0 <= amounts.0
			&& credited.1 <= amounts.1;
		if !valid {
			return Err(LedgerError::InvalidMarket(id));
		}
		let treasury = self.treasury.ok_or(LedgerError::TreasuryUnset)?;
		// A valid market has two distinct assets, so checking the quote credit first makes
		// the pair apply whole or not at all.
		self.available
			.after_credit(&treasury, config.quote, credited.1)?;
		self.available.credit(&treasury, config.base, credited.0)?;
		self.available.credit(&treasury, config.quote, credited.1)?;
		self.markets.insert(id, *config);
		Ok(())
	}

	/// Keeps a market's new fees, bands, limits, and `enabled` flag; its units may not change.
	pub(super) fn market_updated(
		&mut self,
		id: MarketId,
		config: &MarketConfig,
	) -> Result<(), LedgerError> {
		let current = self
			.markets
			.get_mut(&id)
			.ok_or(LedgerError::UnknownMarket(id))?;
		if !config.is_valid() {
			return Err(LedgerError::InvalidMarket(id));
		}
		let same_units = current.base == config.base
			&& current.quote == config.quote
			&& current.tick_size == config.tick_size
			&& current.lot_size == config.lot_size;
		if !same_units {
			return Err(LedgerError::MarketChanged(id));
		}
		*current = *config;
		Ok(())
	}

	pub(super) fn deposited(
		&mut self,
		who: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), LedgerError> {
		self.available.credit(who, asset, amount)?;
		Ok(())
	}

	/// Tracks the pallet's mode. Once frozen, only `Unfrozen` (which resets the epoch) ends it
	/// and every mode change is ignored, such as the pallet's `ModeChanged { Active }` that
	/// precedes `Unfrozen` in the same block. Otherwise orders could trade money that an
	/// emergency withdrawal already took off the chain.
	pub(super) fn mode_changed(&mut self, mode: EngineMode) {
		if self.mode != EngineMode::Frozen {
			self.mode = mode;
		}
	}
}
