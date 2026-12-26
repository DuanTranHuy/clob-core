//! Turns the operations of a [`Case`] into records, one after the other.

use super::{
	acct,
	ops::{market_config, Case, Change, Fault, NoncePick, Op, DAY_MS, FULL, HOUR_MS, TRADERS},
	oracle::Oracle,
	FEES,
};
use clob_engine_core::{
	AccountId, AgentId, Amend, CancelAll, CancelOrder, CancelTarget, OrderKind, PlaceOrder,
	PlaceStop, Side, Signer, TimeInForce, Timestamp,
};
use clob_ledger_core::{ApproveAgent, Input, Record, RevokeAgent};
use clob_primitives::{AssetKind, MarketConfig, MarketId, Seq};
use std::collections::BTreeMap;

/// Whether a stop, or an order whose kind and time in force let it rest.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
	Rests,
	NeverRests,
	Stop,
}

struct Sent {
	id: Seq,
	account: AccountId,
	market: MarketId,
	nonce: u64,
	side: Side,
	price: u64,
	qty: u64,
	kind: Kind,
}

/// A record before it has its seq and its timestamp.
struct Draft {
	input: Input,
	seq_ahead: u64,
	ms_back: u64,
}

impl From<Input> for Draft {
	fn from(input: Input) -> Draft {
		Draft {
			input,
			seq_ahead: 0,
			ms_back: 0,
		}
	}
}

/// What turning an `Op` into an input needs to know of the journal so far.
struct World {
	last_seq: Seq,
	now: Timestamp,
	last_nonce: u64,
	named: BTreeMap<AccountId, Vec<u64>>,
	sent: Vec<Sent>,
	markers: bool,
	block: u32,
	/// 0.2.1 on the journal so far, to see which stops wait and what trades.
	model: Oracle,
}

impl World {
	fn nonce(&mut self, account: AccountId, pick: NoncePick) -> u64 {
		let named = self.named.entry(account).or_default();
		let nonce = match pick {
			NoncePick::Again(at) if !named.is_empty() => named[at % named.len()],
			NoncePick::Ahead(lead) => self.now.saturating_add(lead),
			NoncePick::Fresh | NoncePick::Again(_) => {
				self.last_nonce += 1;
				self.last_nonce
			}
		};
		named.push(nonce);
		nonce
	}

	/// Whether `record` would trade through the trigger of a waiting stop. It joins the model
	/// unless it does.
	fn triggers_a_stop(&mut self, record: &Record) -> bool {
		let mut next = self.model.clone();
		// A refused record changes nothing, here as in the journal.
		let _ = next.apply(record);
		if next.has_triggered() {
			return true;
		}
		self.model = next;
		false
	}

	fn marker(&mut self, inputs: u32) -> Draft {
		self.block += 1;
		self.block_marker(self.block, inputs)
	}

	fn block_marker(&self, number: u32, inputs: u32) -> Draft {
		Draft::from(Input::ChainBlock {
			number,
			hash: [number as u8; 32],
			timestamp_ms: self.now,
			inputs,
		})
	}

	/// A chain input, behind its marker if this journal has them.
	fn announced(&mut self, input: Input) -> Vec<Draft> {
		if self.markers {
			vec![self.marker(1), input.into()]
		} else {
			vec![input.into()]
		}
	}

	/// The records of `op`; `self.now` is the timestamp of the first.
	fn drafts(&mut self, op: Op) -> Vec<Draft> {
		let input = match op {
			Op::Place(place) => {
				let account = acct(place.account);
				Input::PlaceOrder(PlaceOrder {
					account,
					market: place.market,
					side: place.side,
					kind: place.kind,
					tif: place.tif,
					price_ticks: place.price,
					qty_lots: place.qty,
					nonce: self.nonce(account, place.nonce),
					expiry: place.ttl.map_or(u64::MAX, |ttl| self.now + ttl),
					signer: signer(place.agent),
				})
			}
			Op::PlaceStop(stop) => {
				let account = acct(stop.account);
				Input::PlaceStop(PlaceStop {
					account,
					market: stop.market,
					side: stop.side,
					kind: stop.kind,
					trigger_ticks: stop.trigger,
					price_ticks: stop.price,
					qty_lots: stop.qty,
					nonce: self.nonce(account, stop.nonce),
					expiry: stop.ttl.map_or(u64::MAX, |ttl| self.now + ttl),
					signer: signer(stop.agent),
				})
			}
			Op::Amend(amend) => {
				let kind = if amend.a_stop {
					Kind::Stop
				} else {
					Kind::Rests
				};
				let candidates = || self.sent.iter().rev().filter(|sent| sent.kind == kind);
				// Before the first of them there is nothing to name.
				let Some(order) = amend
					.back
					.checked_rem(candidates().count())
					.and_then(|back| candidates().nth(back))
				else {
					return vec![];
				};
				let account = amend.stranger.map_or(order.account, acct);
				let market = order.market ^ u32::from(amend.wrong_market);
				// Fresh nonces count up from one, so none gets this far.
				let order_nonce = order.nonce ^ (u64::from(amend.wrong_nonce) << 40);
				let (price_ticks, qty_lots) = match amend.change {
					Change::Fewer(lots) => (order.price, (lots % order.qty.max(1)).max(1)),
					Change::Across(qty) => match order.side {
						Side::Buy => (55, qty),
						Side::Sell => (45, qty),
					},
					Change::To { price, qty } => (price, qty),
				};
				Input::Amend(Amend {
					account,
					market,
					order_nonce,
					price_ticks,
					qty_lots,
					nonce: self.nonce(account, amend.nonce),
					expiry: amend.ttl.map_or(u64::MAX, |ttl| self.now + ttl),
					signer: signer(amend.agent),
				})
			}
			Op::Cancel {
				pick,
				by_nonce,
				stranger,
				wrong_market,
				agent,
			} => {
				// Before the first order there is nothing to name.
				let Some(order) = pick
					.checked_rem(self.sent.len())
					.and_then(|at| self.sent.get(at))
				else {
					return vec![];
				};
				Input::CancelOrder(CancelOrder {
					account: stranger.map_or(order.account, acct),
					market: order.market ^ u32::from(wrong_market),
					target: if by_nonce {
						CancelTarget::Nonce(order.nonce)
					} else {
						CancelTarget::Id(order.id)
					},
					signer: signer(agent),
				})
			}
			Op::CancelAll {
				account,
				market,
				nonce,
				agent,
			} => Input::CancelAll(CancelAll {
				account: acct(account),
				market,
				nonce: self.nonce(acct(account), nonce),
				signer: signer(agent),
			}),
			Op::Approve {
				account,
				agent,
				ttl,
				nonce,
			} => Input::ApproveAgent(ApproveAgent {
				account: acct(account),
				key_type: 1,
				agent_id: agent_id(agent),
				expiry: self.now + ttl,
				nonce: self.nonce(acct(account), nonce),
				agent_key: [agent; 65],
			}),
			Op::Revoke {
				account,
				agent,
				by,
				nonce,
			} => Input::RevokeAgent(RevokeAgent {
				account: acct(account),
				agent_id: agent_id(agent),
				nonce: self.nonce(acct(account), nonce),
				signer: signer(by),
			}),
			Op::Deposit {
				account,
				asset,
				amount,
			} => {
				return self.announced(Input::Deposited {
					who: acct(account),
					asset,
					amount,
				})
			}
			Op::List { market, credited } => return self.announced(listing(market, credited)),
			Op::Update {
				market,
				enabled,
				band_bps,
				max_open_orders,
				fees_bps,
			} => {
				let config = MarketConfig {
					enabled,
					band_up_bps: band_bps,
					band_down_bps: band_bps,
					max_open_orders,
					maker_fee_bps: fees_bps.0,
					taker_fee_bps: fees_bps.1,
					..market_config(market)
				};
				return self.announced(Input::MarketUpdated { id: market, config });
			}
			Op::Mode(mode) => return self.announced(Input::ModeChanged { mode }),
			Op::Treasury(n) => return self.announced(Input::TreasurySet { account: acct(n) }),
			Op::FeeAccount(account) => return self.announced(Input::FeeAccountSet { account }),
			Op::Settled => {
				return self.announced(Input::BatchSettled {
					epoch: 0,
					batch_id: 1,
					seq_end: self.last_seq,
				})
			}
			Op::Fault(fault) => return self.faulty(fault),
		};
		vec![input.into()]
	}

	fn faulty(&mut self, fault: Fault) -> Vec<Draft> {
		let harmless = Input::Deposited {
			who: acct(0),
			asset: AssetKind::Native,
			amount: 1,
		};
		let updated = |id, config| Input::MarketUpdated { id, config };
		match fault {
			Fault::SeqGap => vec![Draft {
				seq_ahead: 1,
				..harmless.into()
			}],
			Fault::TimeWentBack => vec![Draft {
				ms_back: HOUR_MS,
				..harmless.into()
			}],
			Fault::ListAgain => self.announced(listing(0, 5)),
			Fault::UnknownMarket => self.announced(updated(2, market_config(2))),
			Fault::OtherUnits => self.announced(updated(0, market_config(1))),
			Fault::InvalidConfig => {
				let config = MarketConfig {
					maker_fee_bps: 10_001,
					..market_config(0)
				};
				self.announced(updated(0, config))
			}
			Fault::Overflow => self.announced(Input::Deposited {
				who: FULL,
				asset: AssetKind::Native,
				amount: u128::MAX,
			}),
			Fault::Unannounced => vec![harmless.into()],
			Fault::Incomplete if self.markers => {
				vec![self.marker(2), harmless.into(), self.marker(0)]
			}
			Fault::SameBlock if self.markers => vec![self.block_marker(self.block, 0)],
			Fault::Incomplete | Fault::SameBlock => vec![],
		}
	}
}

fn agent_id(n: u8) -> AgentId {
	[n; 32]
}

fn signer(agent: Option<u8>) -> Signer {
	agent.map_or(Signer::Account, |n| Signer::Agent(agent_id(n)))
}

fn listing(id: MarketId, credited: u128) -> Input {
	Input::MarketCreated {
		id,
		config: MarketConfig {
			band_up_bps: 1_000,
			band_down_bps: 1_000,
			..market_config(id)
		},
		initial_price_ticks: 50,
		base_amount: credited,
		quote_amount: credited + 1,
		base_credited: credited,
		quote_credited: credited,
	}
}

impl Case {
	/// What every journal starts with: accounts, markets, money, and a grant for agent 0 of
	/// each trader.
	fn setup(&self) -> Vec<Input> {
		let mut inputs = vec![Input::TreasurySet { account: acct(0) }];
		if self.fee_account {
			inputs.push(Input::FeeAccountSet { account: FEES });
		}
		inputs.push(listing(0, 1_000));
		if self.both_markets {
			inputs.push(listing(1, 1_000));
		}
		inputs.push(Input::Deposited {
			who: FULL,
			asset: AssetKind::Native,
			amount: 1,
		});
		let assets = [AssetKind::Native, AssetKind::Asset(1), AssetKind::Asset(2)];
		for (n, asset) in (0..TRADERS).flat_map(|n| assets.map(|asset| (n, asset))) {
			inputs.push(Input::Deposited {
				who: acct(n),
				asset,
				amount: self.wealth,
			});
		}
		for n in 0..TRADERS {
			inputs.push(Input::ApproveAgent(ApproveAgent {
				account: acct(n),
				key_type: 1,
				agent_id: agent_id(0),
				expiry: 20 * DAY_MS,
				nonce: 0,
				agent_key: [0; 65],
			}));
		}
		inputs
	}

	/// Hands every record to `apply`, which says whether it was applied: a refused one leaves
	/// its seq to the next.
	pub fn play<E>(&self, mut apply: impl FnMut(&Record) -> Result<bool, E>) -> Result<(), E> {
		let mut world = World {
			last_seq: 0,
			now: 1_000,
			last_nonce: 0,
			named: BTreeMap::new(),
			sent: Vec::new(),
			markers: self.markers,
			block: 0,
			model: Oracle::new(self.fill_cap),
		};
		for input in self.setup() {
			let drafts = if input.is_chain() {
				world.announced(input)
			} else {
				vec![input.into()]
			};
			for draft in drafts {
				self.send(&mut world, draft, &mut apply)?;
			}
		}
		for step in &self.steps {
			// `send` already waited `min_wait`.
			world.now += step.wait - self.min_wait;
			for draft in world.drafts(step.op) {
				self.send(&mut world, draft, &mut apply)?;
			}
		}
		Ok(())
	}

	fn send<E>(
		&self,
		world: &mut World,
		draft: Draft,
		apply: &mut impl FnMut(&Record) -> Result<bool, E>,
	) -> Result<(), E> {
		let record = Record {
			seq: world.last_seq + 1 + draft.seq_ahead,
			timestamp: world.now.saturating_sub(draft.ms_back),
			input: draft.input,
		};
		// Running a triggered stop is not supported yet, so such a record never comes.
		if world.triggers_a_stop(&record) {
			return Ok(());
		}
		if apply(&record)? {
			world.last_seq = record.seq;
			if let Input::PlaceStop(stop) = &record.input {
				world.sent.push(Sent {
					id: record.seq,
					account: stop.account,
					market: stop.market,
					nonce: stop.nonce,
					side: stop.side,
					price: stop.price_ticks,
					qty: stop.qty_lots,
					kind: Kind::Stop,
				});
			}
			if let Input::PlaceOrder(order) = &record.input {
				let can_rest = order.kind == OrderKind::Limit
					&& matches!(order.tif, TimeInForce::Gtc | TimeInForce::PostOnly);
				world.sent.push(Sent {
					id: record.seq,
					account: order.account,
					market: order.market,
					nonce: order.nonce,
					side: order.side,
					price: order.price_ticks,
					qty: order.qty_lots,
					kind: if can_rest {
						Kind::Rests
					} else {
						Kind::NeverRests
					},
				});
			}
		}
		world.now += self.min_wait;
		Ok(())
	}
}
