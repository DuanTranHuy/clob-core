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

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod available;
mod fused;
mod input;
mod ledger;
mod nonce;
mod routes;

pub use available::Available;
pub use fused::{observe, Fused, FusedError, LEDGER_GROUP, MATCHER_GROUP};
pub use input::{ApproveAgent, Input, Record, Returns, RevokeAgent};
pub use ledger::{
	AgentGrant, ChainCursor, Ledger, LedgerConfig, LedgerError, Outbound, Payout, Step, Waiting,
};
pub use routes::Routes;

/// Compiles and runs the examples in the README with `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
