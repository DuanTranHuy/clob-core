//! Turns the operations of a [`Case`] into records, one after the other.

use super::{
	acct,
	op::{Ask, Case, Change, Disorder, Fault, NoncePick, Op, Place, StopPrice, Trigger},
	ops::{market_config, DAY_MS, FULL, HOUR_MS, TRADERS},
	oracle::Oracle,
	skips::Skips,
	FEES,
};
use clob_engine_core::{
	AccountId, AgentId, Amend, CancelAll, CancelOrder, CancelTarget, EngineMode, OrderKind,
	PlaceOrder, PlaceStop, Side, Signer, TimeInForce, Timestamp,
};
use clob_ledger_core::{ApproveAgent, Input, Record, RevokeAgent};
use clob_primitives::{AssetKind, MarketConfig, MarketId, Seq, WithdrawId};
use std::collections::BTreeMap;

const ASSETS: [AssetKind; 3] = [AssetKind::Native, AssetKind::Asset(1), AssetKind::Asset(2)];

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
	/// How many withdraw requests had an id of their own: 0, 1, and so on.
	requests: WithdrawId,
	/// 0.2.1 on the journal so far, to see the last prices, what is open, and which stops wait.
	model: Oracle,
	/// Where `model` may not be what the split is.
	skips: Skips,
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

	/// The highest price a buy in `market` may have now, or the lowest of a sell; some ticks
	/// past the last price without a band.
	fn last_in_band(&self, market: MarketId, side: Side) -> u64 {
		let reference = self.model.reference_price(market).unwrap_or(50);
		let config = self.model.market_config(market);
		let (highest, lowest) = config.map_or((None, None), |c| c.band_bounds(reference));
		let bound = match side {
			Side::Buy => highest,
			Side::Sell => lowest,
		};
		bound.unwrap_or(past(side, reference, 5))
	}

	/// The trigger price of a stop on `side` in `market`.
	fn trigger(&self, market: MarketId, side: Side, trigger: Trigger) -> u64 {
		let away = match trigger {
			Trigger::Away(ticks) => ticks,
			Trigger::At(ticks) => return ticks,
		};
		past(side, self.model.reference_price(market).unwrap_or(50), away)
	}

	/// The amount that `ask` means for `account` now.
	fn amount(&self, account: &AccountId, asset: AssetKind, ask: Ask) -> u128 {
		let free = self.model.available(account, asset);
		match ask {
			Ask::Within(amount) => free.checked_add(1).map_or(amount, |bound| amount % bound),
			Ask::After { cancels, off } => {
				let locks = self.model.locks(account, asset);
				let freed: u128 = locks.iter().take(cancels).sum();
				(free + freed).saturating_add_signed(off)
			}
			Ask::Exactly(amount) => amount,
		}
	}

	/// The chain's ledger when a new epoch starts, sorted: all that 0.2.1 knows of, and `extra`
	/// more for the traders. A trader with nothing is listed with zero.
	fn chain_ledger(
		&self,
		extra: u128,
		disorder: Option<Disorder>,
	) -> Vec<(AccountId, AssetKind, u128)> {
		let traders = (0..TRADERS).flat_map(|n| ASSETS.map(|asset| ((acct(n), asset), extra)));
		let mut entries: BTreeMap<_, u128> = traders.collect();
		for (key, (available, locked)) in self.model.balances() {
			*entries.entry(key).or_default() += available + locked;
		}
		let mut ledger: Vec<_> = entries
			.into_iter()
			.map(|((account, asset), amount)| (account, asset, amount))
			.collect();
		match disorder {
			Some(Disorder::Swapped(at)) => {
				let at = at % (ledger.len() - 1);
				ledger.swap(at, at + 1);
			}
			Some(Disorder::Repeated(at)) => {
				let at = at % ledger.len();
				ledger.insert(at, ledger[at]);
			}
			None => {}
		}
		ledger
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
				let trigger_ticks = self.trigger(stop.market, stop.side, stop.trigger);
				Input::PlaceStop(PlaceStop {
					account,
					market: stop.market,
					side: stop.side,
					kind: stop.kind,
					trigger_ticks,
					price_ticks: match stop.price {
						StopPrice::Past(ticks) => past(stop.side, trigger_ticks, ticks),
						StopPrice::At(ticks) => ticks,
					},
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
				let candidates = || {
					self.sent.iter().rev().filter(|sent| {
						sent.kind == kind && (!amend.open || self.model.is_open(sent.id))
					})
				};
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
					Change::Across(qty) => (self.last_in_band(order.market, order.side), qty),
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
			Op::TradeAt {
				pick,
				past: ticks,
				maker,
				taker,
				maker_side,
				qty,
			} => {
				let stops = self.model.pending_stops();
				let Some((market, stop_side, trigger)) =
					pick.checked_rem(stops.len()).map(|at| stops[at])
				else {
					return vec![];
				};
				let order = |account, side, tif| {
					Op::Place(Place {
						account,
						market,
						side,
						kind: OrderKind::Limit,
						tif,
						price: past(stop_side, trigger, ticks),
						qty,
						nonce: NoncePick::Fresh,
						ttl: None,
						agent: None,
					})
				};
				let mut drafts = self.drafts(order(maker, maker_side, TimeInForce::Gtc));
				let meets = order(taker, maker_side.opposite(), TimeInForce::Ioc);
				drafts.extend(self.drafts(meets));
				return drafts;
			}
			Op::Ladder { account, market } => {
				let reference = self.model.reference_price(market).unwrap_or(50);
				let mut drafts = Vec::new();
				for (ticks, side) in (1..=3).flat_map(|t| [(t, Side::Buy), (t, Side::Sell)]) {
					drafts.extend(self.drafts(Op::Place(Place {
						account,
						market,
						side,
						kind: OrderKind::Limit,
						tif: TimeInForce::Gtc,
						price: past(side.opposite(), reference, ticks),
						qty: 2,
						nonce: NoncePick::Fresh,
						ttl: None,
						agent: None,
					})));
				}
				return drafts;
			}
			Op::Run => Input::RunTriggeredStop,
			Op::Cancel {
				pick,
				queued,
				by_nonce,
				stranger,
				wrong_market,
				agent,
			} => {
				let queued = queued && self.model.has_triggered();
				let named = |sent: &&Sent| !queued || self.model.is_triggered(sent.id);
				let candidates = || self.sent.iter().filter(named);
				// Before the first order there is nothing to name.
				let Some(order) = pick
					.checked_rem(candidates().count())
					.and_then(|at| candidates().nth(at))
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
				queued,
				market,
				nonce,
				agent,
			} => {
				let waits = |sent: &&Sent| queued && self.model.is_triggered(sent.id);
				let owner = self.sent.iter().find(waits).map(|sent| sent.account);
				let account = owner.unwrap_or(acct(account));
				Input::CancelAll(CancelAll {
					account,
					market,
					nonce: self.nonce(account, nonce),
					signer: signer(agent),
				})
			}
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
			Op::Withdraw {
				account,
				asset,
				ask,
				again,
			} => {
				let earlier = again.and_then(|at| (at as u64).checked_rem(self.requests));
				let id = earlier.unwrap_or_else(|| {
					self.requests += 1;
					self.requests - 1
				});
				if self.skips.request(id) {
					return vec![];
				}
				let who = acct(account);
				return self.announced(Input::WithdrawRequested {
					id,
					who,
					asset,
					amount: self.amount(&who, asset, ask),
				});
			}
			Op::Outcome { pick, open, failed } => {
				let counts = |id: &WithdrawId| {
					!self.skips.request(*id) && (!open || self.model.payout(*id).is_some())
				};
				let ids: Vec<_> = (0..=self.requests).filter(counts).collect();
				// Without an open payout there is nothing to report.
				let Some(id) = pick.checked_rem(ids.len()).map(|at| ids[at]) else {
					return vec![];
				};
				return self.announced(if failed {
					Input::WithdrawFailed { id }
				} else {
					Input::Withdrawn { id }
				});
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
			// 0.2.1 would leave the freeze, and the split stays in it.
			Op::Mode(EngineMode::Draining) if self.model.is_frozen() => return vec![],
			Op::Mode(mode) => return self.announced(Input::ModeChanged { mode }),
			Op::Emergency { account, asset } => {
				return self.announced(Input::EmergencyWithdrawn {
					who: account,
					asset,
					amount: self.model.available(&account, asset),
				})
			}
			Op::Unfreeze {
				ahead,
				extra,
				disorder,
			} => {
				return self.announced(Input::Unfrozen {
					epoch: self.model.epoch() + ahead,
					ledger: self.chain_ledger(extra, disorder),
				})
			}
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

/// `ticks` past `price` in the direction in which a stop on `side` triggers.
fn past(side: Side, price: u64, ticks: i64) -> u64 {
	match side {
		Side::Buy => price.saturating_add_signed(ticks),
		Side::Sell => price.saturating_add_signed(-ticks),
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
		for (n, asset) in (0..TRADERS).flat_map(|n| ASSETS.map(|asset| (n, asset))) {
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

	/// What rests before the first step, unless a trader cannot pay for it.
	fn resting(&self) -> impl Iterator<Item = Op> {
		let traders = if self.depth { 0..2 } else { 0..0 };
		traders.flat_map(|account| [0, 1].map(|market| Op::Ladder { account, market }))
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
			requests: 0,
			model: Oracle::new(self.fill_cap),
			skips: Skips::default(),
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
		for op in self.resting() {
			for draft in world.drafts(op) {
				self.send(&mut world, draft, &mut apply)?;
			}
		}
		for (at, step) in self.steps.iter().enumerate() {
			// `send` already waited `min_wait`.
			world.now += step.wait - self.min_wait;
			for draft in world.drafts(step.op) {
				self.send(&mut world, draft, &mut apply)?;
			}
			let turn = if at % self.turn_every == 0 {
				step.turn
			} else {
				0
			};
			for _ in 0..turn {
				if !world.model.has_triggered() {
					break;
				}
				self.send(&mut world, Input::RunTriggeredStop.into(), &mut apply)?;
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
		// A refused record changes nothing, here as in the journal.
		let _ = world.model.apply(&record);
		if apply(&record)? {
			world.last_seq = record.seq;
			world.skips.note(&record);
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
