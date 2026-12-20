//! Fixed-point conversions. Prices are `u64` ticks of `tick_size` quote units per lot;
//! quantities are `u64` lots of `lot_size` base units. All math is checked `u128`.

use clob_primitives::MarketConfig;

/// Basis points in 100%.
pub(crate) const BPS_DENOMINATOR: u128 = 10_000;

/// Base units in `qty_lots` lots: `qty_lots * lot_size`. `None` on overflow.
pub fn base_units(config: &MarketConfig, qty_lots: u64) -> Option<u128> {
	u128::from(qty_lots).checked_mul(config.lot_size)
}

/// Quote units for `qty_lots` lots at `price_ticks`: `price_ticks * qty_lots * tick_size`.
/// `None` on overflow.
pub fn quote_units(config: &MarketConfig, price_ticks: u64, qty_lots: u64) -> Option<u128> {
	u128::from(price_ticks)
		.checked_mul(u128::from(qty_lots))?
		.checked_mul(config.tick_size)
}

/// Fee of `bps` basis points on `amount`: `ceil(amount * bps / 10_000)`. Rounding up means
/// rounding always favours the exchange. Computed without forming `amount * bps`, so it
/// overflows only if `bps > 10_000`, which `MarketConfig::is_valid` rules out; the result
/// never exceeds `amount` while `bps <= 10_000`.
pub fn fee(amount: u128, bps: u16) -> Option<u128> {
	let bps = u128::from(bps);
	let whole = (amount / BPS_DENOMINATOR).checked_mul(bps)?;
	let rest = (amount % BPS_DENOMINATOR) * bps;
	whole.checked_add(rest.div_ceil(BPS_DENOMINATOR))
}

#[cfg(test)]
mod tests {
	use super::*;
	use clob_primitives::AssetKind;
	use proptest::prelude::*;

	fn config() -> MarketConfig {
		MarketConfig {
			band_up_bps: 1_000,
			band_down_bps: 1_000,
			max_open_orders: 200,
			base: AssetKind::Asset(1),
			quote: AssetKind::Native,
			tick_size: 10,
			lot_size: 100,
			maker_fee_bps: 10,
			taker_fee_bps: 20,
			enabled: true,
		}
	}

	#[test]
	fn converts_lots_and_ticks() {
		assert_eq!(base_units(&config(), 3), Some(300));
		// 3 lots at 50 ticks: 50 * 3 * 10 quote units.
		assert_eq!(quote_units(&config(), 50, 3), Some(1_500));
		assert_eq!(quote_units(&config(), 0, 3), Some(0));
	}

	#[test]
	fn conversions_fail_on_overflow() {
		let huge = MarketConfig {
			tick_size: u128::MAX,
			lot_size: u128::MAX,
			..config()
		};
		assert_eq!(base_units(&huge, 2), None);
		assert_eq!(quote_units(&huge, 2, 1), None);
		assert_eq!(base_units(&huge, 1), Some(u128::MAX));
	}

	#[test]
	fn fee_rounds_up() {
		assert_eq!(fee(10_000, 5), Some(5));
		// The next two cases are shared with the client-side fee fixtures: change both together.
		assert_eq!(fee(1, 5), Some(1));
		assert_eq!(fee(19_999, 1), Some(2));
		assert_eq!(fee(20_000, 1), Some(2));
		assert_eq!(fee(0, 5), Some(0));
		assert_eq!(fee(123, 0), Some(0));
		assert_eq!(fee(u128::MAX, 10_000), Some(u128::MAX));
	}

	proptest! {
		#[test]
		fn fee_is_exact_ceiling_and_bounded(amount in 0u128..(u128::MAX / 10_000), bps in 0u16..=10_000) {
			let expected = (amount * u128::from(bps)).div_ceil(BPS_DENOMINATOR);
			prop_assert_eq!(fee(amount, bps), Some(expected));
			prop_assert!(expected <= amount);
		}
	}
}
