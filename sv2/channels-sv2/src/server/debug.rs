//! `Debug` of a server job, a share-validation result or a server channel stays bounded when the
//! coinbase fills a `B064K`, and when a channel is holding many jobs or share hashes.

use super::{
    extended::ExtendedChannel,
    group::GroupChannel,
    jobs::{extended::ExtendedJob, factory::JobFactory, standard::StandardJob},
    share_accounting::{ShareAccounting, ShareValidationResult},
    standard::StandardChannel,
};
use crate::extranonce_manager::AllocatedExtranoncePrefix;
use bitcoin::{hashes::sha256d::Hash as ShareHash, Target};
use template_distribution_sv2::NewTemplateOwned;

/// Largest `coinbase_tx_outputs` payload the wire allows (`B064K`).
const WIRE_MAX: usize = u16::MAX as usize;

/// `Debug` text stays under this. Formatting the same coinbase byte by byte is megabytes.
const MAX_DEBUG_LEN: usize = 8 * 1024;

const TEMPLATE_ID: u64 = 424242;
const CHANNEL_ID: u32 = 77;
const USER_IDENTITY: &str = "debug-miner";
const EXTRANONCE: [u8; 4] = [0x11, 0x22, 0x33, 0x44];

struct TemplateOutputs {
    count: u32,
    bytes: Vec<u8>,
}

/// One output whose script fills `field_len` bytes. The script is at least 253 bytes, so its
/// length is a 3-byte compact size: 8 byte value + 3 byte length + script = `field_len`.
fn one_script(field_len: usize) -> TemplateOutputs {
    let script_len = field_len - 8 - 3;
    assert!(script_len >= 253, "script needs a 3-byte compact size");
    let mut bytes = Vec::with_capacity(field_len);
    bytes.extend_from_slice(&0u64.to_le_bytes());
    bytes.push(0xfd);
    bytes.extend_from_slice(&u16::try_from(script_len).unwrap().to_le_bytes());
    bytes.resize(field_len, 0);
    assert_eq!(bytes.len(), field_len);
    TemplateOutputs { count: 1, bytes }
}

/// As many empty-script outputs as fit in `max_field_len`. Each output is 9 bytes.
fn many_outputs(max_field_len: usize) -> TemplateOutputs {
    let count = max_field_len / 9;
    let mut bytes = Vec::with_capacity(count * 9);
    for _ in 0..count {
        // 8 byte value, then a 0 compact size for an empty script.
        bytes.extend_from_slice(&[0u8; 9]);
    }
    assert!(bytes.len() <= max_field_len);
    assert!(bytes.len() + 9 > max_field_len);
    TemplateOutputs {
        count: u32::try_from(count).unwrap(),
        bytes,
    }
}

fn template(outputs: &TemplateOutputs) -> NewTemplateOwned {
    NewTemplateOwned {
        template_id: TEMPLATE_ID,
        future_template: true,
        version: 536870912,
        coinbase_tx_version: 2,
        coinbase_prefix: vec![1].try_into().unwrap(),
        coinbase_tx_input_sequence: u32::MAX,
        coinbase_tx_value_remaining: 0,
        coinbase_tx_outputs_count: outputs.count,
        coinbase_tx_outputs: outputs.bytes.clone().try_into().unwrap(),
        coinbase_tx_locktime: 0,
        merkle_path: vec![].try_into().unwrap(),
    }
}

fn prefix() -> AllocatedExtranoncePrefix {
    AllocatedExtranoncePrefix::for_test(EXTRANONCE.to_vec()).unwrap()
}

/// The extended job message keeps the coinbase suffix in a `B064K`. The suffix is the outputs
/// plus the input nSequence, the output-count compact size and the locktime, so the largest
/// outputs an extended job can hold are those framing bytes short of [`WIRE_MAX`].
/// One output uses a 1-byte count (9 bytes of framing); 253 or more outputs use a 3-byte count
/// (11 bytes of framing).
fn extended_output_cases() -> [TemplateOutputs; 2] {
    [one_script(WIRE_MAX - 9), many_outputs(WIRE_MAX - 11)]
}

fn wire_output_cases() -> [TemplateOutputs; 2] {
    [one_script(WIRE_MAX), many_outputs(WIRE_MAX)]
}

fn assert_bounded(formatted: &str) {
    assert!(
        formatted.len() <= MAX_DEBUG_LEN,
        "debug output is {} bytes, bound is {MAX_DEBUG_LEN}",
        formatted.len()
    );
}

fn assert_job_fields(formatted: &str, output_count: u32) {
    assert_bounded(formatted);
    assert!(
        formatted.contains(&format!("template_id: {TEMPLATE_ID}")),
        "{formatted}"
    );
    assert!(formatted.contains("job_id: 1"), "{formatted}");
    assert!(formatted.contains("17, 34, 51, 68"), "{formatted}");
    assert!(
        formatted.contains(&format!("CoinbaseOutputs {{ len: {output_count}")),
        "{formatted}"
    );
    assert!(!formatted.contains("OP_0"), "{formatted}");
}

fn extended_job(outputs: &TemplateOutputs) -> ExtendedJob {
    let mut factory = JobFactory::new(true, Some("pool".to_string()), None);
    factory
        .new_extended_job(
            CHANNEL_ID,
            None,
            EXTRANONCE.to_vec(),
            template(outputs),
            vec![],
            EXTRANONCE.len(),
        )
        .unwrap()
}

fn standard_job(outputs: &TemplateOutputs) -> StandardJob {
    let mut factory = JobFactory::new(true, Some("pool".to_string()), None);
    factory
        .new_standard_job(
            CHANNEL_ID,
            None,
            EXTRANONCE.to_vec(),
            template(outputs),
            vec![],
        )
        .unwrap()
}

fn share_hash() -> ShareHash {
    bitcoin::hashes::Hash::from_slice(&[0xab; 32]).unwrap()
}

#[test]
fn extended_job_debug_is_bounded() {
    for outputs in extended_output_cases() {
        let job = extended_job(&outputs);
        let suffix_len = job.get_coinbase_tx_suffix_with_bip141().len();
        assert!(suffix_len > 60_000);
        assert!(suffix_len <= WIRE_MAX);
        let formatted = format!("{job:?}");
        assert_job_fields(&formatted, outputs.count);
        assert!(
            formatted.contains(&format!("len: {suffix_len}")),
            "{formatted}"
        );
    }
}

#[test]
fn standard_job_debug_is_bounded() {
    for outputs in wire_output_cases() {
        let job = standard_job(&outputs);
        let suffix_len = job.get_coinbase_tx_suffix().len();
        assert!(suffix_len > 60_000);
        let formatted = format!("{job:?}");
        assert_job_fields(&formatted, outputs.count);
        assert!(
            formatted.contains(&format!("len: {suffix_len}")),
            "{formatted}"
        );
    }
}

#[test]
fn share_validation_result_debug_is_bounded() {
    let hash = share_hash();
    let valid = format!("{:?}", ShareValidationResult::Valid(hash));
    assert_bounded(&valid);
    assert!(valid.contains(&format!("{hash:?}")), "{valid}");

    for outputs in wire_output_cases() {
        let job = standard_job(&outputs);
        let mut coinbase = job.get_coinbase_tx_prefix().to_vec();
        coinbase.extend_from_slice(job.get_extranonce_prefix());
        coinbase.extend_from_slice(job.get_coinbase_tx_suffix());
        assert!(coinbase.len() > 60_000);

        let formatted = format!(
            "{:?}",
            ShareValidationResult::BlockFound(hash, Some(TEMPLATE_ID), coinbase.clone())
        );
        assert_bounded(&formatted);
        assert!(formatted.contains(&format!("{hash:?}")), "{formatted}");
        assert!(
            formatted.contains(&format!("template_id: Some({TEMPLATE_ID})")),
            "{formatted}"
        );
        assert!(
            formatted.contains(&format!("len: {}", coinbase.len())),
            "{formatted}"
        );
        assert!(!formatted.contains("OP_0"), "{formatted}");
    }
}

fn assert_channel_fields(formatted: &str) {
    assert_bounded(formatted);
    assert!(formatted.contains(USER_IDENTITY), "{formatted}");
    assert!(formatted.contains("17, 34, 51, 68"), "{formatted}");
    assert!(formatted.contains("future_jobs: 1"), "{formatted}");
    assert!(
        formatted.contains("job_id_to_target: 0 entries"),
        "{formatted}"
    );
    assert!(
        formatted.contains(&format!("channel_id: {CHANNEL_ID}")),
        "{formatted}"
    );
    assert!(!formatted.contains("CoinbaseOutputs"), "{formatted}");
    assert!(!formatted.contains("OP_0"), "{formatted}");
}

#[test]
fn extended_channel_debug_is_bounded() {
    for outputs in extended_output_cases() {
        let mut channel = ExtendedChannel::new_for_pool(
            CHANNEL_ID,
            USER_IDENTITY.to_string(),
            prefix(),
            Target::from_le_bytes([0xff; 32]),
            1.0,
            true,
            0,
            100,
            1.0,
            "pool".to_string(),
            None,
        )
        .unwrap();
        channel.on_new_template(template(&outputs), vec![]).unwrap();
        assert_channel_fields(&format!("{channel:?}"));
    }
}

#[test]
fn standard_channel_debug_is_bounded() {
    for outputs in wire_output_cases() {
        let mut channel = StandardChannel::new_for_pool(
            CHANNEL_ID,
            USER_IDENTITY.to_string(),
            prefix(),
            Target::from_le_bytes([0xff; 32]),
            1.0,
            100,
            1.0,
            "pool".to_string(),
            None,
        )
        .unwrap();
        channel.on_new_template(template(&outputs), vec![]).unwrap();
        assert_channel_fields(&format!("{channel:?}"));
    }
}

#[test]
fn group_channel_debug_is_bounded() {
    for outputs in extended_output_cases() {
        let mut channel =
            GroupChannel::new_for_pool(CHANNEL_ID, EXTRANONCE.len(), true, "pool".to_string())
                .unwrap();
        channel.on_new_template(template(&outputs), vec![]).unwrap();
        let formatted = format!("{channel:?}");
        assert_bounded(&formatted);
        assert!(
            formatted.contains(&format!("group_channel_id: {CHANNEL_ID}")),
            "{formatted}"
        );
        assert!(formatted.contains("future_jobs: 1"), "{formatted}");
        assert!(!formatted.contains("CoinbaseOutputs"), "{formatted}");
        assert!(!formatted.contains("OP_0"), "{formatted}");
    }
}

#[test]
fn share_accounting_debug_counts_hashes() {
    let mut accounting = ShareAccounting::new(10, 10_000);
    accounting.set_prev_hash([1; 32].into());
    for i in 0..2_000u32 {
        accounting.update_share_accounting(1.0, i, share_hash_at(i));
    }
    accounting.set_prev_hash([2; 32].into());
    for i in 2_000..4_000u32 {
        accounting.update_share_accounting(1.0, i, share_hash_at(i));
    }

    let formatted = format!("{accounting:?}");
    assert_bounded(&formatted);
    assert!(formatted.contains("seen_shares: 2000"), "{formatted}");
    assert!(formatted.contains("shares_accepted: 4000"), "{formatted}");
    assert!(formatted.contains("2000)"), "{formatted}");
}

fn share_hash_at(i: u32) -> ShareHash {
    let mut bytes = [0u8; 32];
    bytes[..4].copy_from_slice(&i.to_le_bytes());
    bitcoin::hashes::Hash::from_slice(&bytes).unwrap()
}
