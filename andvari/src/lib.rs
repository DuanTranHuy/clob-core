//! The account ledger of a spot exchange. It owns the free balances, the nonces, and the agent
//! grants, and applies the inputs of the chain that holds the money; `clob-engine-core` does
//! the matching.
//!
//! # Determinism
//!
//! [`Ledger::apply`] is the only way the state changes. Each [`Record`] carries its `seq` and
//! `timestamp`, so the ledger reads no clock, does no I/O, and uses no randomness. State lives
//! in ordered maps and amounts are checked integers. Applying the same records to the same
//! state gives the same [`Step`]s and the same [`Ledger::state_hash`], on any machine, as long
//! as the [`LedgerConfig`] is the same too.
//!
//! [`Fused`] joins a ledger and a matcher in one process, on one journal.
//!
//! # Running it in a service
//!
//! Storage, the network, and signatures are the caller's job. For a [`Fused`] exchange:
//!
//! 1. Check every input; the ledger trusts what it is given. Verify users' signatures, and send
//!    a deposit only once the money has really arrived. Refuse signed inputs from accounts that
//!    [`Ledger::has_account`] does not know.
//! 2. Put all inputs in one order. `seq` goes up by one and `timestamp` never goes back.
//! 3. Save the record and sync it to disk, then call [`Fused::apply`], then answer the user.
//! 4. While [`Fused::has_triggered`] is true and [`Ledger::mode`] is `Active`, add
//!    [`Input::RunTriggeredStop`] records. Let other records in between.
//!
//! # Nonces
//!
//! Every signed input but [`Input::CancelOrder`] carries a nonce: a number that works once per
//! account, so nobody can send the same request again. The simplest choice is the time in
//! milliseconds, or one more than the last nonce if that is higher.
//!
//! - The ledger remembers an account's 256 highest nonces and refuses anything below them.
//!   Random numbers do not work.
//! - A nonce may be up to a day ahead of the record's `timestamp`, or an hour if a trading key
//!   signed it.
//! - A trading key ([`Input::ApproveAgent`]) shares its owner's nonces. If it is stolen and uses
//!   up the next hour, the owner signs the [`Input::RevokeAgent`] with a nonce two hours ahead,
//!   where no trading key can reach.
//!
//! # Restarting
//!
//! Load a snapshot with [`decode_fused_snapshot`], or [`decode_ledger_snapshot`] for a ledger
//! alone, with the same configuration as before, and apply every saved record after its `seq`.
//!
//! A snapshot's checksum and hash find damage, not forgery. Take its bytes from a source you trust,
//! or compare the state hash with one you trust.
//!
//! To read a chain again from the right place, use [`Ledger::chain_cursor`]. With no cursor,
//! start at block 1. If it [is complete](ChainCursor::is_complete), go on with the next block.
//! Otherwise go back to its block and skip the first `seen` inputs, with no new
//! [`Input::ChainBlock`].

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod available;
mod few;
mod fused;
mod input;
mod ledger;
mod nonce;
mod routes;
mod rows;
mod snapshot;

pub use available::Available;
pub use fused::{observe, Fused, FusedError, LEDGER_GROUP, MATCHER_GROUP};
pub use input::{ApproveAgent, Input, Record, Returns, RevokeAgent};
pub use ledger::{
	AgentGrant, ChainCursor, Ledger, LedgerConfig, LedgerError, Outbound, Payout, Step, Waiting,
};
pub use routes::Routes;
pub use snapshot::{
	decode_fused_snapshot, decode_ledger_snapshot, encode_fused_snapshot, encode_ledger_snapshot,
	FUSED_SNAPSHOT_MAGIC, FUSED_SNAPSHOT_VERSION, LEDGER_SNAPSHOT_MAGIC, LEDGER_SNAPSHOT_VERSION,
};

/// Compiles and runs the examples in the README with `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
