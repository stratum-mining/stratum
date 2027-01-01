//! SV2 to SV1 translation module
//!
//! This module provides functions to convert Stratum V2 (SV2) mining protocol messages
//! to Stratum V1 (SV1) format. It handles BIP141 (SegWit) data stripping and
//! protocol compatibility between the two versions.
//!
//! The main functions convert:
//! - SV2 mining jobs to SV1 notify messages
//! - SV2 difficulty targets to SV1 set_difficulty messages

use crate::error::{Result, StratumTranslationError};
use bitcoin::Target;
use channels_sv2::bip141::try_strip_bip141;
use mining_sv2::{NewExtendedMiningJobOwned, SetNewPrevHashOwned, SetTargetOwned};
use primitive_types::{U256, U512};
use serde_json::Value;
use tracing::debug;
use v1::{
    json_rpc,
    utils::{HexU32Be, MerkleNode, PrevHash},
    Method, Notify, SetDifficulty,
};

/// Builds an SV1 `mining.notify` message from SV2 messages.
///
/// This function attempts to strip BIP141 (SegWit) data from the coinbase transaction
/// if present, creating a compatible SV1 mining job. If BIP141 data is not present,
/// the original job is used unchanged.
///
/// # Arguments
/// * `new_prev_hash` - The SV2 `SetNewPrevHash` message containing the new previous hash and
///   related fields.
/// * `new_job` - The SV2 `NewExtendedMiningJob` message containing the new mining job details.
/// * `clean_jobs` - Boolean indicating whether the mining jobs should be cleaned (true if a new
///   block is found).
///
/// # Returns
/// * `Ok(Notify)` - The constructed SV1 mining.notify message.
/// * `Err(StratumTranslationError)` - If BIP141 stripping or serialization fails, or the merkle path
///   is too long.
///
/// # Errors
/// * `FailedToTryToStripBip141` - When BIP141 data stripping fails
/// * `FailedToSerializeToB064K` - When serializing stripped data to B064K format fails
/// * `MerklePathTooLong` - When the merkle path has more than [`Notify::MAX_MERKLE_BRANCH_LEN`]
///   entries
pub fn build_sv1_notify_from_sv2(
    new_prev_hash: SetNewPrevHashOwned,
    mut new_job: NewExtendedMiningJobOwned,
    clean_jobs: bool,
) -> Result<Notify> {
    if let Some((coinbase_tx_prefix_stripped, coinbase_tx_suffix_stripped)) = try_strip_bip141(
        new_job.coinbase_tx_prefix.as_bytes(),
        new_job.coinbase_tx_suffix.as_bytes(),
    )
    .map_err(StratumTranslationError::FailedToTryToStripBip141)?
    {
        new_job.coinbase_tx_prefix = coinbase_tx_prefix_stripped
            .try_into()
            .map_err(|_| StratumTranslationError::FailedToSerializeToB064K)?;
        new_job.coinbase_tx_suffix = coinbase_tx_suffix_stripped
            .try_into()
            .map_err(|_| StratumTranslationError::FailedToSerializeToB064K)?;
    }

    let job_id = new_job.job_id.to_string();
    let prev_hash = PrevHash(new_prev_hash.prev_hash);
    let coinbase1 = new_job.coinbase_tx_prefix.into_bytes().into();
    let coinbase2 = new_job.coinbase_tx_suffix.into_bytes().into();
    let merkle_path = new_job.merkle_path.into_inner();
    if merkle_path.len() > Notify::MAX_MERKLE_BRANCH_LEN {
        return Err(StratumTranslationError::MerklePathTooLong(
            merkle_path.len(),
        ));
    }
    let merkle_branch: Vec<MerkleNode> = merkle_path.into_iter().map(MerkleNode).collect();
    let version = HexU32Be(new_job.version);
    let nbits = HexU32Be(new_prev_hash.nbits);
    let ntime = HexU32Be(
        new_job
            .ntime_start
            .into_inner()
            .unwrap_or(new_prev_hash.ntime_start),
    );

    let notify_response = Notify {
        job_id,
        prev_hash,
        coinbase1,
        coinbase2,
        merkle_branch,
        version,
        nbits,
        ntime,
        clean_jobs,
    };
    debug!("\nNextMiningNotify: {:?}\n", notify_response);
    Ok(notify_response)
}

/// Builds an SV1 `mining.set_difficulty` JSON-RPC message from an SV2 `SetTarget`.
///
/// # Arguments
/// * `set_target` - The SV2 `SetTarget` message containing the new target.
///
/// # Returns
/// * `Ok(json_rpc::Message)` - The constructed SV1 mining.set_difficulty message.
/// * `Err(InvalidSv1Difficulty)` - If the target gives a difficulty that is not finite and
///   positive, such as an all-zero target.
pub fn build_sv1_set_difficulty_from_sv2_set_target(
    set_target: SetTargetOwned,
) -> Result<json_rpc::Message> {
    build_sv1_set_difficulty_from_sv2_target(Target::from_le_bytes(set_target.target.to_array()))
}

/// Builds an SV1 `mining.set_difficulty` JSON-RPC message from an SV2 target.
///
/// # Arguments
/// * `target` - The SV2 `Target` value to convert to SV1 set_difficulty.
///
/// # Returns
/// * `Ok(json_rpc::Message)` - The constructed SV1 mining.set_difficulty message.
/// * `Err(InvalidSv1Difficulty)` - If the target gives a difficulty that is not finite and
///   positive, such as an all-zero target.
pub fn build_sv1_set_difficulty_from_sv2_target(target: Target) -> Result<json_rpc::Message> {
    let difficulty = target.difficulty_float();
    let set_difficulty = SetDifficulty::new(difficulty)
        .map_err(|_| StratumTranslationError::InvalidSv1Difficulty(difficulty))?;
    Ok(set_difficulty.into())
}

/// The SV1 difficulty selected by the integer power-of-two rounding policy.
///
/// Keeping the rounding decision in the result prevents callers from trying to infer it from the
/// rounded value, which may itself be below a non-power-of-two rounding threshold.
enum AdvertisedSv1Difficulty {
    Unrounded,
    /// A rounded difficulty equal to `2^exponent`.
    Rounded {
        exponent: u32,
    },
}

/// Builds an SV1 `mining.set_difficulty` message using integer power-of-two rounding above a
/// configurable minimum difficulty.
///
/// The difficulty is computed from the SV2 target using Bitcoin's standard difficulty-1 target.
/// Difficulties below `minimum_difficulty_for_integer_power_of_two_rounding` are emitted unchanged
/// as JSON numbers built from `f64`, preserving fractional values.
///
/// Difficulties at or above the threshold are rounded down to the largest integer power of two
/// not exceeding the difficulty and emitted as JSON numbers built from `u64`.
///
/// Rounding must never round up: the upstream credits shares against its own (unrounded) target,
/// so a miner told a higher difficulty than upstream silently discards every share between the
/// upstream target and the next power of two - up to half its hashrate. Rounding down merely
/// makes the miner submit some shares below the upstream target, which the proxy filters.
///
/// # Errors
/// * `InvalidSv1Difficulty` - If the target gives a difficulty that is not finite and positive,
///   such as an all-zero target.
/// * `InvalidSv1IntegerPowerOfTwoRoundingThreshold` - If the threshold is not finite or is below
///   one.
/// * `Sv1DifficultyOverflow` - If the difficulty to round does not fit in a `u64`.
pub fn build_sv1_set_difficulty_from_sv2_target_with_integer_power_of_two_rounding(
    target: Target,
    minimum_difficulty_for_integer_power_of_two_rounding: f64,
) -> Result<json_rpc::Message> {
    let value = integer_power_of_two_sv1_difficulty_value_from_target(
        target,
        minimum_difficulty_for_integer_power_of_two_rounding,
    )?;
    Ok(build_sv1_set_difficulty_notification(value))
}

fn target_as_u256(target: Target) -> U256 {
    U256::from_big_endian(&target.to_be_bytes())
}

/// Returns whether `Target::MAX / target` is at least the exact value of `threshold`.
fn target_reaches_difficulty(max_target: U256, target: U256, threshold: f64) -> bool {
    debug_assert!(threshold.is_finite() && threshold >= 1.0);

    let bits = threshold.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32 - 1023;
    if exponent >= 224 {
        // Target::MAX is less than 2^224, so even the easiest target has lower difficulty.
        return false;
    }
    let fraction = bits & ((1u64 << 52) - 1);
    let significand = U512::from((1u64 << 52) | fraction);
    let shift = exponent - 52;

    let max_target = U512::from(max_target);
    let target = U512::from(target);

    if shift >= 0 {
        let threshold = significand << shift as usize;
        if threshold > max_target {
            return false;
        }
        threshold * target <= max_target
    } else {
        let shift = (-shift) as usize;
        (max_target << shift) >= significand * target
    }
}

/// Returns the SV1 difficulty that will be advertised for `target` under the integer
/// power-of-two rounding policy: unchanged below the threshold, otherwise the largest integer
/// power of two not exceeding it.
fn advertised_sv1_difficulty_from_target(
    target: Target,
    minimum_difficulty_for_integer_power_of_two_rounding: f64,
) -> Result<AdvertisedSv1Difficulty> {
    let difficulty = target.difficulty_float();
    if !difficulty.is_finite() || difficulty <= 0.0 {
        return Err(StratumTranslationError::InvalidSv1Difficulty(difficulty));
    }

    if !minimum_difficulty_for_integer_power_of_two_rounding.is_finite()
        || minimum_difficulty_for_integer_power_of_two_rounding < 1.0
    {
        return Err(
            StratumTranslationError::InvalidSv1IntegerPowerOfTwoRoundingThreshold(
                minimum_difficulty_for_integer_power_of_two_rounding,
            ),
        );
    }

    let max_target = target_as_u256(Target::MAX);
    let target = target_as_u256(target);
    if !target_reaches_difficulty(
        max_target,
        target,
        minimum_difficulty_for_integer_power_of_two_rounding,
    ) {
        return Ok(AdvertisedSv1Difficulty::Unrounded);
    }

    let integer_difficulty = max_target / target;
    if integer_difficulty > U256::from(u64::MAX) {
        return Err(StratumTranslationError::Sv1DifficultyOverflow(difficulty));
    }

    let integer_difficulty = integer_difficulty.as_u64();
    debug_assert!(integer_difficulty >= 1);
    let exponent = 63 - integer_difficulty.leading_zeros();

    Ok(AdvertisedSv1Difficulty::Rounded { exponent })
}

/// Returns the target corresponding to the SV1 difficulty that
/// [`build_sv1_set_difficulty_from_sv2_target_with_integer_power_of_two_rounding`] advertises for
/// `target`.
///
/// Callers validating SV1 shares should use this target for downstream validation, then use the
/// original upstream target to decide whether an accepted downstream share is strong enough to
/// forward upstream.
///
/// # Errors
/// Fails for the same inputs as
/// [`build_sv1_set_difficulty_from_sv2_target_with_integer_power_of_two_rounding`], with the same
/// errors.
pub fn sv1_advertised_target_from_sv2_target(
    target: Target,
    minimum_difficulty_for_integer_power_of_two_rounding: f64,
) -> Result<Target> {
    match advertised_sv1_difficulty_from_target(
        target,
        minimum_difficulty_for_integer_power_of_two_rounding,
    )? {
        AdvertisedSv1Difficulty::Unrounded => Ok(target),
        AdvertisedSv1Difficulty::Rounded { exponent } => {
            Ok(target_from_power_of_two_exponent(exponent))
        }
    }
}

fn target_from_power_of_two_exponent(exponent: u32) -> Target {
    let shift = exponent as usize;
    let bytes = Target::MAX.to_be_bytes();
    let byte_shift = shift / 8;
    let bit_shift = shift % 8;
    let mut out = [0u8; 32];

    for i in (byte_shift..32).rev() {
        let src = i - byte_shift;
        let mut byte = bytes[src] >> bit_shift;
        if bit_shift > 0 && src > 0 {
            byte |= bytes[src - 1] << (8 - bit_shift);
        }
        out[i] = byte;
    }

    Target::from_be_bytes(out)
}

fn integer_power_of_two_sv1_difficulty_value_from_target(
    target: Target,
    minimum_difficulty_for_integer_power_of_two_rounding: f64,
) -> Result<Value> {
    match advertised_sv1_difficulty_from_target(
        target,
        minimum_difficulty_for_integer_power_of_two_rounding,
    )? {
        AdvertisedSv1Difficulty::Unrounded => {
            let difficulty = target.difficulty_float();
            let value = serde_json::Number::from_f64(difficulty)
                .ok_or(StratumTranslationError::InvalidSv1Difficulty(difficulty))?;
            Ok(Value::Number(value))
        }
        AdvertisedSv1Difficulty::Rounded { exponent } => Ok(Value::from(1u64 << exponent)),
    }
}

fn build_sv1_set_difficulty_notification(value: Value) -> json_rpc::Message {
    json_rpc::Message::Request(json_rpc::RpcRequest {
        id: None,
        method: Method::SetDifficulty,
        params: Value::Array(vec![value]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use binary_sv2::{Seq0255Owned as Seq0255, Sv2OptionOwned as Sv2Option, U256Owned as U256};
    use bitcoin::{CompactTarget, Target};
    use mining_sv2::{
        NewExtendedMiningJobOwned as NewExtendedMiningJob, SetNewPrevHashOwned as SetNewPrevHash,
        SetTargetOwned as Sv2SetTarget,
    };

    fn dummy_target() -> Target {
        Target::from_le_bytes([0xffu8; 32])
    }

    fn target_for_integer_difficulty(difficulty: u64) -> Target {
        let max = primitive_types::U256::from_big_endian(&Target::MAX.to_be_bytes());
        let target = max / primitive_types::U256::from(difficulty);
        assert_eq!(max / target, primitive_types::U256::from(difficulty));
        Target::from_be_bytes(target.to_big_endian())
    }

    fn set_difficulty_value(msg: &json_rpc::Message) -> &Value {
        match msg {
            json_rpc::Message::Request(notif) if notif.id.is_none() => {
                assert_eq!(notif.method, Method::SetDifficulty);
                notif
                    .params
                    .as_array()
                    .expect("params must be an array")
                    .first()
                    .expect("params must contain difficulty")
            }
            _ => panic!("Expected mining.set_difficulty notification"),
        }
    }

    #[test]
    fn test_build_sv1_set_difficulty_from_sv2_target() {
        let msg = build_sv1_set_difficulty_from_sv2_target(dummy_target())
            .expect("Should convert target to difficulty");

        assert!(set_difficulty_value(&msg).as_f64().unwrap() > 0.0);
    }

    #[test]
    fn test_build_sv1_set_difficulty_rejects_zero_target() {
        assert!(matches!(
            build_sv1_set_difficulty_from_sv2_target(Target::from_le_bytes([0; 32])),
            Err(StratumTranslationError::InvalidSv1Difficulty(_))
        ));
    }

    #[test]
    fn test_build_sv1_set_difficulty_from_sv2_set_target() {
        let set_target = Sv2SetTarget {
            channel_id: 1,
            target: dummy_target().to_le_bytes().into(),
        };
        let msg = build_sv1_set_difficulty_from_sv2_set_target(set_target)
            .expect("Should convert SetTarget to difficulty");

        assert!(set_difficulty_value(&msg).as_f64().unwrap() > 0.0);
    }

    #[test]
    fn test_integer_power_of_two_difficulty_keeps_value_below_threshold() {
        let max = primitive_types::U256::from_big_endian(&Target::MAX.to_be_bytes());
        let target =
            Target::from_be_bytes((max * primitive_types::U256::from(4u8)).to_big_endian());
        let value = integer_power_of_two_sv1_difficulty_value_from_target(target, 1.0)
            .expect("valid value");

        assert_eq!(value.as_f64(), Some(0.25));
        assert_eq!(value.as_u64(), None);
    }

    #[test]
    fn test_integer_power_of_two_difficulty_rejects_threshold_below_one() {
        let target = target_for_integer_difficulty(1);

        assert!(matches!(
            integer_power_of_two_sv1_difficulty_value_from_target(target, 0.1),
            Err(StratumTranslationError::InvalidSv1IntegerPowerOfTwoRoundingThreshold(_))
        ));
    }

    #[test]
    fn test_integer_power_of_two_difficulty_rounds_down() {
        let cases = [
            (1, 1),
            (2, 2),
            (3, 2),
            (4, 4),
            (10_000, 8_192),
            (12_500, 8_192),
            (20_000, 16_384),
            (50_000, 32_768),
            (65_536, 65_536),
            (100_000, 65_536),
        ];

        for (difficulty, expected) in cases {
            let target = target_for_integer_difficulty(difficulty);
            let value = integer_power_of_two_sv1_difficulty_value_from_target(target, 1.0)
                .expect("valid value");

            assert_eq!(value.as_u64(), Some(expected), "difficulty={difficulty}");
        }
    }

    #[test]
    fn test_integer_power_of_two_set_difficulty_uses_configurable_rounding_threshold() {
        let target = Target::from_compact(CompactTarget::from_consensus(0x1b00ffff));

        let default_msg =
            build_sv1_set_difficulty_from_sv2_target_with_integer_power_of_two_rounding(
                target, 1.0,
            )
            .expect("valid default threshold");
        let high_threshold_msg =
            build_sv1_set_difficulty_from_sv2_target_with_integer_power_of_two_rounding(
                target, 100_000.0,
            )
            .expect("valid custom threshold");

        assert_eq!(set_difficulty_value(&default_msg).as_u64(), Some(65_536));
        assert_eq!(
            set_difficulty_value(&high_threshold_msg).as_f64(),
            Some(65_536.0)
        );
        assert_eq!(set_difficulty_value(&high_threshold_msg).as_u64(), None);
    }

    #[test]
    fn test_validation_target_tracks_rounding_at_non_power_of_two_threshold() {
        let target = Target::from_compact(CompactTarget::from_consensus(0x1b009999));
        let threshold = 100_000.0;
        let expected = target_from_power_of_two_exponent(16);

        assert!(target.difficulty_float() > threshold);
        assert!(target.difficulty_float() < 131_072.0);

        let message = build_sv1_set_difficulty_from_sv2_target_with_integer_power_of_two_rounding(
            target, threshold,
        )
        .expect("valid target");
        assert_eq!(set_difficulty_value(&message).as_u64(), Some(65_536));

        let validation_target =
            sv1_advertised_target_from_sv2_target(target, threshold).expect("valid target");
        assert_eq!(validation_target, expected);
        assert_ne!(validation_target, target);
    }

    #[test]
    fn test_sv1_advertised_target_keeps_target_below_threshold() {
        let target = dummy_target();

        assert_eq!(
            sv1_advertised_target_from_sv2_target(target, 1.0).expect("valid target"),
            target
        );
    }

    #[test]
    fn test_sv1_advertised_target_matches_power_of_two_difficulty() {
        let target = Target::from_compact(CompactTarget::from_consensus(0x1b00ffff));

        assert_eq!(
            sv1_advertised_target_from_sv2_target(target, 1.0).expect("valid target"),
            target_from_power_of_two_exponent(16)
        );
    }

    #[test]
    fn test_sv1_advertised_target_rounds_down_to_power_of_two_target() {
        let expected = target_from_power_of_two_exponent(16);
        let mut bytes = expected.to_be_bytes();
        bytes[6] = 0xaa;
        bytes[7] = 0xaa;
        let target = Target::from_be_bytes(bytes);

        assert!(target.difficulty_float() > 65_536.0);
        assert!(target.difficulty_float() < 131_072.0);
        assert_eq!(
            sv1_advertised_target_from_sv2_target(target, 1.0).expect("valid target"),
            expected
        );
    }

    #[test]
    fn test_integer_power_of_two_difficulty_rejects_zero_target() {
        let target = Target::from_le_bytes([0; 32]);

        assert!(matches!(
            integer_power_of_two_sv1_difficulty_value_from_target(target, 1.0),
            Err(StratumTranslationError::InvalidSv1Difficulty(_))
        ));
        assert!(matches!(
            sv1_advertised_target_from_sv2_target(target, 1.0),
            Err(StratumTranslationError::InvalidSv1Difficulty(_))
        ));
    }

    #[test]
    fn test_integer_power_of_two_difficulty_rejects_invalid_rounding_threshold() {
        let target = target_for_integer_difficulty(1);

        for rounding_threshold in [0.0, 0.5, -1.0, f64::NAN, f64::INFINITY] {
            assert!(matches!(
                integer_power_of_two_sv1_difficulty_value_from_target(target, rounding_threshold),
                Err(StratumTranslationError::InvalidSv1IntegerPowerOfTwoRoundingThreshold(_))
            ));
        }
    }

    #[test]
    fn test_integer_power_of_two_difficulty_boundary_at_u64_max() {
        let target = target_for_integer_difficulty(u64::MAX);
        let message = build_sv1_set_difficulty_from_sv2_target_with_integer_power_of_two_rounding(
            target, 1.0,
        )
        .expect("u64::MAX fits and rounds down to 2^63");
        assert_eq!(set_difficulty_value(&message).as_u64(), Some(1u64 << 63));
        assert_eq!(
            sv1_advertised_target_from_sv2_target(target, 1.0).expect("valid target"),
            target_from_power_of_two_exponent(63)
        );

        let target = Target::from_le_bytes([
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0,
        ]);
        assert!(matches!(
            integer_power_of_two_sv1_difficulty_value_from_target(target, 1.0),
            Err(StratumTranslationError::Sv1DifficultyOverflow(_))
        ));
        assert!(matches!(
            sv1_advertised_target_from_sv2_target(target, 1.0),
            Err(StratumTranslationError::Sv1DifficultyOverflow(_))
        ));
    }

    #[test]
    fn test_integer_power_of_two_difficulty_accepts_exact_quotient_below_u64_max() {
        // The little-endian target reported by the fuzz target after zero-padding its input. Its
        // exact integer difficulty (`Target::MAX / target`) is 18_446_744_073_709_551_610, which
        // is u64::MAX - 5 and therefore rounds down to 2^63.
        let target = Target::from_le_bytes([
            0x05, 0xff, 0x41, 0x02, 0x00, 0x00, 0x00, 0xc4, 0xc5, 0xff, 0x89, 0x00, 0x05, 0x00,
            0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00,
        ]);

        let message = build_sv1_set_difficulty_from_sv2_target_with_integer_power_of_two_rounding(
            target, 1.0,
        )
        .expect("a difficulty that fits in u64 must not report overflow");
        assert_eq!(set_difficulty_value(&message).as_u64(), Some(1u64 << 63));

        let advertised = sv1_advertised_target_from_sv2_target(target, 1.0)
            .expect("a difficulty that fits in u64 must produce a validation target");
        assert_eq!(advertised, target_from_power_of_two_exponent(63));
    }

    #[test]
    fn test_build_sv1_notify_from_sv2_with_future_job() {
        // Test with a future job using realistic data from existing tests
        let new_prev = SetNewPrevHash {
            channel_id: 1,
            job_id: 456,
            prev_hash: [
                200, 53, 253, 129, 214, 31, 43, 84, 179, 58, 58, 76, 128, 213, 24, 53, 38, 144,
                205, 88, 172, 20, 251, 22, 217, 141, 21, 221, 21, 0, 0, 0,
            ]
            .into(),
            ntime_start: 1746839904,
            nbits: 503543726,
        };

        // A future job (ntime_start is None)
        let job = NewExtendedMiningJob {
            channel_id: 1,
            job_id: 456,
            version: 536870912,
            version_rolling_allowed: true,
            merkle_path: Seq0255::new(vec![U256::from([0x03u8; 32])]).unwrap(),
            ntime_start: Sv2Option::new(None), // Future job
            coinbase_tx_prefix: vec![
                2, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 34, 82, 0,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_suffix: vec![
                255, 255, 255, 255, 2, 0, 242, 5, 42, 1, 0, 0, 0, 22, 0, 20, 235, 225, 183, 220,
                194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194, 8, 252, 0, 0, 0,
                0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209, 222,
                253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180, 139,
                235, 216, 54, 151, 78, 140, 249, 1, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ]
            .try_into()
            .unwrap(),
        };

        let res = build_sv1_notify_from_sv2(new_prev, job, true);
        assert!(res.is_ok());

        // Verify it uses prev_hash.ntime_start since job is future
        let notify = res.unwrap();
        assert_eq!(notify.ntime.0, 1746839904);
    }

    #[test]
    fn test_build_sv1_notify_from_sv2_with_non_future_job() {
        // Test with a non-future job using realistic data from existing tests
        let new_prev = SetNewPrevHash {
            channel_id: 1,
            job_id: 456,
            prev_hash: [
                200, 53, 253, 129, 214, 31, 43, 84, 179, 58, 58, 76, 128, 213, 24, 53, 38, 144,
                205, 88, 172, 20, 251, 22, 217, 141, 21, 221, 21, 0, 0, 0,
            ]
            .into(),
            ntime_start: 1746839904,
            nbits: 503543726,
        };

        // A non-future job with realistic coinbase and merkle data from existing tests
        let job = NewExtendedMiningJob {
            channel_id: 1,
            job_id: 456,
            version: 536870912,
            version_rolling_allowed: true,
            merkle_path: Seq0255::new(vec![U256::from([0x03u8; 32])]).unwrap(),
            ntime_start: Sv2Option::new(Some(1746839905)), // Non-future job with specific timestamp
            coinbase_tx_prefix: vec![
                2, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 34, 82, 0,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_suffix: vec![
                255, 255, 255, 255, 2, 0, 242, 5, 42, 1, 0, 0, 0, 22, 0, 20, 235, 225, 183, 220,
                194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194, 8, 252, 0, 0, 0,
                0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209, 222,
                253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180, 139,
                235, 216, 54, 151, 78, 140, 249, 1, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ]
            .try_into()
            .unwrap(),
        };

        let res = build_sv1_notify_from_sv2(new_prev, job, false);
        assert!(res.is_ok());

        // Verify the notify message structure for non-future job
        let notify = res.unwrap();
        assert_eq!(notify.job_id, "456");
        assert!(!notify.clean_jobs); // clean_jobs set to false
        assert_eq!(notify.merkle_branch.len(), 1); // One merkle node
        assert_eq!(notify.version.0, 536870912);
        assert_eq!(notify.nbits.0, 503543726);
        assert_eq!(notify.ntime.0, 1746839905); // Should use job's ntime_start since not future

        // Verify coinbase prefix and suffix are properly set
        assert!(!notify.coinbase1.is_empty());
        assert!(!notify.coinbase2.is_empty());
    }

    #[test]
    fn test_build_sv1_notify_from_sv2_limits_merkle_path() {
        for (len, accepted) in [(32, true), (33, false), (255, false)] {
            let new_prev = SetNewPrevHash {
                channel_id: 1,
                job_id: 1,
                prev_hash: [0; 32].into(),
                ntime_start: 0,
                nbits: 0,
            };
            let job = NewExtendedMiningJob {
                channel_id: 1,
                job_id: 1,
                version: 0x20000000,
                version_rolling_allowed: true,
                merkle_path: Seq0255::new(vec![U256::from([3; 32]); len]).unwrap(),
                ntime_start: Sv2Option::new(None),
                coinbase_tx_prefix: vec![0; 50].try_into().unwrap(),
                coinbase_tx_suffix: vec![0; 50].try_into().unwrap(),
            };

            match build_sv1_notify_from_sv2(new_prev, job, true) {
                Ok(notify) => {
                    assert!(accepted, "{len}");
                    let line = serde_json::to_string(&json_rpc::Message::from(notify)).unwrap();
                    let json_rpc::Message::Request(request) =
                        json_rpc::Message::decode(&line).unwrap()
                    else {
                        panic!("not a request: {line}");
                    };
                    v1::ServerToClient::try_from(request).expect("sv1_api accepts the notify");
                }
                Err(StratumTranslationError::MerklePathTooLong(got)) => {
                    assert!(!accepted, "{len}");
                    assert_eq!(got, len);
                }
                Err(e) => panic!("{len}: {e:?}"),
            }
        }
    }
}
