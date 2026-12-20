//! Chain inputs: events from finalized blocks that change markets, balances, or mode, and
//! the cursor that `ChainBlock` markers keep over them.

use super::{CoreError, Engine, Market};
use crate::{input::EngineMode, AccountId, Book, Input, Output, RejectReason};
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

impl Engine {
	/// Moves the chain cursor for `input`, before its handler runs. A `ChainBlock` needs the
	/// previous block complete and a higher number, and starts a new cursor. Any other chain
	/// input counts against the cursor; before the first marker there is none, and nothing
	/// is counted. Gateway inputs never count.
	pub(super) fn track_chain(&mut self, input: &Input) -> Result<(), CoreError> {
		match *input {
			Input::ChainBlock {
				number,
				hash,
				timestamp_ms,
				inputs,
			} => {
				if let Some(last) = self.chain {
					if !last.is_complete() {
						return Err(CoreError::ChainBlockIncomplete {
							number: last.number,
							expected: last.expected,
							seen: last.seen,
						});
					}
					if number <= last.number {
						return Err(CoreError::ChainBlockOutOfOrder {
							last: last.number,
							got: number,
						});
					}
				}
				self.chain = Some(ChainCursor {
					number,
					hash,
					timestamp_ms,
					expected: inputs,
					seen: 0,
				});
				Ok(())
			}
			_ if input.is_chain() => match &mut self.chain {
				Some(cursor) if cursor.is_complete() => Err(CoreError::UnexpectedChainInput {
					number: cursor.number,
				}),
				Some(cursor) => {
					cursor.seen = cursor.seen.checked_add(1).ok_or(CoreError::Overflow)?;
					Ok(())
				}
				None => Ok(()),
			},
			_ => Ok(()),
		}
	}

	/// Lists a market and credits the treasury with the funding the pallet credited to its
	/// `Ledger`. `amounts` and `credited` are `(base, quote)`.
	pub(super) fn market_created(
		&mut self,
		id: MarketId,
		config: &MarketConfig,
		initial_price_ticks: u64,
		amounts: (u128, u128),
		credited: (u128, u128),
	) -> Result<(), CoreError> {
		if self.markets.contains_key(&id) {
			return Err(CoreError::MarketExists(id));
		}
		let valid = config.is_valid()
			&& initial_price_ticks > 0
			&& credited.0 <= amounts.0
			&& credited.1 <= amounts.1;
		if !valid {
			return Err(CoreError::InvalidMarket(id));
		}
		let treasury = self.treasury.ok_or(CoreError::TreasuryUnset)?;
		self.balances.credit(&treasury, config.base, credited.0)?;
		self.balances.credit(&treasury, config.quote, credited.1)?;
		self.markets.insert(
			id,
			Market {
				config: *config,
				reference_price_ticks: initial_price_ticks,
				book: Book::default(),
			},
		);
		Ok(())
	}

	/// Applies new fees and the `enabled` flag. Resting orders stay; a disabled market
	/// accepts cancels but no new orders. Its stops could no longer run, so disabling a
	/// market drops them, pending and queued, as `StopRejected { MarketDisabled }`.
	pub(super) fn market_updated(
		&mut self,
		id: MarketId,
		config: &MarketConfig,
	) -> Result<Vec<Output>, CoreError> {
		let market = self
			.markets
			.get_mut(&id)
			.ok_or(CoreError::UnknownMarket(id))?;
		if !config.is_valid() {
			return Err(CoreError::InvalidMarket(id));
		}
		let current = market.config;
		let same_units = current.base == config.base
			&& current.quote == config.quote
			&& current.tick_size == config.tick_size
			&& current.lot_size == config.lot_size;
		if !same_units {
			return Err(CoreError::MarketChanged(id));
		}
		market.config = *config;
		if current.enabled && !config.enabled {
			return self.reject_stops_of(id, RejectReason::MarketDisabled);
		}
		Ok(Vec::new())
	}

	pub(super) fn deposited(
		&mut self,
		who: &AccountId,
		asset: AssetKind,
		amount: u128,
	) -> Result<(), CoreError> {
		self.balances.credit(who, asset, amount)?;
		Ok(())
	}

	/// Tracks the pallet's mode. Once frozen, only `Unfrozen` (which resets the epoch)
	/// makes the engine active again, so the pallet's `ModeChanged { Active }` that
	/// precedes `Unfrozen` in the same block is ignored.
	pub(super) fn mode_changed(&mut self, mode: EngineMode) {
		if self.mode == EngineMode::Frozen && mode == EngineMode::Active {
			return;
		}
		self.mode = mode;
	}
}
