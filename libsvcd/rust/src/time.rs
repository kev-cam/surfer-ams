// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 D. Kevin Cameron
//
//! Exact time: a 128-bit count of a power-of-ten fraction of a second
//! (`svcd_time` in libsvcd).
//!
//! A store keeps one unit for a whole run (the store unit) for its 64-bit
//! times, and a time base and unit per segment for the times inside a
//! log; a viewer has one unit for everything it shows.  [`Time`] is what
//! goes between them without loss.

use std::cmp::Ordering;

/// `count x 10^exp` seconds.
///
/// `==` compares the two fields: `1000 x 10^-9` and `1 x 10^-6` are the
/// same instant and not equal.  Use [`Time::cmp_exact`], or compare
/// [`Time::canonical`] forms, for instants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Time {
    pub count: u128,
    pub exp: i32,
}

/// The powers of ten that fit 128 bits
const POW10: [u128; 39] = {
    let mut p = [1u128; 39];
    let mut k = 1;
    while k < 39 {
        p[k] = p[k - 1] * 10;
        k += 1;
    }
    p
};

/// 10^k, if it fits 128 bits (k <= 38)
fn pow10(k: u32) -> Option<u128> {
    POW10.get(k as usize).copied()
}

impl Time {
    /// Time zero, in its canonical form
    pub const ZERO: Time = Time { count: 0, exp: 0 };

    pub fn new(count: u128, exp: i32) -> Time {
        Time { count, exp }
    }

    /// The one form per instant: the largest exponent up to 0 that keeps
    /// the count whole; zero is `0 x 10^0`.  (An exponent above 0, which
    /// no store has, is brought down to 0 if the count then fits.)
    pub fn canonical(self) -> Time {
        let Time { mut count, mut exp } = self;
        if count == 0 {
            return Time::ZERO;
        }
        while exp < 0 && count.is_multiple_of(10) {
            count /= 10;
            exp += 1;
        }
        while exp > 0 {
            match count.checked_mul(10) {
                Some(c) => {
                    count = c;
                    exp -= 1;
                }
                None => break,
            }
        }
        Time { count, exp }
    }

    /// Which instant is earlier, whatever units the two are in
    pub fn cmp_exact(&self, other: &Time) -> Ordering {
        let (a, b) = (self.canonical(), other.canonical());
        match (a.count == 0, b.count == 0) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
        // Bring the coarser one to the finer one's unit.  If that does
        // not fit 128 bits it is the later one: the other count does fit.
        let scaled = |t: Time, e: i32| -> Option<u128> {
            let k = u32::try_from(i64::from(t.exp) - i64::from(e)).ok()?;
            t.count.checked_mul(pow10(k)?)
        };
        if a.exp >= b.exp {
            match scaled(a, b.exp) {
                Some(x) => x.cmp(&b.count),
                None => Ordering::Greater,
            }
        } else {
            match scaled(b, a.exp) {
                Some(y) => a.count.cmp(&y),
                None => Ordering::Less,
            }
        }
    }

    /// In ticks of `10^exp` s: (ticks rounded down, whether that is exact);
    /// None when the ticks do not fit 128 bits.
    pub fn in_exp(&self, exp: i32) -> Option<(u128, bool)> {
        if self.count == 0 || self.exp == exp {
            return Some((self.count, true));
        }
        let k = i64::from(self.exp) - i64::from(exp);
        if k >= 0 {
            // (count >= 1: a power of ten that does not fit means the ticks do not)
            let p = u32::try_from(k).ok().and_then(pow10)?;
            Some((self.count.checked_mul(p)?, true))
        } else {
            match u32::try_from(-k).ok().and_then(pow10) {
                Some(p) => Some((self.count / p, self.count.is_multiple_of(p))),
                // a tick larger than any count
                None => Some((0, false)),
            }
        }
    }

    /// In units of `mul x 10^exp` s (a store unit, a `$timescale`),
    /// rounded down, and whether that is exact.  As libsvcd's
    /// `svcd_time_to_units`: saturated at `u64::MAX - 1` (`u64::MAX` is
    /// "unknown" on the control channel), then not exact; a `mul` of 0
    /// gives 0, not exact.
    pub fn to_units(&self, mul: u32, exp: i32) -> (u64, bool) {
        const LIMIT: u64 = u64::MAX - 1;
        if mul == 0 {
            return (0, false);
        }
        let Some((ticks, exact)) = self.in_exp(exp) else {
            return (LIMIT, false);
        };
        let (units, exact) = if mul == 1 {
            (ticks, exact)
        } else {
            let mul = u128::from(mul);
            (ticks / mul, exact && ticks.is_multiple_of(mul))
        };
        match u64::try_from(units) {
            Ok(u) if u <= LIMIT => (u, exact),
            _ => (LIMIT, false),
        }
    }

    /// `v` units of `mul x 10^exp` s, canonical
    pub fn from_units(v: u64, mul: u32, exp: i32) -> Time {
        Time {
            count: u128::from(v) * u128::from(mul),
            exp,
        }
        .canonical()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powers_of_ten() {
        for k in 0..39u32 {
            assert_eq!(pow10(k), 10u128.checked_pow(k));
        }
        assert_eq!(pow10(38), Some(10u128.pow(38)));
        assert_eq!(pow10(39), None);
        assert_eq!(10u128.checked_pow(39), None);
        assert_eq!(pow10(u32::MAX), None);
    }

    #[test]
    fn canonical_forms() {
        assert_eq!(Time::new(1000, -9).canonical(), Time::new(1, -6));
        assert_eq!(Time::new(0, -15).canonical(), Time::ZERO);
        assert_eq!(Time::new(7, 0).canonical(), Time::new(7, 0));
        assert_eq!(Time::new(70, 0).canonical(), Time::new(70, 0));
        // above a second: whole seconds if they fit
        assert_eq!(Time::new(5, 2).canonical(), Time::new(500, 0));
        assert_eq!(Time::new(u128::MAX, 1).canonical(), Time::new(u128::MAX, 1));
        assert_eq!(
            Time::new(u128::MAX / 10, 2).canonical(),
            Time::new(u128::MAX / 10 * 10, 1)
        );
    }

    #[test]
    fn compare_without_overflow() {
        use Ordering::*;
        assert_eq!(Time::new(1, -6).cmp_exact(&Time::new(1000, -9)), Equal);
        assert_eq!(Time::new(1, -6).cmp_exact(&Time::new(1001, -9)), Less);
        assert_eq!(Time::new(1001, -9).cmp_exact(&Time::new(1, -6)), Greater);
        assert_eq!(Time::new(0, -21).cmp_exact(&Time::new(0, 0)), Equal);
        assert_eq!(Time::new(0, 5).cmp_exact(&Time::new(1, -21)), Less);
        assert_eq!(Time::new(1, -21).cmp_exact(&Time::new(0, 5)), Greater);
        // counts that cannot be brought to one unit in 128 bits
        let big = Time::new(u128::MAX, 0);
        let fine = Time::new(u128::MAX, -21);
        assert_eq!(big.cmp_exact(&fine), Greater);
        assert_eq!(fine.cmp_exact(&big), Less);
        assert_eq!(big.cmp_exact(&big), Equal);
        assert_eq!(Time::new(1, 1000).cmp_exact(&Time::new(1, -1000)), Greater);
        assert_eq!(Time::new(1, -1000).cmp_exact(&Time::new(1, 1000)), Less);
        assert_eq!(
            Time::new(1, i32::MAX).cmp_exact(&Time::new(1, i32::MIN)),
            Greater
        );
    }

    #[test]
    fn ticks_of_another_unit() {
        assert_eq!(Time::new(15, -10).in_exp(-9), Some((1, false)));
        assert_eq!(Time::new(15, -10).in_exp(-12), Some((1500, true)));
        assert_eq!(Time::new(20, -10).in_exp(-9), Some((2, true)));
        assert_eq!(Time::new(u128::MAX, 0).in_exp(-1), None);
        assert_eq!(Time::new(1, 0).in_exp(-39), None);
        assert_eq!(Time::new(1, 0).in_exp(-38), Some((10u128.pow(38), true)));
        assert_eq!(Time::new(0, 0).in_exp(-1000), Some((0, true)));
        assert_eq!(Time::new(5, -21).in_exp(100), Some((0, false)));
        assert_eq!(Time::new(5, i32::MIN).in_exp(i32::MAX), Some((0, false)));
        assert_eq!(Time::new(5, i32::MAX).in_exp(i32::MIN), None);
    }

    #[test]
    fn store_units() {
        assert_eq!(Time::new(15, -10).to_units(10, -9), (0, false));
        assert_eq!(
            Time::new(7, 0).to_units(1, -15),
            (7_000_000_000_000_000, true)
        );
        assert_eq!(Time::new(30, -9).to_units(10, -9), (3, true));
        assert_eq!(Time::new(35, -9).to_units(10, -9), (3, false));
        assert_eq!(Time::new(1, 0).to_units(0, -9), (0, false));
        // saturated one below "unknown"
        assert_eq!(
            Time::new(u128::from(u64::MAX), -9).to_units(1, -9),
            (u64::MAX - 1, false)
        );
        assert_eq!(
            Time::new(u128::from(u64::MAX - 1), -9).to_units(1, -9),
            (u64::MAX - 1, true)
        );
        assert_eq!(
            Time::new(u128::MAX, 0).to_units(1, -21),
            (u64::MAX - 1, false)
        );
        assert_eq!(Time::from_units(50, 10, -9), Time::new(5, -7));
        assert_eq!(Time::from_units(0, 100, -9), Time::ZERO);
        assert_eq!(Time::from_units(3, 1, 2), Time::new(300, 0));
    }
}
