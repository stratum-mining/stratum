//! Helper functions related to [`Target`]

extern crate alloc;
use alloc::string::String;
use binary_sv2::U256Owned;
use bitcoin::{hash_types::BlockHash, hashes::Hash, Target};
use core::{fmt::Write, ops::Div};
use primitive_types::U256 as U256Primitive;

/// Converts a `u256` to a [`BlockHash`] type.
pub fn u256_to_block_hash(v: U256Owned) -> BlockHash {
    let hash = v.into_array();
    let hash = Hash::from_slice(&hash).unwrap();
    BlockHash::from_raw_hash(hash)
}

/// Helper function to format bytes as hex string
/// useful for visualizing targets
pub fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        write!(&mut s, "{b:02x}")
            .expect("Writing hex bytes to pre-allocated string should never fail");
    }
    s
}

/// Calculates the mining target threshold for a mining device based on its hashrate (H/s) and
/// desired share frequency (shares/min).
///
/// Determines the maximum hash value (target) that a mining device can produce to find a valid
/// share. The target is returned as a [`Target`], whose little endian bytes
/// ([`Target::to_le_bytes`]) are what a [`U256`](binary_sv2::U256) in a message carries. The target
/// is derived from the miner's hashrate and the expected number of shares per minute, aligning the
/// miner's workload with the upstream's (e.g. pool's) share frequency requirements.
///
/// Typically used during connection setup to assign a starting target based on the mining device's
/// reported hashrate and to recalculate during runtime when a mining device's hashrate changes,
/// ensuring they submit shares at the desired rate.
///
/// ## Formula
/// ```text
/// t = (2^256 - sh) / (sh + 1)
/// ```
///
/// Where:
/// - `h`: Mining device hashrate (H/s).
/// - `s`: Shares per second `60 / shares/min` (s).
/// - `sh`: `h * s`, the mining device's work over `s` seconds.
///
/// According to \[1] and \[2], it is possible to model the probability of finding a block with
/// a random variable X whose distribution is negative hypergeometric \[3]. Such a variable is
/// characterized as follows:
///
/// Say that there are `n` (`2^256`) elements (possible hash values), of which `t` (values <=
/// target) are defined as success and the remaining as failures. The variable `X` has co-domain
/// the positive integers, and `X=k` is the event where element are drawn one after the other,
/// without replacement, and only the `k`th element is successful. The expected value of this
/// variable is `(n-t)/(t+1)`. So, on average, a miner has to perform `(2^256-t)/(t+1)` hashes
/// before finding hash whose value is below the target `t`.
///
/// If the pool wants, on average, a share every `s` seconds, then, on average, the miner has to
/// perform `h*s` hashes before finding one that is smaller than the target, where `h` is the
/// miner's hashrate. Therefore, `s*h= (2^256-t)/(t+1)`. If we consider `h` the global Bitcoin's
/// hashrate, `s = 600` seconds and `t` the Bitcoin global target, then, for all the blocks we
/// tried, the two members of the equations have the same order of magnitude and, most of the
/// cases, they coincide with the first two digits.
///
/// We take this as evidence of the correctness of our calculations. Thus, if the pool wants on
/// average a share every `s` seconds from a miner with hashrate `h`, then the target `t` for the
/// miner is `t = (2^256-sh)/(sh+1)`.
///
/// \[1] [https://papers.ssrn.com/sol3/papers.cfm?abstract_id=3399742](https://papers.ssrn.com/sol3/papers.cfm?abstract_id=3399742)
///
/// \[2] [https://www.zora.uzh.ch/id/eprint/173483/1/SSRN-id3399742-2.pdf](https://www.zora.uzh.ch/id/eprint/173483/1/SSRN-id3399742-2.pdf)
///
/// \[3] [https://en.wikipedia.org/wiki/Negative_hypergeometric_distribution](https://en.wikipedia.org/wiki/Negative_hypergeometric_distribution)
pub fn hash_rate_to_target(
    hashrate: f64,
    share_per_min: f64,
) -> Result<Target, HashRateToTargetError> {
    // Must be first: NaN compares false against every check below, so it would reach
    // `h_times_s as u128`, saturate to 0, and return Ok with a zero-work target.
    // Reachable from the miner-supplied `nominal_hash_rate`.
    if !hashrate.is_finite() || !share_per_min.is_finite() {
        return Err(HashRateToTargetError::NonFiniteInput);
    }

    // checks that we are not dividing by zero
    if share_per_min == 0.0 {
        return Err(HashRateToTargetError::DivisionByZero);
    }
    if share_per_min.is_sign_negative() {
        return Err(HashRateToTargetError::NegativeInput);
    };
    if hashrate.is_sign_negative() {
        return Err(HashRateToTargetError::NegativeInput);
    };

    // if we want 5 shares per minute, this means that s=60/5=12 seconds interval between shares
    // this quantity will be at the numerator, so we multiply the result by 100 again later
    let shares_occurrency_frequence = 60_f64 / share_per_min;

    let h_times_s = hashrate * shares_occurrency_frequence;
    let h_times_s = h_times_s as u128;

    // We calculate the denominator: h*s+1
    // the denominator is h*s+1, where h*s is an u128, so always positive.
    // this means that the denominator can never be zero
    // we add 100 in place of 1 because h*s is actually h*s*100, we in order to simplify later we
    // must calculate (h*s+1)*100
    let h_times_s_plus_one = h_times_s.saturating_add(1);

    let h_times_s_plus_one = from_u128_to_u256(h_times_s_plus_one);
    let denominator = h_times_s_plus_one;

    // We calculate the numerator: 2^256-sh
    let two_to_256_minus_one = [255_u8; 32];
    let two_to_256_minus_one = U256Primitive::from_big_endian(two_to_256_minus_one.as_ref());

    let mut h_times_s_array = [0u8; 32];
    h_times_s_array[16..].copy_from_slice(&h_times_s.to_be_bytes());
    let numerator = two_to_256_minus_one - U256Primitive::from_big_endian(h_times_s_array.as_ref());

    let mut target_bytes = numerator.div(denominator).to_big_endian();
    target_bytes.reverse();
    Ok(Target::from_le_bytes(target_bytes))
}

/// Converts a `u128` to a [`U256`](binary_sv2::U256).
pub fn from_u128_to_u256(input: u128) -> U256Primitive {
    let input: [u8; 16] = input.to_be_bytes();
    let mut be_bytes = [0_u8; 32];
    for (i, b) in input.iter().enumerate() {
        be_bytes[16 + i] = *b;
    }
    U256Primitive::from_big_endian(be_bytes.as_ref())
}

#[derive(Debug)]
#[non_exhaustive]
pub enum HashRateToTargetError {
    DivisionByZero,
    NegativeInput,
    /// NaN or infinite operand. Distinct from `NegativeInput` because `-inf` is both.
    NonFiniteInput,
}

#[derive(Debug)]
pub enum InputError {
    NegativeInput,
    DivisionByZero,
    ArithmeticOverflow,
}

/// Calculates the hashrate (H/s) required to produce a specific number of shares per minute for a
/// given mining target.
///
/// The bytes of `target` are taken in little endian order, which is how a
/// [`U256`](binary_sv2::U256) in a message carries them (the same as [`Target::to_le_bytes`]
/// returns), not big endian.
///
/// It is the inverse of [`hash_rate_to_target`], enabling backward calculations to estimate a
/// mining device's performance from its submitted shares.
///
/// Typically used to calculate the mining device's effective hashrate during runtime based on the
/// submitted shares and the assigned target, also helps detect changes in miner performance and
/// recalibrate the target (using [`hash_rate_to_target`]) if necessary.
///
/// ## Formula
/// ```text
/// h = (2^256 - t) / (s * (t + 1))
/// ```
///
/// Where:
/// - `h`: Mining device hashrate (H/s).
/// - `t`: Target threshold.
/// - `s`: Shares per minute.
///
/// ## Errors
/// - [`InputError::DivisionByZero`] if `share_per_min` is zero, or if it is so high that the
///   denominator rounds down to zero: always when `share_per_min > 6000`, and for small targets
///   already when `share_per_min > 60 * (target + 1)`.
/// - [`InputError::NegativeInput`] if `share_per_min` is negative.
/// - [`InputError::ArithmeticOverflow`] if `target` is zero (the numerator `2^256` is not
///   representable), or if the denominator overflows, which includes `target + 1` for a `target` of
///   `2^256 - 1`. Both are checked before the denominator is, so with such a `target` this is the
///   error returned even when the denominator would round down to zero. Also returned if the
///   resulting hashrate does not fit in a `u128`.
pub fn hash_rate_from_target(target: U256Owned, share_per_min: f64) -> Result<f64, InputError> {
    // checks that we are not dividing by zero
    if share_per_min == 0.0 {
        return Err(InputError::DivisionByZero);
    }
    if share_per_min.is_sign_negative() {
        return Err(InputError::NegativeInput);
    }
    let mut target_arr: [u8; 32] = [0; 32];
    let slice: &mut [u8] = &mut target_arr;
    slice.copy_from_slice(target.as_bytes());
    target_arr.reverse();
    let target = U256Primitive::from_big_endian(target_arr.as_ref());
    // we calculate the numerator 2^256-t
    // note that [255_u8,;32] actually is 2^256 -1, but 2^256 -t = (2^256-1) - (t-1)
    let max_target = [255_u8; 32];
    let max_target = U256Primitive::from_big_endian(max_target.as_ref());
    // `target == 0` would underflow here; it is also not representable
    // (the true numerator would be 2^256), so reject it rather than panic.
    let target_minus_one = target
        .checked_sub(U256Primitive::one())
        .ok_or(InputError::ArithmeticOverflow)?;
    let numerator = max_target - target_minus_one;
    // now we calculate the denominator s(t+1)
    // *100 here to move the fractional bit up so we can make this an int later
    let shares_occurrency_frequence = 60_f64 / (share_per_min) * 100.0;
    // note that t+1 cannot be zero because t unsigned. The denominator can still round down to
    // zero, either here (s above 6000) or in the integer division by 100 below. Both cases are
    // rejected by the checked division of the numerator.
    let shares_occurrency_frequence = shares_occurrency_frequence as u128;
    let shares_occurrency_frequence = from_u128_to_u256(shares_occurrency_frequence);
    let target_plus_one = U256Primitive::from_big_endian(target_arr.as_ref())
        .checked_add(U256Primitive::one())
        .ok_or(InputError::ArithmeticOverflow)?;
    let denominator = target_plus_one
        .checked_mul(shares_occurrency_frequence)
        .and_then(|e| e.checked_div(U256Primitive::from(100)))
        .ok_or(InputError::ArithmeticOverflow)?;
    let result = numerator
        .checked_div(denominator)
        .ok_or(InputError::DivisionByZero)?;
    let result = u128::try_from(result).map_err(|_| InputError::ArithmeticOverflow)?;
    // we multiply back by 100 so that it cancels with the same factor at the denominator
    Ok(result as f64)
}

#[cfg(test)]
mod tests {
    use super::{
        hash_rate_from_target, hash_rate_to_target, HashRateToTargetError, InputError, U256Owned,
    };

    #[test]
    fn denominator_rounding_to_zero_is_rejected_not_panic() {
        // (t + 1) * (6000 / s) / 100 = 2 * 30 / 100 = 0
        let mut one = [0u8; 32];
        one[0] = 1;
        assert!(matches!(
            hash_rate_from_target(one.into(), 200.0),
            Err(InputError::DivisionByZero)
        ));
        // 6000 / s = 0: the denominator is zero even for a large target
        let mut large = [0u8; 32];
        large[16] = 1;
        assert!(matches!(
            hash_rate_from_target(large.into(), 6001.0),
            Err(InputError::DivisionByZero)
        ));
    }

    #[test]
    fn hashrate_above_u128_is_rejected_not_truncated() {
        // (2^256 - 1) / 1 does not fit in a u128
        let mut one = [0u8; 32];
        one[0] = 1;
        assert!(matches!(
            hash_rate_from_target(one.into(), 120.0),
            Err(InputError::ArithmeticOverflow)
        ));
        // (2^256 - (2^128 - 1)) / (2^128 * 10) = u128::MAX / 10
        let mut u128_max = [0u8; 32];
        u128_max[..16].copy_from_slice(&[0xff; 16]);
        assert_eq!(
            hash_rate_from_target(u128_max.into(), 6.0).unwrap(),
            (u128::MAX / 10) as f64
        );
    }

    #[test]
    fn zero_target_is_rejected_not_panic() {
        let zero: U256Owned = [0u8; 32].into();
        assert!(matches!(
            hash_rate_from_target(zero, 10.0),
            Err(InputError::ArithmeticOverflow)
        ));
    }

    #[test]
    fn huge_hashrate_does_not_overflow() {
        // f64 -> u128 `as` casts saturate, so this drives h_times_s to u128::MAX.
        assert!(hash_rate_to_target(f64::MAX, 1.0).is_ok());
    }

    #[test]
    fn non_finite_hashrate_is_rejected() {
        for h in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(matches!(
                hash_rate_to_target(h, 1.0),
                Err(HashRateToTargetError::NonFiniteInput)
            ));
        }
    }

    #[test]
    fn non_finite_share_per_min_is_rejected() {
        for spm in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(matches!(
                hash_rate_to_target(1_000.0, spm),
                Err(HashRateToTargetError::NonFiniteInput)
            ));
        }
    }
}
