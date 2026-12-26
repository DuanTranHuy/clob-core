//! The published engine 0.2.1. It has its own copies of every type, `clob-primitives`
//! included, so records reach it as SCALE bytes and answers come back as `Debug` text.

use clob_engine_core::AccountId;
use clob_engine_core_v02 as v02;
use clob_ledger_core::Record;
use clob_primitives::AssetKind;
use scale_codec::{Decode, Encode};
use std::collections::BTreeMap;

#[derive(Clone)]
pub struct Oracle {
	engine: v02::Engine,
}

impl Oracle {
	pub fn new(fill_cap: usize) -> Oracle {
		let fill_cap = v02::FillCap::new(fill_cap).expect("a valid cap");
		Oracle {
			engine: v02::Engine::default().with_fill_cap(fill_cap),
		}
	}

	/// The outputs or the error, as `Debug` text. 0.2.1 leaves its state unspecified after an
	/// error (it has moved the chain cursor, say), so the state from before is put back.
	pub fn apply(&mut self, record: &Record) -> Result<String, String> {
		let bytes = record.encode();
		let unread = &mut &bytes[..];
		let record = v02::Record::decode(unread).expect("0.2.1 reads the record");
		assert!(unread.is_empty(), "0.2.1 left bytes of the record unread");
		let before = self.engine.clone();
		match self.engine.apply(&record) {
			Ok(outputs) => Ok(format!("{outputs:?}")),
			Err(error) => {
				self.engine = before;
				Err(format!("{error:?}"))
			}
		}
	}

	/// Whether a fill reached the trigger of a stop, which now waits to run.
	pub fn has_triggered(&self) -> bool {
		self.engine.has_triggered()
	}

	/// `(available, locked)` of every non-zero balance.
	pub fn balances(&self) -> BTreeMap<(AccountId, AssetKind), (u128, u128)> {
		self.engine
			.balances()
			.iter()
			.map(|((account, asset), balance)| {
				let asset = AssetKind::decode(&mut &asset.encode()[..]).expect("the same encoding");
				let key = (AccountId(account.0), asset);
				(key, (balance.available, balance.locked))
			})
			.collect()
	}
}
