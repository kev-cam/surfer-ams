// released under BSD 3-Clause License
//
// The value of a level + slope event at a later time.

//! How a level + slope event of a real signal is evaluated.
//!
//! The value of an event `(level, slope)` a time `dt` after it began is `level + slope * dt`,
//! with the slope per second. For every reader of the same data to arrive at the same bits,
//! `dt` is not taken from whatever unit a time happens to be held in: the tick count is first
//! brought to a canonical form, and the three floating point operations are done one at a time
//! (no fused multiply-add).
//!
//! 1. The time since the event began is `n` ticks of `10^exp` seconds.
//! 2. Canonical form: while `exp < 0` and `n` is a multiple of ten, `n /= 10` and `exp += 1`.
//!    So 5,000,000 fs and 5 ns are the same `(5, -9)`.
//! 3. `dt = double(n) / 10^-exp`, where `double` rounds to nearest, ties to even.
//!    (`10^k` is exact in binary64 up to `k = 22`.)
//! 4. `value = level + (slope * dt)`: one multiplication, then one addition.
//!
//! A level, and any event at the very time it begins (`n == 0`), evaluates to the level with
//! no arithmetic at all: `-0.0` stays `-0.0`, and a NaN slope does not reach the value.
//!
//! This is the rule the `svcd` store format defines (`svcd_dt_seconds`, `svcd_analog_eval`
//! in libsvcd); both implementations are tested against the same vectors.

/// Powers of ten that are exact in binary64.
const POW10: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

/// `n` rounded to the nearest double, ties to even.
#[inline]
fn to_f64(n: u128) -> f64 {
    if let Ok(small) = u64::try_from(n) {
        small as f64
    } else {
        // Keep the upper 64 bits and fold the bits shifted out into the lowest one (a sticky
        // bit), so that the one rounding that follows is the correct rounding of `n`.
        let s = (u128::BITS - n.leading_zeros()) - u64::BITS; // 1..=64
        let sticky = (n & ((1u128 << s) - 1)) != 0;
        let m = ((n >> s) as u64) | u64::from(sticky);
        // 2^s, exactly: this is ldexp(m, s), which cannot overflow or round
        let two_pow_s = f64::from_bits((1023 + u64::from(s)) << 52);
        (m as f64) * two_pow_s
    }
}

/// `10^k` as a correctly rounded double (exact up to `k = 22`).
#[inline]
fn pow10(k: u32) -> f64 {
    match POW10.get(k as usize) {
        Some(p) => *p,
        // No time unit is this fine (the finest is 1 zs, k = 21). Rust's parser rounds correctly.
        None => format!("1e{k}").parse::<f64>().unwrap(),
    }
}

/// `n` ticks of `10^exp` seconds as seconds, by the rule in the [module documentation](self).
///
/// `exp` is the exponent of the unit the ticks are counted in, zero or negative (`-15` for
/// femtoseconds). A positive `exp` is taken as written, `n * 10^exp` seconds, as long as that
/// count fits in 128 bits.
pub fn dt_seconds(n: u128, exp: i32) -> f64 {
    if n == 0 {
        return 0.0;
    }
    let (mut n, mut e) = (n, exp);
    // units coarser than a second: whole seconds
    while e > 0 {
        match n.checked_mul(10) {
            Some(more) => {
                n = more;
                e -= 1;
            }
            // more than 2^128 seconds: no exact count to be had
            None => return to_f64(n) * pow10(e as u32),
        }
    }
    // canonical form
    if let Ok(mut small) = u64::try_from(n) {
        while e < 0 && small.is_multiple_of(10) {
            small /= 10;
            e += 1;
        }
        n = u128::from(small);
    } else {
        while e < 0 && n.is_multiple_of(10) {
            n /= 10;
            e += 1;
        }
    }
    let ticks = to_f64(n);
    if e == 0 {
        // dividing by 1.0 changes nothing
        ticks
    } else {
        ticks / pow10(e.unsigned_abs())
    }
}

/// The value of an event `n` ticks of `10^exp` seconds after it began.
///
/// `slope` is per second; `None` is a level, which evaluates to `level` whatever the time.
/// So does any event at `n == 0`. See the [module documentation](self) for the exact rule.
pub fn eval(level: f64, slope: Option<f64>, n: u128, exp: i32) -> f64 {
    match slope {
        Some(slope) if n != 0 => {
            let dt = dt_seconds(n, exp);
            // two separate operations, in this order; Rust never contracts them into one
            let rise = slope * dt;
            level + rise
        }
        _ => level,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vectors beyond the ones of the format's specification (those are in `tests/analog.rs`),
    /// in the same form: `level_bits slope_bits has_slope n exp value_bits`. They were computed
    /// with exact integer arithmetic and single binary64 operations, and each group is there
    /// because it tells the rule from a plausible other way to compute the value.
    const MORE_VECTORS: &str = "\
        # the tick count is not exact as a double before it is brought to canonical form
        0000000000000000 3ff0000000000000 1 86655568971015250 -18 3fb62f0f32bf2d2a
        0000000000000000 3ff0000000000000 1 57259686549867860 -21 3f0e0543d950ab0c
        # the same with more than 64 bits
        0000000000000000 3ff0000000000000 1 115701443440132400000000000000 -21 419b95db0dc2b211
        0000000000000000 3ff0000000000000 1 862173824307793600000 -21 3feb96ed8f5bd0ad
        # a fused multiply-add gives other bits
        3fe6dfd808334bb8 41bf24fc1debb81c 1 8066088 -9 415013e447ff8d61
        bffc0ff93fe3b386 41ae10c632f65dd8 1 5465360 -9 41350865335fa168
        bff66bfaa75c10b4 c1637b42a2698b80 1 5629691 -15 bff75780fb50fb80
        # multiplying by 10^exp instead of dividing by 10^-exp gives other bits
        0000000000000000 408ac00000000000 1 3101344 -15 3ec64508808374d7
        0000000000000000 4080300000000000 1 4433861 -18 3e23ba95acc5ea97
        0000000000000000 4089500000000000 1 1109251 -18 3e0edf3b116c14d8
    ";

    #[test]
    fn more_eval_vectors() {
        let mut count = 0;
        for line in MORE_VECTORS.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = line.split_whitespace().collect();
            let bits = |s: &str| u64::from_str_radix(s, 16).unwrap();
            let (level, slope) = (
                f64::from_bits(bits(fields[0])),
                f64::from_bits(bits(fields[1])),
            );
            assert_eq!(fields[2], "1");
            let (n, exp): (u128, i32) = (fields[3].parse().unwrap(), fields[4].parse().unwrap());
            let value = eval(level, Some(slope), n, exp);
            assert_eq!(
                value.to_bits(),
                bits(fields[5]),
                "{line}: got {:016x}",
                value.to_bits()
            );
            count += 1;
        }
        assert_eq!(count, 10);
    }

    #[test]
    fn to_f64_is_round_to_nearest_even() {
        // the language's own conversion is specified as round to nearest, ties to even
        let samples: [u128; 14] = [
            0,
            1,
            (1 << 53) + 1,
            u64::MAX as u128,
            1 << 64,
            (1 << 64) + 1,
            (1 << 64) + (1 << 11),     // a tie: rounds to even (down)
            (1 << 64) + (1 << 11) + 1, // just above the tie: up
            (1 << 64) + (3 << 11),     // a tie: rounds to even (up)
            (1 << 64) + (3 << 11) - 1, // just below
            300000000000000000007,
            (1 << 100) + (1 << 47) + 1,
            u128::MAX,
            u128::MAX - (1 << 74),
        ];
        for n in samples {
            assert_eq!(to_f64(n).to_bits(), (n as f64).to_bits(), "{n}");
        }
    }

    #[test]
    fn canonical_form_is_unit_independent() {
        // one instant, counted in six units
        let seconds = dt_seconds(5, -9);
        for (n, exp) in [
            (50u128, -10),
            (5_000, -12),
            (5_000_000, -15),
            (5_000_000_000, -18),
            (5_000_000_000_000, -21),
        ] {
            assert_eq!(dt_seconds(n, exp).to_bits(), seconds.to_bits());
        }
        assert_eq!(dt_seconds(0, -15), 0.0);
        assert_eq!(dt_seconds(3, 0), 3.0);
        assert_eq!(dt_seconds(3, 2), 300.0);
        assert_eq!(dt_seconds(1, -30), 1.0 / 1e30);
    }
}
