use crate::AssetKind;
use scale_codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;

/// Market id, assigned on chain.
pub type MarketId = u32;

const MAX_BPS: u16 = 10_000;

/// Trading rules for one market. Amounts are in the assets' smallest units.
#[derive(
	Clone,
	Copy,
	Debug,
	PartialEq,
	Eq,
	Encode,
	Decode,
	DecodeWithMemTracking,
	MaxEncodedLen,
	TypeInfo
)]
pub struct MarketConfig {
	/// The asset bought and sold, counted in lots.
	pub base: AssetKind,
	/// The asset prices and payments are in, counted in ticks.
	pub quote: AssetKind,
	/// Quote units per price tick.
	pub tick_size: u128,
	/// Base units per quantity lot.
	pub lot_size: u128,
	/// Fee of the resting side, in basis points of what it receives.
	pub maker_fee_bps: u16,
	/// Fee of the incoming side, in basis points of what it receives.
	pub taker_fee_bps: u16,
	/// Whether the market takes new orders.
	pub enabled: bool,
	/// Orders may not buy above reference * (1 + band_up_bps / 10_000). 0 disables the check.
	pub band_up_bps: u16,
	/// Orders may not sell below reference * (1 - band_down_bps / 10_000). 0 disables the check.
	pub band_down_bps: u16,
	/// Resting orders one account may hold in this market, at least 1.
	pub max_open_orders: u32,
}

impl MarketConfig {
	/// Distinct assets, non-zero tick and lot, fees at most 100%, band up at most 100% and band
	/// down under 100%, at least one open order.
	pub fn is_valid(&self) -> bool {
		self.base != self.quote
			&& self.tick_size > 0
			&& self.lot_size > 0
			&& self.maker_fee_bps <= MAX_BPS
			&& self.taker_fee_bps <= MAX_BPS
			&& self.band_up_bps <= MAX_BPS
			&& self.band_down_bps < MAX_BPS
			&& self.max_open_orders >= 1
	}

	/// Price limits around `reference_ticks`: (highest allowed buy price, lowest allowed sell
	/// price). Each bound is rounded toward the reference (buy floors, sell ceils), then kept at
	/// least one tick away from it, so a low price is never pinned: at 5 ticks, a 10% band would
	/// round both bounds back to 5. `None` means no limit on that side: the band is 0 or the
	/// bound does not fit `u64`.
	pub fn band_bounds(&self, reference_ticks: u64) -> (Option<u64>, Option<u64>) {
		let reference = u128::from(reference_ticks);
		let full = u128::from(MAX_BPS);
		let max_buy = if self.band_up_bps == 0 {
			None
		} else {
			reference
				.checked_mul(full.saturating_add(u128::from(self.band_up_bps)))
				.and_then(|v| u64::try_from(v / full).ok())
				.map(|bound| bound.max(reference_ticks.saturating_add(1)))
		};
		let min_sell = if self.band_down_bps == 0 {
			None
		} else {
			reference
				.checked_mul(full.saturating_sub(u128::from(self.band_down_bps)))
				.and_then(|v| u64::try_from(v.div_ceil(full)).ok())
				.map(|bound| bound.min(reference_ticks.saturating_sub(1)))
		};
		(max_buy, min_sell)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn cfg() -> MarketConfig {
		MarketConfig {
			base: AssetKind::Asset(1),
			quote: AssetKind::Native,
			tick_size: 1,
			lot_size: 1,
			maker_fee_bps: 2,
			taker_fee_bps: 5,
			enabled: true,
			band_up_bps: 1_000,
			band_down_bps: 1_000,
			max_open_orders: 200,
		}
	}

	#[test]
	fn validity_rules() {
		assert!(cfg().is_valid());
		assert!(!MarketConfig {
			quote: AssetKind::Asset(1),
			..cfg()
		}
		.is_valid());
		assert!(!MarketConfig {
			tick_size: 0,
			..cfg()
		}
		.is_valid());
		assert!(!MarketConfig {
			lot_size: 0,
			..cfg()
		}
		.is_valid());
		assert!(!MarketConfig {
			taker_fee_bps: 10_001,
			..cfg()
		}
		.is_valid());
	}

	#[test]
	fn is_valid_rejects_band_up_over_10000() {
		assert!(MarketConfig {
			band_up_bps: 10_000,
			..cfg()
		}
		.is_valid());
		assert!(!MarketConfig {
			band_up_bps: 10_001,
			..cfg()
		}
		.is_valid());
	}

	#[test]
	fn is_valid_rejects_band_down_at_10000() {
		assert!(MarketConfig {
			band_down_bps: 9_999,
			..cfg()
		}
		.is_valid());
		assert!(!MarketConfig {
			band_down_bps: 10_000,
			..cfg()
		}
		.is_valid());
	}

	#[test]
	fn is_valid_rejects_zero_max_open_orders() {
		assert!(!MarketConfig {
			max_open_orders: 0,
			..cfg()
		}
		.is_valid());
		assert!(MarketConfig {
			max_open_orders: 1,
			..cfg()
		}
		.is_valid());
	}

	#[test]
	fn band_bounds_round_toward_reference() {
		assert_eq!(cfg().band_bounds(10_000), (Some(11_000), Some(9_000)));
		let half = MarketConfig {
			band_up_bps: 5_000,
			band_down_bps: 5_000,
			..cfg()
		};
		// 3 * 1.5 = 4.5 floors to 4; 3 * 0.5 = 1.5 ceils to 2.
		assert_eq!(half.band_bounds(3), (Some(4), Some(2)));
	}

	#[test]
	fn band_bounds_move_at_least_one_tick() {
		// 5 * 1.1 = 5.5 floors to 5 and 5 * 0.9 = 4.5 ceils to 5: both widen to one tick.
		assert_eq!(cfg().band_bounds(5), (Some(6), Some(4)));
		assert_eq!(cfg().band_bounds(1), (Some(2), Some(0)));
		assert_eq!(cfg().band_bounds(0), (Some(1), Some(0)));
	}

	proptest::proptest! {
		#[test]
		fn band_bounds_bracket_the_reference(
			reference in 0u64..=u64::MAX / 2,
			up in 1u16..=MAX_BPS,
			down in 1u16..MAX_BPS,
		) {
			let c = MarketConfig { band_up_bps: up, band_down_bps: down, ..cfg() };
			let (max_buy, min_sell) = c.band_bounds(reference);
			let max_buy = max_buy.expect("at most twice the reference fits u64");
			let min_sell = min_sell.expect("a sell bound always fits");
			let r = u128::from(reference);
			// At least one tick away, and never wider than the band plus that one tick.
			proptest::prop_assert!(max_buy > reference);
			proptest::prop_assert!(u128::from(max_buy) <= (r * (10_000 + u128::from(up))) / 10_000 + 1);
			proptest::prop_assert!(min_sell < reference || reference == 0);
			proptest::prop_assert!(u128::from(min_sell) * 10_000 + 10_000 >= r * (10_000 - u128::from(down)));
		}
	}

	#[test]
	fn band_zero_disables_side() {
		let c = MarketConfig {
			band_up_bps: 0,
			..cfg()
		};
		assert_eq!(c.band_bounds(10_000), (None, Some(9_000)));
		let c = MarketConfig {
			band_down_bps: 0,
			..cfg()
		};
		assert_eq!(c.band_bounds(10_000), (Some(11_000), None));
	}

	#[test]
	fn band_bound_overflow_means_no_limit() {
		assert_eq!(cfg().band_bounds(u64::MAX).0, None);
		assert_eq!(
			cfg().band_bounds(u64::MAX).1,
			Some(u64::MAX - u64::MAX / 10)
		);
	}

	#[test]
	fn scale_encoding_appends_fields() {
		let c = cfg();
		let bytes = c.encode();
		let mut prefix = Vec::new();
		c.base.encode_to(&mut prefix);
		c.quote.encode_to(&mut prefix);
		c.tick_size.encode_to(&mut prefix);
		c.lot_size.encode_to(&mut prefix);
		c.maker_fee_bps.encode_to(&mut prefix);
		c.taker_fee_bps.encode_to(&mut prefix);
		c.enabled.encode_to(&mut prefix);
		assert_eq!(&bytes[..prefix.len()], prefix.as_slice());
		let mut tail = Vec::new();
		c.band_up_bps.encode_to(&mut tail);
		c.band_down_bps.encode_to(&mut tail);
		c.max_open_orders.encode_to(&mut tail);
		assert_eq!(&bytes[prefix.len()..], tail.as_slice());
	}
}
