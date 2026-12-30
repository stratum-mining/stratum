//! Sv2 Standard Channel - Mining Server Abstraction.
//!
//! This module provides the [`StandardChannel`] struct, which models and manages the state of a
//! Stratum V2 (SV2) standard channel as maintained on a mining server.
//!
//! ## Responsibilities
//!
//! `StandardChannel` is responsible for managing all the state associated with an SV2 standard
//! channel, including:
//!
//! - **Channel Parameters**: Unique `channel_id`, `user_identity`, `extranonce_prefix`, maximum
//!   target, nominal hashrate, and other properties negotiated at channel opening.
//! - **Target Difficulty**: Maintains both the requested maximum target and the current working
//!   target for the channel, recalculated as hashrate or share rate changes.
//! - **Job Lifecycle Management**: Manages active, future, past, and stale jobs, built from
//!   templates, imported from a group channel or handed over prebuilt (see
//!   [`PrebuiltJob`]), including activation on new chain tips and template updates.
//! - **Share Validation and Accounting**: Validates submitted shares, updates share accounting
//!   state, detects duplicates, and manages batch acknowledgements for SV2 `SubmitShares.Success`
//!   responses.
//! - **Chain Tip Management**: Tracks the latest known chain tip (block height, previous hash,
//!   timestamp, and target) for constructing headers and validating shares.
//!
//! ## Usage
//!
//! Intended for use by pool servers or SV2-compliant job declaration clients (JDC), not by mining
//! devices or proxies. Encapsulates logic for handling SV2 messages such as `NewTemplate`,
//! `SetNewPrevHash`, and `SubmitSharesStandard`.
//!
//! ## Notes
//!
//! - Only one active job is allowed at a time. When a chain tip updates, jobs from the previous tip
//!   become stale and are tracked accordingly.
//! - Share batch acknowledgment logic is tied to the configured batch size.
//! - Extranonce prefix updates must be consistent with SV2 protocol constraints.
//! - Job lifecycle and share accounting are managed on a per-channel basis.
use crate::{
    chain_tip::ChainTip,
    extranonce_manager::{AllocatedExtranoncePrefix, ExtranoncePrefix},
    server::{
        error::StandardChannelError,
        jobs::{
            extended::ExtendedJob,
            factory::JobFactory,
            job_store::{JobStore, MAX_PAST_JOBS},
            standard::StandardJob,
            PrebuiltJob,
        },
        share_accounting::{ShareAccounting, ShareValidationError, ShareValidationResult},
        FirstItems, MAX_DEBUG_JOBS,
    },
    target::{bytes_to_hex, hash_rate_to_target, u256_to_block_hash},
    MAX_EXTRANONCE_LEN, MAX_FUTURE_BLOCK_TIME, VERSION_ROLLING_MASK,
};
use bitcoin::{
    blockdata::block::{Header, Version},
    hashes::sha256d::Hash,
    transaction::TxOut,
    CompactTarget, Target,
};
use mining_sv2::{
    SubmitSharesStandardOwned, ERROR_CODE_OPEN_MINING_CHANNEL_INVALID_NOMINAL_HASHRATE,
    ERROR_CODE_OPEN_MINING_CHANNEL_MAX_TARGET_OUT_OF_RANGE,
    ERROR_CODE_SUBMIT_SHARES_DIFFICULTY_TOO_LOW, ERROR_CODE_SUBMIT_SHARES_DUPLICATE_SHARE,
    ERROR_CODE_SUBMIT_SHARES_INVALID_JOB_ID,
    ERROR_CODE_SUBMIT_SHARES_INVALID_NON_ROLLABLE_VERSION_BIT,
    ERROR_CODE_SUBMIT_SHARES_INVALID_SHARE, ERROR_CODE_SUBMIT_SHARES_STALE_SHARE,
    ERROR_CODE_UPDATE_CHANNEL_INVALID_NOMINAL_HASHRATE,
    ERROR_CODE_UPDATE_CHANNEL_MAX_TARGET_OUT_OF_RANGE,
};
use std::collections::HashMap;
use template_distribution_sv2::{NewTemplateOwned, SetNewPrevHashOwned as SetNewPrevHash};
use tracing::{debug, warn};

/// Abstraction of a Sv2 Standard Channel.
///
/// It keeps track of:
/// - the channel's unique `channel_id`
/// - the channel's `user_identity`
/// - the channel's unique `extranonce_prefix`
/// - the channel's requested max target (limit established by the client)
/// - the channel's current target
/// - the target for the channel's nominal hashrate (see
///   [`get_hashrate_target`](Self::get_hashrate_target))
/// - the target of the upstream channel, if any (see
///   [`set_upstream_target`](Self::set_upstream_target))
/// - the channel's mapping between `job_id` and target
/// - the channel's nominal hashrate
/// - whether the channel's nominal hashrate is treated as stable
/// - the channel's internal job store
/// - the channel's share accounting state
/// - the channel's expected share per minute
/// - the channel's job factory
/// - the channel's chain tip
///
/// `Debug` lists at most 17 job targets, past jobs and stale jobs, which is all of them for a
/// channel with the default `max_past_jobs`. It lists at most 16 of the accepted share hashes of
/// each `prev_hash`.
pub struct StandardChannel {
    pub channel_id: u32,
    user_identity: String,
    extranonce_prefix: ExtranoncePrefix,
    requested_max_target: Target,
    target: Target,
    hashrate_target: Target,
    upstream_target: Option<Target>,
    job_id_to_target: HashMap<u32, Target>,
    nominal_hashrate: f32,
    stable_hashrate: bool,
    share_accounting: ShareAccounting,
    expected_share_per_minute: f32,
    job_store: JobStore<StandardJob>,
    job_factory: JobFactory,
    chain_tip: Option<ChainTip>,
}

impl core::fmt::Debug for StandardChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("StandardChannel")
            .field("channel_id", &self.channel_id)
            .field("user_identity", &self.user_identity)
            .field("extranonce_prefix", &self.extranonce_prefix)
            .field("requested_max_target", &self.requested_max_target)
            .field("target", &self.target)
            .field("hashrate_target", &self.hashrate_target)
            .field("upstream_target", &self.upstream_target)
            .field(
                "job_id_to_target",
                &FirstItems(self.job_id_to_target.iter(), MAX_DEBUG_JOBS),
            )
            .field("nominal_hashrate", &self.nominal_hashrate)
            .field("stable_hashrate", &self.stable_hashrate)
            .field("share_accounting", &self.share_accounting)
            .field("expected_share_per_minute", &self.expected_share_per_minute)
            .field("job_store", &self.job_store)
            .field("job_factory", &self.job_factory)
            .field("chain_tip", &self.chain_tip)
            .finish()
    }
}

impl StandardChannel {
    /// Constructor of `StandardChannel` for a Sv2 Pool Server.
    /// Not meant for usage on a Sv2 Job Declaration Client.
    ///
    /// Initializes the standard channel state with the provided parameters, including channel
    /// identifiers, difficulty targets, share accounting, and job management.
    /// Returns an error if target/difficulty parameters are invalid or extranonce prefix
    /// requirements are not met. In particular, a zero `requested_max_target` is refused with
    /// [`StandardChannelError::OpenChannelInvalidMaxTarget`].
    ///
    /// For non-JD jobs, `pool_tag_string` is added to the coinbase scriptSig as
    /// `Sv2/pool_tag_string//`.
    ///
    /// Returns [`StandardChannelError::ScriptSigSizeTooLarge`] if the tags, the delimiters, the
    /// extranonce prefix and a worst-case coinbase prefix do not fit within the coinbase
    /// `scriptSig` budget, see [`JobFactory::fits_script_sig_budget`].
    ///
    /// `max_past_jobs` caps the past jobs retained under the current chain tip. `None` and
    /// `Some(0)` both select the crate default.
    #[allow(clippy::too_many_arguments)]
    pub fn new_for_pool(
        channel_id: u32,
        user_identity: String,
        extranonce_prefix: AllocatedExtranoncePrefix,
        requested_max_target: Target,
        nominal_hashrate: f32,
        share_batch_size: usize,
        expected_share_per_minute: f32,
        pool_tag_string: String,
        max_past_jobs: Option<usize>,
    ) -> Result<Self, StandardChannelError> {
        Self::new(
            channel_id,
            user_identity,
            extranonce_prefix.into(),
            requested_max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            Some(pool_tag_string),
            None,
            max_past_jobs,
        )
    }

    /// Constructor of `StandardChannel` for a Sv2 Job Declaration Client.
    /// Not meant for usage on a Sv2 Pool Server.
    ///
    /// Initializes the standard channel state with the provided parameters, including channel
    /// identifiers, difficulty targets, share accounting, and job management.
    /// Returns an error if target/difficulty parameters are invalid or extranonce prefix
    /// requirements are not met. In particular, a zero `requested_max_target` is refused with
    /// [`StandardChannelError::OpenChannelInvalidMaxTarget`].
    ///
    /// The `pool_tag_string` and `miner_tag_string` are added to the coinbase scriptSig as
    /// `Sv2/pool_tag_string/miner_tag_string/`.
    ///
    /// Returns [`StandardChannelError::ScriptSigSizeTooLarge`] if the tags, the delimiters, the
    /// extranonce prefix and a worst-case coinbase prefix do not fit within the coinbase
    /// `scriptSig` budget, see [`JobFactory::fits_script_sig_budget`].
    ///
    /// `max_past_jobs` caps the past jobs retained under the current chain tip. `None` and
    /// `Some(0)` both select the crate default.
    #[allow(clippy::too_many_arguments)]
    pub fn new_for_job_declaration_client(
        channel_id: u32,
        user_identity: String,
        extranonce_prefix: AllocatedExtranoncePrefix,
        requested_max_target: Target,
        nominal_hashrate: f32,
        share_batch_size: usize,
        expected_share_per_minute: f32,
        pool_tag_string: Option<String>,
        miner_tag_string: String,
        max_past_jobs: Option<usize>,
    ) -> Result<Self, StandardChannelError> {
        Self::new(
            channel_id,
            user_identity,
            extranonce_prefix.into(),
            requested_max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            pool_tag_string,
            Some(miner_tag_string),
            max_past_jobs,
        )
    }

    // private constructor
    #[allow(clippy::too_many_arguments)]
    fn new(
        channel_id: u32,
        user_identity: String,
        extranonce_prefix: ExtranoncePrefix,
        requested_max_target: Target,
        nominal_hashrate: f32,
        share_batch_size: usize,
        expected_share_per_minute: f32,
        pool_tag_string: Option<String>,
        miner_tag_string: Option<String>,
        max_past_jobs: Option<usize>,
    ) -> Result<Self, StandardChannelError> {
        // see OpenChannelInvalidMaxTarget
        if requested_max_target == Target::ZERO {
            return Err(StandardChannelError::OpenChannelInvalidMaxTarget(
                ERROR_CODE_OPEN_MINING_CHANNEL_MAX_TARGET_OUT_OF_RANGE,
            ));
        }

        let calculated_target =
            match hash_rate_to_target(nominal_hashrate.into(), expected_share_per_minute.into()) {
                Ok(target_u256) => target_u256,
                Err(_) => {
                    return Err(StandardChannelError::OpenChannelInvalidNominalHashrate(
                        ERROR_CODE_OPEN_MINING_CHANNEL_INVALID_NOMINAL_HASHRATE,
                    ));
                }
            };

        // Clamp to max_target rather than error. The client declared max_target as
        // an acceptable difficulty floor, so using it when the initial target would
        // otherwise exceed it is always valid.
        let target = calculated_target.min(requested_max_target);

        if extranonce_prefix.len() > MAX_EXTRANONCE_LEN as usize {
            return Err(StandardChannelError::ExtranoncePrefixTooLarge);
        }

        let job_factory = JobFactory::new(true, pool_tag_string, miner_tag_string);

        // conservative check against the spec's worst-case `NewTemplate::coinbase_prefix`.
        // the exact size is re-checked against each actual template in `JobFactory::coinbase`.
        // standard channels have no rollable extranonce, so the prefix is the full extranonce
        if !job_factory.fits_script_sig_budget(extranonce_prefix.len()) {
            return Err(StandardChannelError::ScriptSigSizeTooLarge);
        }

        // fall back to the default when the caller has no opinion: `None`, or `Some(0)`, which
        // would otherwise evict the just-retired job and reject the most common late share
        let max_past_jobs = match max_past_jobs {
            Some(cap) if cap > 0 => cap,
            _ => MAX_PAST_JOBS,
        };

        Ok(Self {
            channel_id,
            user_identity,
            extranonce_prefix,
            requested_max_target,
            target,
            hashrate_target: target,
            upstream_target: None,
            job_id_to_target: HashMap::new(),
            nominal_hashrate,
            stable_hashrate: false,
            share_accounting: ShareAccounting::new(
                share_batch_size,
                crate::seen_shares_budget(expected_share_per_minute as f64),
            ),
            expected_share_per_minute,
            job_store: JobStore::new(max_past_jobs),
            job_factory,
            chain_tip: None,
        })
    }

    /// Returns the unique channel ID for this channel.
    pub fn get_channel_id(&self) -> u32 {
        self.channel_id
    }

    /// Returns the user identity string for this channel.
    pub fn get_user_identity(&self) -> &str {
        &self.user_identity
    }

    /// Returns the extranonce prefix bytes.
    pub fn get_extranonce_prefix(&self) -> &[u8] {
        self.extranonce_prefix.as_bytes()
    }

    /// Sets a new extranonce prefix for this channel.
    ///
    /// Jobs created before the update keep the prefix they were created under, and share
    /// validation is performed accordingly.
    ///
    /// Because of that, the previous prefix (and therefore its slot in the
    /// [`ExtranonceAllocator`](crate::extranonce_manager::ExtranonceAllocator) that minted it) is
    /// not released here: it is handed over to the channel's job store, which only drops it once
    /// every job created under it has become stale. This prevents the allocator from handing the
    /// same extranonce space to another live channel while those jobs still validate shares.
    ///
    /// Returns an error if the new prefix is too large, or if it would push the assembled coinbase
    /// `scriptSig` past its budget (see [`JobFactory::fits_script_sig_budget`]). The channel is
    /// left unchanged in both error cases.
    pub fn set_extranonce_prefix(
        &mut self,
        extranonce_prefix: AllocatedExtranoncePrefix,
    ) -> Result<(), StandardChannelError> {
        if extranonce_prefix.len() > MAX_EXTRANONCE_LEN as usize {
            return Err(StandardChannelError::ExtranoncePrefixTooLarge);
        }

        // re-run the constructor's invariant: a prefix that is individually valid can still push
        // the assembled scriptSig past the consensus cap
        if !self
            .job_factory
            .fits_script_sig_budget(extranonce_prefix.len())
        {
            return Err(StandardChannelError::ScriptSigSizeTooLarge);
        }

        let retired_extranonce_prefix =
            std::mem::replace(&mut self.extranonce_prefix, extranonce_prefix.into());
        self.job_store
            .retire_extranonce_prefix(retired_extranonce_prefix);

        Ok(())
    }

    /// Replaces the upstream-assigned region of this channel's extranonce prefix.
    ///
    /// The locally allocated suffix and its bitmap lease remain attached to the channel, so this
    /// does not consume a second allocation while jobs created with the previous upstream prefix
    /// remain valid. Existing jobs retain their captured prefix bytes; new jobs use the updated
    /// prefix.
    ///
    /// The channel is left unchanged if the resulting prefix exceeds
    /// [`MAX_EXTRANONCE_LEN`] or the assembled coinbase `scriptSig` budget.
    ///
    /// Old prefix bytes share ownership of the same allocator slot while any future, active or
    /// past job uses them. A later `set_extranonce_prefix` rotation cannot release that slot
    /// prematurely. Once those jobs are stale or evicted, only the current prefix (if it still
    /// uses this allocation) keeps the slot reserved. This update consumes no additional slot.
    ///
    /// If this channel belongs to a [`GroupChannel`](super::group::GroupChannel) and the update
    /// changes its full extranonce size, the application must update the group with
    /// [`GroupChannel::set_full_extranonce_size`](super::group::GroupChannel::set_full_extranonce_size)
    /// and register the compatible channel IDs again. Changing the group size clears its current
    /// channel membership.
    pub fn set_upstream_extranonce_prefix(
        &mut self,
        upstream_prefix: &[u8],
    ) -> Result<(), StandardChannelError> {
        let updated_prefix_len = upstream_prefix.len() + self.extranonce_prefix.preserved_len();
        if updated_prefix_len > MAX_EXTRANONCE_LEN as usize {
            return Err(StandardChannelError::ExtranoncePrefixTooLarge);
        }
        if !self.job_factory.fits_script_sig_budget(updated_prefix_len) {
            return Err(StandardChannelError::ScriptSigSizeTooLarge);
        }

        let snapshot = self
            .extranonce_prefix
            .snapshot_for_upstream_update(upstream_prefix);
        self.extranonce_prefix
            .set_upstream_prefix(upstream_prefix)
            .map_err(|_| StandardChannelError::ExtranoncePrefixTooLarge)?;
        if let Some(snapshot) = snapshot {
            self.job_store.retire_extranonce_prefix(snapshot);
        }
        Ok(())
    }

    /// Updates the current target for this channel.
    ///
    /// Please note that this will NOT update the target associated with jobs that were already created.
    ///
    /// Returns [`StandardChannelError::InvalidTarget`] if `target` is zero or above the `max_target`
    /// most recently accepted for the channel (at open, or by the last accepted
    /// [`Self::update_channel`]), which a `SetTarget` MUST NOT exceed (Sv2 spec §5.3.21). The
    /// channel is left unchanged.
    pub fn set_target(&mut self, target: Target) -> Result<(), StandardChannelError> {
        if target == Target::ZERO || target > self.requested_max_target {
            return Err(StandardChannelError::InvalidTarget);
        }

        self.target = target;

        Ok(())
    }

    /// Returns the target for the channel's nominal hashrate at its expected share rate, clamped
    /// to `requested_max_target`, as computed when the channel was opened or by the last accepted
    /// [`update_channel`](Self::update_channel).
    /// [`set_nominal_hashrate`](Self::set_nominal_hashrate) leaves it as it is, as it does the
    /// channel's target.
    ///
    /// It is the channel's target, unless [`set_upstream_target`](Self::set_upstream_target) or
    /// [`set_target`](Self::set_target) put the channel at another one.
    pub fn get_hashrate_target(&self) -> &Target {
        &self.hashrate_target
    }

    /// Sets the target of the upstream channel this channel's shares are forwarded to, as a proxy
    /// such as a Job Declaration Client has, or clears it with `None`.
    ///
    /// While it is set, the channel's target is the easier of its hashrate target (see
    /// [`get_hashrate_target`](Self::get_hashrate_target)) and the upstream target, so that the
    /// channel does not discard shares the upstream channel would credit. It is still clamped to
    /// `requested_max_target`, which a `SetTarget` MUST NOT exceed (Sv2 spec §5.3.21).
    /// [`update_channel`](Self::update_channel) keeps applying it.
    /// A later [`set_target`](Self::set_target) overrides it, until the next `update_channel` or
    /// `set_upstream_target`.
    ///
    /// As with [`set_target`](Self::set_target), a job keeps the target it was created or
    /// activated with; see [`get_job_target`](Self::get_job_target).
    ///
    /// Returns whether the channel's target changed.
    pub fn set_upstream_target(&mut self, upstream_target: Option<Target>) -> bool {
        self.upstream_target = upstream_target;
        let target = self.target_with_upstream();
        let changed = target != self.target;
        self.target = target;
        changed
    }

    // the target the channel works at: the easier of its hashrate target and the upstream
    // target, if any, within `requested_max_target`
    fn target_with_upstream(&self) -> Target {
        self.upstream_target
            .map_or(self.hashrate_target, |upstream_target| {
                self.hashrate_target
                    .max(upstream_target)
                    .min(self.requested_max_target)
            })
    }

    /// Updates the nominal hashrate for this channel.
    pub fn set_nominal_hashrate(&mut self, nominal_hashrate: f32) {
        self.nominal_hashrate = nominal_hashrate;
    }

    /// Sets whether this channel's nominal hashrate should be treated as stable.
    pub fn set_stable_hashrate(&mut self, stable_hashrate: bool) {
        self.stable_hashrate = stable_hashrate;
    }

    /// Returns whether this channel's nominal hashrate is treated as stable.
    pub fn get_stable_hashrate(&self) -> bool {
        self.stable_hashrate
    }

    /// Returns the requested maximum target for this channel.
    pub fn get_requested_max_target(&self) -> &Target {
        &self.requested_max_target
    }

    /// Returns the current target for this channel.
    ///
    /// Please note that this is the current target for the channel. Jobs created before the current target are associated with previously set targets, for which shares will be validated against; see [`get_job_target`](Self::get_job_target).
    pub fn get_target(&self) -> &Target {
        &self.target
    }

    /// Returns the target [`validate_share`](Self::validate_share) checks shares on the job with
    /// `job_id` against: `Some` exactly for the active job and the retained past jobs, `None`
    /// otherwise (unknown job id, future job not yet activated, evicted from the past jobs, or
    /// stale after a chain tip change).
    ///
    /// A job keeps the channel target it was created or activated with, so after
    /// [`set_target`](Self::set_target) the active job and the retained past jobs may be worth
    /// different targets. This is the target an accepted share must be credited at;
    /// [`get_target`](Self::get_target) applies to jobs created or activated from now on.
    pub fn get_job_target(&self, job_id: u32) -> Option<&Target> {
        self.job_id_to_target.get(&job_id)
    }

    /// Returns the nominal hashrate for this channel.
    pub fn get_nominal_hashrate(&self) -> f32 {
        self.nominal_hashrate
    }

    /// Updates channel configuration with a new nominal hashrate.
    ///
    /// Recomputes target difficulty and updates channel state.
    ///
    /// If the recomputed target is easier than the effective `requested_max_target`,
    /// the target is clamped to `requested_max_target`. An upstream target set with
    /// [`set_upstream_target`](Self::set_upstream_target) is then applied to it.
    ///
    /// Returns [`StandardChannelError::UpdateChannelInvalidNominalHashrate`] when
    /// `nominal_hashrate` cannot be converted into a valid target, and
    /// [`StandardChannelError::UpdateChannelInvalidMaxTarget`] when `requested_max_target` is
    /// zero (see the constructor). The channel is left unchanged in both error cases.
    ///
    /// This can be used in two scenarios:
    /// - Client sent `UpdateChannel` message, which contains a `requested_max_target` parameter
    ///   that's also used as input.
    /// - vardiff algorithm estimated a new nominal hashrate, in which case `requested_max_target`
    ///   is `None` and we use the value from the channel state (that was set either during channel
    ///   opening or some previous `UpdateChannel` message).
    pub fn update_channel(
        &mut self,
        nominal_hashrate: f32,
        requested_max_target: Option<Target>,
    ) -> Result<(), StandardChannelError> {
        let target = match hash_rate_to_target(
            nominal_hashrate.into(),
            self.expected_share_per_minute.into(),
        ) {
            Ok(target) => target,
            Err(_) => {
                return Err(StandardChannelError::UpdateChannelInvalidNominalHashrate(
                    ERROR_CODE_UPDATE_CHANNEL_INVALID_NOMINAL_HASHRATE,
                ));
            }
        };

        let requested_max_target = match requested_max_target {
            Some(ref requested_max_target) => *requested_max_target,
            None => self.requested_max_target,
        };

        // see OpenChannelInvalidMaxTarget
        if requested_max_target == Target::ZERO {
            return Err(StandardChannelError::UpdateChannelInvalidMaxTarget(
                ERROR_CODE_UPDATE_CHANNEL_MAX_TARGET_OUT_OF_RANGE,
            ));
        }

        // Clamp to max_target rather than error. The client declared max_target as
        // an acceptable difficulty floor, so using it when vardiff would otherwise
        // exceed it is always valid.
        let new_target = target.min(requested_max_target);

        self.hashrate_target = new_target;
        self.nominal_hashrate = nominal_hashrate;
        self.requested_max_target = requested_max_target;
        let old_target = self.target;
        self.target = self.target_with_upstream();

        // big-endian for display, just like in share validation
        debug!(
            "updating channel target \nold target:\t{}\nnew target:\t{}\nmax_target:\t{}",
            bytes_to_hex(&old_target.to_be_bytes()),
            bytes_to_hex(&self.target.to_be_bytes()),
            bytes_to_hex(&self.requested_max_target.to_be_bytes())
        );
        Ok(())
    }

    /// Returns the currently active job, if any.
    pub fn get_active_job(&self) -> Option<&StandardJob> {
        self.job_store.get_active_job()
    }
    /// Returns the job ID for a future job from a template ID, if any.
    pub fn get_future_job_id_from_template_id(&self, template_id: u64) -> Option<u32> {
        self.job_store
            .get_future_job_id_from_template_id(template_id)
    }

    /// Returns a reference to a future job from its job ID, if any.
    pub fn get_future_job(&self, job_id: u32) -> Option<&StandardJob> {
        self.job_store.get_future_job(job_id)
    }

    /// Returns a reference to a past job from its job ID, if any.
    ///
    /// At most `MAX_PAST_JOBS` past jobs are kept under the current chain tip (oldest
    /// evicted first).
    pub fn get_past_job(&self, job_id: u32) -> Option<&StandardJob> {
        self.job_store.get_past_job(job_id)
    }

    /// Returns a reference to a stale job from its job ID, if any.
    pub fn get_stale_job(&self, job_id: u32) -> Option<&StandardJob> {
        self.job_store.get_stale_job(job_id)
    }

    /// Returns the expected number of shares per minute for this channel.
    pub fn get_shares_per_minute(&self) -> f32 {
        self.expected_share_per_minute
    }

    /// Returns the current chain tip, if set.
    pub fn get_chain_tip(&self) -> Option<&ChainTip> {
        self.chain_tip.as_ref()
    }

    /// Only for testing purposes, not meant to be used in real apps.
    #[cfg(test)]
    fn set_chain_tip(&mut self, chain_tip: ChainTip) {
        self.update_chain_tip(chain_tip);
    }

    /// Returns a reference to the share accounting state for this channel.
    pub fn get_share_accounting(&self) -> &ShareAccounting {
        &self.share_accounting
    }

    /// Closes the current batch of accepted shares before it is full.
    ///
    /// Returns `true` if a `SubmitShares.Success` must be sent for it, see
    /// [`ShareAccounting::close_partial_batch`].
    #[must_use = "when this returns `true`, a `SubmitShares.Success` must be sent for the batch"]
    pub fn close_partial_share_batch(&mut self) -> bool {
        self.share_accounting.close_partial_batch()
    }

    /// Updates the channel state with a new job.
    ///
    /// If the template is a future template, the chain tip is not used. At most
    /// `MAX_FUTURE_JOBS` (16) future jobs are kept: storing a new one beyond that limit evicts
    /// the oldest.
    /// If the template is not a future template, the chain tip must be set, and the previous
    /// active job (if any) moves to past jobs, of which at most `MAX_PAST_JOBS` are kept
    /// (oldest evicted first).
    ///
    /// Only meant for usage on a Sv2 Pool Server or a Sv2 Job Declaration Client,
    /// but not on mining clients such as Mining Devices or Proxies.
    ///
    /// Only meant to be used in case we want to broadcast standard jobs.
    /// In case we want to broadcast extended jobs via group channel, use `on_group_channel_job`
    /// instead.
    ///
    /// Returns [`StandardChannelError::JobFactoryError`] wrapping
    /// [`JobFactoryError::ScriptSigSizeTooLarge`](crate::server::jobs::error::JobFactoryError::ScriptSigSizeTooLarge)
    /// if the template's `coinbase_prefix` pushes the assembled coinbase `scriptSig` past
    /// its budget. The constructor can only check against the spec's worst-case prefix (see
    /// [`JobFactory::fits_script_sig_budget`]), so this is where an out-of-spec Template Provider
    /// is caught.
    pub fn on_new_template(
        &mut self,
        template: NewTemplateOwned,
        coinbase_reward_outputs: Vec<TxOut>,
    ) -> Result<(), StandardChannelError> {
        match template.future_template {
            true => {
                let new_job = self
                    .job_factory
                    .new_standard_job(
                        self.channel_id,
                        None,
                        self.extranonce_prefix.as_bytes().to_vec(),
                        template.clone(),
                        coinbase_reward_outputs,
                    )
                    .map_err(StandardChannelError::JobFactoryError)?;
                self.job_store
                    .add_future_job(Some(template.template_id), new_job);
            }
            false => {
                match self.chain_tip.clone() {
                    // we can only create non-future jobs if we have a chain tip
                    None => return Err(StandardChannelError::ChainTipNotSet),
                    Some(chain_tip) => {
                        let new_job = self
                            .job_factory
                            .new_standard_job(
                                self.channel_id,
                                Some(chain_tip),
                                self.extranonce_prefix.as_bytes().to_vec(),
                                template.clone(),
                                coinbase_reward_outputs,
                            )
                            .map_err(StandardChannelError::JobFactoryError)?;

                        let job_id = new_job.get_job_id();
                        // add the new active job to the job store, dropping the evicted past
                        // job's target mapping (its shares degrade to InvalidJobId) before the
                        // new job's is recorded, as the evicted job may carry the same ID
                        if let Some(evicted_job_id) = self.job_store.add_active_job(new_job) {
                            self.job_id_to_target.remove(&evicted_job_id);
                        }
                        self.job_id_to_target.insert(job_id, self.target);
                    }
                }
            }
        }

        Ok(())
    }

    /// Used as an alternative to `on_new_template` when an extended job is meant to be broadcast
    /// to the group channel, instead of multiple standard jobs to diffferent standard channels.
    ///
    /// We use this method to update the channel state, so it can validate share from the job that
    /// was broadcasted to the group channel.
    ///
    /// The group's `version_rolling_allowed` is dropped by design: standard jobs always allow
    /// rolling within the general-purpose version mask, as specified by
    /// [`NewMiningJob`](mining_sv2::NewMiningJob). A group job's `false` cannot restrict rolling
    /// on standard channels.
    ///
    /// A non-future job is mined against this channel's chain tip, so an `ntime_start` below the
    /// tip's (the group channel built it under an older tip than this channel's) is refused with
    /// [`StandardChannelError::JobNtimeStartBelowChainTip`], leaving the channel unchanged.
    pub fn on_group_channel_job(
        &mut self,
        extended_job: ExtendedJob,
    ) -> Result<(), StandardChannelError> {
        let standard_job = StandardJob::from_group_extended_job(
            &extended_job,
            self.channel_id,
            self.extranonce_prefix.as_bytes().to_vec(),
        )
        .map_err(StandardChannelError::StandardJobError)?;

        match standard_job.is_future() {
            true => {
                self.job_store
                    .add_future_job(standard_job.get_origin().template_id(), standard_job);
            }
            false => {
                // the job is mined against this channel's chain tip, whose ntime_start is the
                // smallest nTime available for it; a job allowing earlier shares would have them
                // carry a timestamp the tip declared unavailable
                if let Some(ntime_start) = standard_job.get_ntime_start() {
                    if self
                        .chain_tip
                        .as_ref()
                        .is_some_and(|chain_tip| ntime_start < chain_tip.ntime_start())
                    {
                        return Err(StandardChannelError::JobNtimeStartBelowChainTip);
                    }
                }

                let job_id = standard_job.get_job_id();
                // add the new active job to the job store, dropping the evicted past job's
                // target mapping (its shares degrade to InvalidJobId) before the new job's is
                // recorded, as the evicted job may carry the same ID
                if let Some(evicted_job_id) = self.job_store.add_active_job(standard_job) {
                    self.job_id_to_target.remove(&evicted_job_id);
                }
                self.job_id_to_target.insert(job_id, self.target);
            }
        }

        Ok(())
    }

    /// Stores a [`PrebuiltJob`].
    ///
    /// The job is served as the `NewMiningJob` (§5.3.15) whose merkle root is computed from
    /// `coinbase_tx_prefix || extranonce_prefix || coinbase_tx_suffix` and the merkle path, with
    /// this channel's extranonce prefix. Without an `ntime_start`, the job is kept for activation
    /// by [`activate_future_job`](Self::activate_future_job); with one, it requires the chain
    /// tip, is active under it and moves the previously active job to past jobs, as
    /// [`on_new_template`](Self::on_new_template) does, and
    /// [`validate_share`](Self::validate_share) bounds its shares by that `ntime_start`.
    ///
    /// Returns the job ID, which identifies the job to the miner and to
    /// [`activate_future_job`](Self::activate_future_job).
    ///
    /// The following errors leave the channel unchanged.
    ///
    /// - [`StandardChannelError::ChainTipNotSet`] for an active job without a chain tip.
    /// - [`StandardChannelError::JobNtimeStartBelowChainTip`] for an active job whose
    ///   `ntime_start` is below the tip's, which §5.3.15 forbids.
    /// - [`StandardChannelError::JobFactoryError`] wrapping
    ///   [`JobFactoryError::InvalidPrebuiltCoinbase`](crate::server::jobs::error::JobFactoryError::InvalidPrebuiltCoinbase)
    ///   if the transaction fails to deserialize as a coinbase with a zero-filled extranonce
    ///   of the same length as this channel's prefix.
    ///
    /// The factory then assigns a job ID. If computing the merkle root with the channel's
    /// actual prefix fails, [`StandardChannelError::StandardJobError`] wraps
    /// [`StandardJobError::FailedToCalculateMerkleRoot`](crate::server::jobs::error::StandardJobError::FailedToCalculateMerkleRoot).
    /// This consumes the job ID without storing the job.
    pub fn on_prebuilt_job(&mut self, job: PrebuiltJob) -> Result<u32, StandardChannelError> {
        if let Some(ntime_start) = job.ntime_start {
            let chain_tip = self
                .chain_tip
                .as_ref()
                .ok_or(StandardChannelError::ChainTipNotSet)?;
            // the job is mined against this channel's chain tip, whose ntime_start is the
            // smallest nTime available for it; a job allowing earlier shares would have them
            // carry a timestamp the tip declared unavailable. Refused here, before the factory
            // mints a job id, so the channel is left unchanged; on_group_channel_job checks it
            // again on the install, so the import path keeps its own guard
            if ntime_start < chain_tip.ntime_start() {
                return Err(StandardChannelError::JobNtimeStartBelowChainTip);
            }
        }
        // the job is built as the extended job a group channel would broadcast for the same
        // bytes, and installed the way a group job is imported, so both paths serve the same
        // NewMiningJob
        let extended_job = self
            .job_factory
            .new_extended_job_from_prebuilt_job(
                self.channel_id,
                vec![], // empty extranonce prefix, as on_group_channel_job sets the channel's
                job,
                self.extranonce_prefix.len(),
            )
            .map_err(StandardChannelError::JobFactoryError)?;
        let job_id = extended_job.get_job_id();
        self.on_group_channel_job(extended_job)?;
        Ok(job_id)
    }

    /// Activates the future job `job_id` under `chain_tip`, the way
    /// [`on_set_new_prev_hash`](Self::on_set_new_prev_hash) activates the job of a template: the
    /// channel's `SetNewPrevHash` (§5.3.17) names the job by `job_id` and carries the tip. For a
    /// [`PrebuiltJob`] this is the only way to activate
    /// it, as no Template Distribution message refers to it.
    ///
    /// The previously active job and all past jobs go stale, the other future jobs are dropped,
    /// and the chain tip is updated; accepted-share hashes are retained for the current
    /// `prev_hash` and the [`crate::PAST_PREV_HASHES`] most recently left ones, see
    /// [`ShareAccounting::set_prev_hash`]. Returns [`StandardChannelError::JobIdNotFound`] if no
    /// future job carries `job_id`, leaving the channel unchanged.
    pub fn activate_future_job(
        &mut self,
        job_id: u32,
        chain_tip: ChainTip,
    ) -> Result<(), StandardChannelError> {
        if !self
            .job_store
            .activate_future_job(job_id, chain_tip.ntime_start())
        {
            return Err(StandardChannelError::JobIdNotFound);
        }

        // clear the job id to target mapping only after a successful activation,
        // so that an early-return error path does not corrupt channel state.
        self.job_id_to_target.clear();

        // associate the new active job with the current target
        self.job_id_to_target.insert(job_id, self.target);

        self.update_chain_tip(chain_tip);

        Ok(())
    }

    /// Updates the chain tip, telling share accounting which `prev_hash` shares are now mined
    /// on, see [`ShareAccounting::set_prev_hash`].
    fn update_chain_tip(&mut self, chain_tip: ChainTip) {
        self.share_accounting.set_prev_hash(chain_tip.prev_hash());
        self.chain_tip = Some(chain_tip);
    }

    /// Updates the channel state with a new `SetNewPrevHash` message.
    ///
    /// If there are future jobs, the active job is set to the job with the given `template_id`,
    /// see [`activate_future_job`](Self::activate_future_job).
    /// If future jobs are queued but none matches the `template_id`, returns an error, leaving
    /// the chain tip untouched.
    ///
    /// If no future jobs are queued, the peer is not conforming to the Template Distribution
    /// Protocol, which requires at least one future `NewTemplate` before every `SetNewPrevHash`.
    /// The message is still applied rather than rejected: its chain-tip fields are self-contained
    /// and remain usable, so discarding them would only leave this channel validating shares
    /// against a dead tip. The active job (if any) is marked stale and the chain tip is updated.
    ///
    /// All past jobs are cleared.
    ///
    /// Accepted-share hashes are retained across the tip change, for the current `prev_hash` and
    /// the [`crate::PAST_PREV_HASHES`] most recently left ones, see
    /// [`ShareAccounting::set_prev_hash`].
    pub fn on_set_new_prev_hash(
        &mut self,
        set_new_prev_hash: SetNewPrevHash,
    ) -> Result<(), StandardChannelError> {
        if !self.job_store.has_future_jobs() {
            // a chain-tip update with no queued future template means the peer broke
            // the protocol, but the tip itself is still usable, so recover instead of
            // leaving this channel committed to a dead prev_hash.
            warn!(
                "SetNewPrevHash with no queued future template: non-conforming Template \
                 Distribution peer, recovering the chain tip"
            );
            //
            // demote the previously-active job to past so that the subsequent
            // mark_past_jobs_as_stale call moves it into the stale set. without this,
            // a late share for the still-active old job would skip the stale check in
            // validate_share and panic on the missing job_id_to_target entry that we
            // just cleared.
            self.job_store.deactivate_job();
            self.job_store.mark_past_jobs_as_stale();
            // there is no active job in this branch, so any previous job target
            // mappings are obsolete after the chain tip update.
            self.job_id_to_target.clear();
            self.update_chain_tip(set_new_prev_hash.into());
            return Ok(());
        }

        // try to activate the future job, and also mark past jobs as stale
        let job_id = self
            .job_store
            .get_future_job_id_from_template_id(set_new_prev_hash.template_id)
            .ok_or(StandardChannelError::TemplateIdNotFound)?;
        self.activate_future_job(job_id, set_new_prev_hash.into())
    }

    /// Validates a submitted share and updates accounting state.
    ///
    /// Returns the result of share validation, including block found, valid share, duplicate, or
    /// error if the share is stale, does not meet target, or has ntime outside
    /// `[ntime_start, ntime_start + MAX_FUTURE_BLOCK_TIME]`, where `ntime_start` is the referenced
    /// job's: the chain tip's for jobs built from a template or activated under it, the given one
    /// for jobs installed via [`on_prebuilt_job`](Self::on_prebuilt_job), and the group job's
    /// own for jobs installed via [`on_group_channel_job`](Self::on_group_channel_job) (see
    /// [`MAX_FUTURE_BLOCK_TIME`] for why this upper bound is clockless).
    ///
    /// A block is reported when the share hash meets the network target the tip's `nbits`
    /// encodes; a stricter Template Distribution `SetNewPrevHash.target` is not consulted, as
    /// [`ChainTip`] does not carry it. Such a block may still miss the job target (a
    /// legitimate state on networks whose target is easier than the channel's share target).
    /// Credited work is a threshold the hash met, never the hash's own difficulty: the job
    /// difficulty when the hash meets the job target, otherwise the network difficulty.
    pub fn validate_share(
        &mut self,
        share: SubmitSharesStandardOwned,
    ) -> Result<ShareValidationResult, ShareValidationError> {
        // the accepted-share dedup cache is a hard budget on servers: forgetting a
        // still-valid hash would re-enable duplicate-share replay, so once the budget is hit
        // the channel must be closed by the embedding application
        if self.share_accounting.is_seen_shares_budget_exhausted() {
            return Err(ShareValidationError::SeenSharesBudgetExhausted);
        }

        let job_id = share.job_id;

        // check if job_id is active job
        let is_active_job = self
            .job_store
            .get_active_job()
            .is_some_and(|job| job.get_job_id() == job_id);

        // check if job_id is past job
        let is_past_job = self.job_store.get_past_job(job_id).is_some();

        // check if job_id is stale job
        let is_stale_job = self.job_store.get_stale_job(job_id).is_some();

        if is_stale_job {
            self.share_accounting
                .increment_rejected_shares(ERROR_CODE_SUBMIT_SHARES_STALE_SHARE);
            return Err(ShareValidationError::Stale(
                ERROR_CODE_SUBMIT_SHARES_STALE_SHARE,
            ));
        }

        // if job_id is not active, past or stale, return error
        if !is_active_job && !is_past_job && !is_stale_job {
            self.share_accounting
                .increment_rejected_shares(ERROR_CODE_SUBMIT_SHARES_INVALID_JOB_ID);
            return Err(ShareValidationError::InvalidJobId(
                ERROR_CODE_SUBMIT_SHARES_INVALID_JOB_ID,
            ));
        }

        let job = if is_active_job {
            self.job_store
                .get_active_job()
                .expect("active job must exist")
        } else if is_past_job {
            self.job_store
                .get_past_job(job_id)
                .expect("past job must exist")
        } else {
            self.job_store
                .get_stale_job(job_id)
                .expect("stale job must exist")
        };

        let Some(job_target) = self.job_id_to_target.get(&job_id) else {
            self.share_accounting
                .increment_rejected_shares(ERROR_CODE_SUBMIT_SHARES_INVALID_JOB_ID);
            return Err(ShareValidationError::InvalidJobId(
                ERROR_CODE_SUBMIT_SHARES_INVALID_JOB_ID,
            ));
        };

        let merkle_root = job.get_merkle_root().to_array();

        let chain_tip = self
            .chain_tip
            .as_ref()
            .ok_or(ShareValidationError::NoChainTip)?;

        let prev_hash = chain_tip.prev_hash();
        let nbits = CompactTarget::from_consensus(chain_tip.nbits());

        // the share's ntime is bounded by the ntime_start of the job it references: a job built
        // by this channel from a template takes it from the chain tip at creation, a future job
        // receives it from the SetNewPrevHash that activates it, a prebuilt job carries the one
        // the application gave it, and a job installed via on_group_channel_job carries the
        // group job's own, which differs from this channel's tip if the application fans the
        // group job out before updating the tip. Every active or past job carries one: a job
        // without it is a future job, which is never mined on.
        let job_ntime_start = job
            .get_ntime_start()
            .expect("active and past jobs carry an ntime_start");

        if share.ntime < job_ntime_start {
            self.share_accounting
                .increment_rejected_shares(ERROR_CODE_SUBMIT_SHARES_INVALID_SHARE);
            return Err(ShareValidationError::Invalid(
                ERROR_CODE_SUBMIT_SHARES_INVALID_SHARE,
            ));
        }

        // consensus caps block timestamps at ~2h in the future; the allowance is anchored at the
        // receipt of the message that supplied ntime_start, since this crate has no clock (see
        // MAX_FUTURE_BLOCK_TIME)
        if share.ntime > job_ntime_start.saturating_add(MAX_FUTURE_BLOCK_TIME) {
            self.share_accounting
                .increment_rejected_shares(ERROR_CODE_SUBMIT_SHARES_INVALID_SHARE);
            return Err(ShareValidationError::Invalid(
                ERROR_CODE_SUBMIT_SHARES_INVALID_SHARE,
            ));
        }

        // Only the non-rollable version bits are compared: `!VERSION_ROLLING_MASK` zeroes
        // the BIP323 general-purpose bits the miner may change, so any remaining difference
        // from the job's advertised version means an unauthorized change. Standard channels
        // always allow version rolling within the mask.
        if (share.version & !VERSION_ROLLING_MASK) != (job.get_version() & !VERSION_ROLLING_MASK) {
            self.share_accounting.increment_rejected_shares(
                ERROR_CODE_SUBMIT_SHARES_INVALID_NON_ROLLABLE_VERSION_BIT,
            );
            return Err(ShareValidationError::Invalid(
                ERROR_CODE_SUBMIT_SHARES_INVALID_NON_ROLLABLE_VERSION_BIT,
            ));
        }

        // create the header for validation
        let header = Header {
            version: Version::from_consensus(share.version as i32),
            prev_blockhash: u256_to_block_hash(prev_hash.clone()),
            merkle_root: (*Hash::from_bytes_ref(&merkle_root)).into(),
            time: share.ntime,
            bits: nbits,
            nonce: share.nonce,
        };

        // convert the header hash to a target type for easy comparison
        let share_hash = header.block_hash();
        let share_raw_hash: [u8; 32] = *share_hash.to_raw_hash().as_ref();
        let share_hash_target = Target::from_le_bytes(share_raw_hash);
        let share_hash_as_diff = share_hash_target.difficulty_float();
        let network_target = Target::from_compact(nbits);

        // print hash_as_target and self.target as human readable hex
        let share_hash_target_bytes = share_hash_target.to_be_bytes();
        let job_target_bytes = job_target.to_be_bytes();

        debug!(
            "share validation \nshare:\t\t{}\njob target:\t{}\nnetwork target:\t{}",
            bytes_to_hex(&share_hash_target_bytes),
            bytes_to_hex(&job_target_bytes),
            format!("{:x}", network_target)
        );

        // check if a block was found
        if network_target.is_met_by(share_hash) {
            if self
                .share_accounting
                .is_share_seen(share_hash.to_raw_hash())
            {
                self.share_accounting
                    .increment_rejected_shares(ERROR_CODE_SUBMIT_SHARES_DUPLICATE_SHARE);
                return Err(ShareValidationError::DuplicateShare(
                    ERROR_CODE_SUBMIT_SHARES_DUPLICATE_SHARE,
                ));
            }
            // credit a threshold, never the hash's own difficulty: the job difficulty when the
            // hash meets the job target, otherwise the network difficulty (the network target
            // may be easier than the job target, e.g. on regtest/testnet)
            let block_work = if share_hash_target <= *job_target {
                job_target.difficulty_float()
            } else {
                network_target.difficulty_float()
            };
            self.share_accounting.update_share_accounting(
                block_work,
                share.sequence_number,
                share_hash.to_raw_hash(),
            );
            self.share_accounting.increment_blocks_found();
            self.share_accounting.update_best_diff(share_hash_as_diff);
            self.share_accounting.mark_batch_acknowledged();

            // the job's prefix, not the channel's current one: `set_extranonce_prefix` may have
            // rotated it since this job was created, and the job's `merkle_root` is committed to
            // the job's prefix
            let mut coinbase = job.get_coinbase_tx_prefix().to_vec();
            coinbase.extend_from_slice(job.get_extranonce_prefix());
            coinbase.extend_from_slice(job.get_coinbase_tx_suffix());

            return Ok(ShareValidationResult::BlockFound(
                share_hash.to_raw_hash(),
                job.get_origin().template_id(),
                coinbase,
            ));
        }

        // check if the share hash meets the job target
        if share_hash_target <= *job_target {
            if self
                .share_accounting
                .is_share_seen(share_hash.to_raw_hash())
            {
                self.share_accounting
                    .increment_rejected_shares(ERROR_CODE_SUBMIT_SHARES_DUPLICATE_SHARE);
                return Err(ShareValidationError::DuplicateShare(
                    ERROR_CODE_SUBMIT_SHARES_DUPLICATE_SHARE,
                ));
            }

            self.share_accounting.update_share_accounting(
                job_target.difficulty_float(),
                share.sequence_number,
                share_hash.to_raw_hash(),
            );

            // update the best diff
            self.share_accounting.update_best_diff(share_hash_as_diff);

            Ok(ShareValidationResult::Valid(share_hash.to_raw_hash()))
        } else {
            self.share_accounting
                .increment_rejected_shares(ERROR_CODE_SUBMIT_SHARES_DIFFICULTY_TOO_LOW);
            Err(ShareValidationError::DoesNotMeetTarget(
                ERROR_CODE_SUBMIT_SHARES_DIFFICULTY_TOO_LOW,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        chain_tip::ChainTip,
        extranonce_manager::{
            AllocatedExtranoncePrefix, ExtranonceAllocator, ExtranonceAllocatorError,
            ExtranoncePrefix, ExtranoncePrefixError,
        },
        server::{
            error::StandardChannelError,
            group::GroupChannel,
            jobs::{
                error::JobFactoryError,
                factory::MAX_COINBASE_PREFIX_SIZE,
                job_store::{MAX_FUTURE_JOBS, MAX_PAST_JOBS},
                JobOrigin, PrebuiltJob,
            },
            share_accounting::{ShareValidationError, ShareValidationResult},
            standard::StandardChannel,
        },
        target::bytes_to_hex,
        MAX_EXTRANONCE_LEN, MAX_SCRIPT_SIG_SIZE,
    };
    use binary_sv2::Sv2OptionOwned as Sv2Option;
    use bitcoin::{
        consensus::deserialize,
        hashes::{sha256d::Hash, Hash as _},
        transaction::TxOut,
        Amount, ScriptBuf, Target, Transaction,
    };
    use mining_sv2::{
        NewMiningJobOwned as NewMiningJob, SubmitSharesStandardOwned,
        ERROR_CODE_OPEN_MINING_CHANNEL_MAX_TARGET_OUT_OF_RANGE,
        ERROR_CODE_SUBMIT_SHARES_DIFFICULTY_TOO_LOW,
        ERROR_CODE_SUBMIT_SHARES_INVALID_NON_ROLLABLE_VERSION_BIT,
        ERROR_CODE_UPDATE_CHANNEL_MAX_TARGET_OUT_OF_RANGE,
    };
    use std::convert::TryInto;
    use template_distribution_sv2::{
        NewTemplateOwned as NewTemplate, SetNewPrevHashOwned as SetNewPrevHashTdp,
    };

    const SATS_AVAILABLE_IN_TEMPLATE: u64 = 5000000000;

    #[test]
    fn test_future_job_activation_flow() {
        // note:
        // the messages on this test were collected from a sane message flow
        // we use them as test vectors to assert correct behavior of job creation
        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();

        let max_target = Target::from_le_bytes([0xff; 32]);
        let nominal_hashrate = 10.0;
        let share_batch_size = 100;
        let expected_share_per_minute = 1.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: true,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        // match the original script format used to generate the coinbase_reward_outputs for the
        // expected job
        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        assert!(!standard_channel.job_store.has_future_jobs());

        standard_channel
            .on_new_template(template.clone(), coinbase_reward_outputs)
            .unwrap();

        let expected_future_standard_job = NewMiningJob {
            channel_id: standard_channel_id,
            job_id: 1,
            merkle_root: [
                244, 175, 251, 103, 170, 111, 89, 111, 245, 253, 167, 99, 126, 231, 170, 153, 174,
                69, 251, 243, 5, 119, 145, 76, 19, 107, 215, 155, 166, 36, 228, 210,
            ]
            .into(),
            version: 536870912,
            ntime_start: Sv2Option::new(None),
        };

        let future_standard_job_from_channel = standard_channel.get_future_job(1).unwrap().clone();
        assert_eq!(
            future_standard_job_from_channel.get_job_message(),
            &expected_future_standard_job
        );

        let ntime = 1747092633;
        let set_new_prev_hash = SetNewPrevHashTdp {
            template_id: template.template_id,
            prev_hash: [
                200, 53, 253, 129, 214, 31, 43, 84, 179, 58, 58, 76, 128, 213, 24, 53, 38, 144,
                205, 88, 172, 20, 251, 22, 217, 141, 21, 221, 21, 0, 0, 0,
            ]
            .into(),
            ntime_start: ntime,
            n_bits: 503543726,
            target: [
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                174, 119, 3, 0, 0,
            ]
            .into(),
        };

        standard_channel
            .on_set_new_prev_hash(set_new_prev_hash)
            .unwrap();
        let mut previously_future_job = future_standard_job_from_channel.clone();
        previously_future_job.activate(ntime);

        let activated_job = standard_channel.get_active_job().unwrap();

        // assert that the activated job is the same as the previously future job
        assert_eq!(
            activated_job.get_job_message(),
            previously_future_job.get_job_message()
        );
    }

    #[test]
    fn test_non_future_job_creation_flow() {
        // note:
        // the messages on this test were collected from a sane message flow
        // we use them as test vectors to assert correct behavior of job creation

        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();

        let max_target = Target::from_le_bytes([0xff; 32]);
        let nominal_hashrate = 10.0;
        let share_batch_size = 100;
        let expected_share_per_minute = 1.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        let ntime = 1747092633;
        let prev_hash = [
            200, 53, 253, 129, 214, 31, 43, 84, 179, 58, 58, 76, 128, 213, 24, 53, 38, 144, 205,
            88, 172, 20, 251, 22, 217, 141, 21, 221, 21, 0, 0, 0,
        ]
        .into();
        let nbits = 503543726;

        let chain_tip = ChainTip::new(prev_hash, nbits, ntime);
        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        // match the original script format used to generate the coinbase_reward_outputs for the
        // expected job
        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        standard_channel.set_chain_tip(chain_tip);
        standard_channel
            .on_new_template(template.clone(), coinbase_reward_outputs)
            .unwrap();

        let expected_active_standard_job = NewMiningJob {
            channel_id: standard_channel_id,
            job_id: 1,
            merkle_root: [
                244, 175, 251, 103, 170, 111, 89, 111, 245, 253, 167, 99, 126, 231, 170, 153, 174,
                69, 251, 243, 5, 119, 145, 76, 19, 107, 215, 155, 166, 36, 228, 210,
            ]
            .into(),
            version: 536870912,
            ntime_start: Sv2Option::new(Some(ntime)),
        };

        let active_standard_job_from_channel = standard_channel.get_active_job().unwrap().clone();

        assert_eq!(
            active_standard_job_from_channel.get_job_message(),
            &expected_active_standard_job
        );
    }

    #[test]
    fn test_share_validation_block_found() {
        // note:
        // the messages on this test were collected from a sane message flow
        // we use them as test vectors to assert correct behavior of job creation

        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        // a max_target harder than the network target (7fffff..) but met by the pre-mined
        // block hash (3c34f63d..); with one share per second the derived target (7fff..ff)
        // exceeds it, so the channel target clamps to it and the block earns the job
        // difficulty, not the network one
        let mut max_target_bytes = [0u8; 32];
        max_target_bytes[31] = 0x70;
        let max_target = Target::from_le_bytes(max_target_bytes);
        let nominal_hashrate = 1.0;
        let share_batch_size = 100;
        let expected_share_per_minute = 60.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        // channel target: 7000000000000000000000000000000000000000000000000000000000000000 (clamped to max_target)
        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        // match the original script format used to generate the coinbase_reward_outputs for the
        // expected job
        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        // network target: 7fffff0000000000000000000000000000000000000000000000000000000000
        let ntime = 1745596910;
        let prev_hash = [
            251, 175, 106, 40, 35, 87, 122, 90, 58, 51, 78, 32, 202, 236, 228, 36, 154, 174, 206,
            144, 147, 195, 21, 224, 195, 103, 214, 189, 51, 190, 24, 98,
        ]
        .into();
        let n_bits = 545259519;
        let chain_tip = ChainTip::new(prev_hash, n_bits, ntime);

        // prepare standard channel with non-future job
        standard_channel.set_chain_tip(chain_tip);
        standard_channel
            .on_new_template(template.clone(), coinbase_reward_outputs)
            .unwrap();

        let active_standard_job = standard_channel.get_active_job().unwrap();

        // this share has hash 3c34f63de61283c907b68e3127146d7d11f1fb14e50020a8317a292d11e2dab6
        // which satisfied the network target
        // 7fffff0000000000000000000000000000000000000000000000000000000000
        let share_valid_block = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 0,
            job_id: active_standard_job.get_job_id(),
            nonce: 0,
            ntime: 1745596932,
            version: 536870912,
        };

        let res = standard_channel.validate_share(share_valid_block.clone());

        assert!(matches!(
            res,
            Ok(ShareValidationResult::BlockFound(_, _, _))
        ));
        assert_eq!(
            standard_channel.get_share_accounting().get_blocks_found(),
            1
        );
        // the hash also meets the job target, so the block earns the job difficulty
        assert_eq!(
            standard_channel.get_share_accounting().get_share_work_sum(),
            max_target.difficulty_float()
        );
        // a block is the best share the channel has seen
        assert!(standard_channel.get_share_accounting().get_best_diff() > 0.0);

        // re-submitting the same valid block must be rejected as duplicate
        let res = standard_channel.validate_share(share_valid_block);
        assert!(matches!(
            res.unwrap_err(),
            ShareValidationError::DuplicateShare(_)
        ));
        assert_eq!(
            standard_channel.get_share_accounting().get_blocks_found(),
            1
        );
    }

    #[test]
    fn test_share_validation_block_found_without_witness_commitment() {
        // a template without a witness commitment output: BIP141 then forbids witness data in
        // the block, so the coinbase of a found block must carry no witness
        let standard_channel_id = 1;
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            Target::from_le_bytes([0xff; 32]),
            1.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![82, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967295,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 0,
            coinbase_tx_outputs: Vec::<u8>::new().try_into().unwrap(),
            coinbase_tx_locktime: 0,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        // network target: 7fffff0000000000000000000000000000000000000000000000000000000000
        let prev_hash = [
            251, 175, 106, 40, 35, 87, 122, 90, 58, 51, 78, 32, 202, 236, 228, 36, 154, 174, 206,
            144, 147, 195, 21, 224, 195, 103, 214, 189, 51, 190, 24, 98,
        ]
        .into();
        let chain_tip = ChainTip::new(prev_hash, 545259519, 1745596910);
        standard_channel.set_chain_tip(chain_tip);
        standard_channel
            .on_new_template(template, coinbase_reward_outputs.clone())
            .unwrap();
        let active_standard_job = standard_channel.get_active_job().unwrap();
        let job_id = active_standard_job.get_job_id();
        let job_merkle_root = active_standard_job.get_merkle_root().to_array();

        // this share has hash 41795802f79ee046f7b5920c9efbf791a8e492c0850c40943319d4c3522c51a3
        // which satisfies the network target
        let share_valid_block = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 0,
            job_id,
            nonce: 2,
            ntime: 1745596932,
            version: 536870912,
        };

        let Ok(ShareValidationResult::BlockFound(_, _, serialized_coinbase)) =
            standard_channel.validate_share(share_valid_block)
        else {
            panic!("expected BlockFound");
        };

        let coinbase: Transaction = deserialize(&serialized_coinbase).unwrap();
        assert!(coinbase.input[0].witness.is_empty());
        assert_eq!(coinbase.output, coinbase_reward_outputs);
        // merkle_path is empty in this template, so the merkle root IS the coinbase txid
        let coinbase_txid: [u8; 32] = *coinbase.compute_txid().as_ref();
        assert_eq!(coinbase_txid, job_merkle_root);
        assert!(coinbase.input[0]
            .script_sig
            .as_bytes()
            .ends_with(&extranonce_prefix));
    }

    #[test]
    fn test_share_validation_block_found_below_job_target_earns_network_difficulty() {
        // reuses the pre-mined share from test_share_validation_block_found: its hash
        // 3c34f63de61283c907b68e3127146d7d11f1fb14e50020a8317a292d11e2dab6 meets the network
        // target but misses this channel's target of 1, whose difficulty is far above u64::MAX
        // and would saturate the wire-facing batch work sum if credited in full
        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let mut tiny_target_bytes = [0u8; 32];
        tiny_target_bytes[0] = 1;
        let tiny_max_target = Target::from_le_bytes(tiny_target_bytes);
        assert!(tiny_max_target.difficulty_float() > u64::MAX as f64);
        let nominal_hashrate = 1.0;
        let share_batch_size = 100;
        let expected_share_per_minute = 1.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix).unwrap(),
            tiny_max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        // network target: 7fffff0000000000000000000000000000000000000000000000000000000000
        let ntime = 1745596910;
        let prev_hash = [
            251, 175, 106, 40, 35, 87, 122, 90, 58, 51, 78, 32, 202, 236, 228, 36, 154, 174, 206,
            144, 147, 195, 21, 224, 195, 103, 214, 189, 51, 190, 24, 98,
        ]
        .into();
        let n_bits = 545259519;
        let chain_tip = ChainTip::new(prev_hash, n_bits, ntime);

        standard_channel.set_chain_tip(chain_tip);
        standard_channel
            .on_new_template(template, coinbase_reward_outputs)
            .unwrap();

        let active_standard_job = standard_channel.get_active_job().unwrap();

        let share_valid_block = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 0,
            job_id: active_standard_job.get_job_id(),
            nonce: 0,
            ntime: 1745596932,
            version: 536870912,
        };

        let res = standard_channel.validate_share(share_valid_block);
        let Ok(ShareValidationResult::BlockFound(share_hash, _, _)) = res else {
            panic!("a network-valid block must still be propagated");
        };

        // the hash misses the job target, so the block earns the network difficulty
        let raw_share_hash: [u8; 32] = *share_hash.as_ref();
        assert!(Target::from_le_bytes(raw_share_hash) > tiny_max_target);
        let network_difficulty =
            Target::from_compact(bitcoin::CompactTarget::from_consensus(n_bits)).difficulty_float();
        let accounting = standard_channel.get_share_accounting();
        assert_eq!(accounting.get_share_work_sum(), network_difficulty);
        assert_eq!(
            accounting.get_last_batch_work_sum(),
            network_difficulty as u64
        );
    }

    #[test]
    fn test_share_validation_ntime_below_ntime_start() {
        // Regression test: a share with ntime < ntime_start must be rejected.
        // Reuses the block-found test vectors but sets ntime_start one second
        // above the share's ntime.
        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let nominal_hashrate = 1.0;
        let share_batch_size = 100;
        let expected_share_per_minute = 1.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0];
        script_bytes.push(20);
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        let prev_hash = [
            251, 175, 106, 40, 35, 87, 122, 90, 58, 51, 78, 32, 202, 236, 228, 36, 154, 174, 206,
            144, 147, 195, 21, 224, 195, 103, 214, 189, 51, 190, 24, 98,
        ]
        .into();
        let n_bits = 545259519;
        // set ntime_start one second above the share's ntime (1745596932 + 1)
        let chain_tip = ChainTip::new(prev_hash, n_bits, 1745596933);

        standard_channel.set_chain_tip(chain_tip);
        standard_channel
            .on_new_template(template.clone(), coinbase_reward_outputs)
            .unwrap();

        let active_standard_job = standard_channel.get_active_job().unwrap();

        let share_below_ntime_start = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 0,
            job_id: active_standard_job.get_job_id(),
            nonce: 0,
            ntime: 1745596932,
            version: 536870912,
        };

        let res = standard_channel.validate_share(share_below_ntime_start);

        assert!(matches!(res.unwrap_err(), ShareValidationError::Invalid(_)));
        assert_eq!(
            standard_channel.get_share_accounting().get_blocks_found(),
            0
        );
    }

    #[test]
    fn test_share_validation_block_found_after_extranonce_prefix_rotation() {
        // note:
        // same test vectors as `test_share_validation_block_found`, plus an extranonce prefix
        // rotation (to a prefix of a different length) in between job creation and share
        // submission.
        //
        // the job (and therefore its merkle root, and therefore the winning nonce) is committed to
        // the prefix that was current at `on_new_template` time, so the coinbase reconstructed on
        // BlockFound must also be committed to that same prefix.

        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let nominal_hashrate = 1.0;
        let share_batch_size = 100;
        let expected_share_per_minute = 1.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        // channel target: 04325c53ef368eb04325c53ef368eb04325c53ef368eb04325c53ef368eb0431
        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        // match the original script format used to generate the coinbase_reward_outputs for the
        // expected job
        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        // network target: 7fffff0000000000000000000000000000000000000000000000000000000000
        let ntime = 1745596910;
        let prev_hash = [
            251, 175, 106, 40, 35, 87, 122, 90, 58, 51, 78, 32, 202, 236, 228, 36, 154, 174, 206,
            144, 147, 195, 21, 224, 195, 103, 214, 189, 51, 190, 24, 98,
        ]
        .into();
        let n_bits = 545259519;
        let chain_tip = ChainTip::new(prev_hash, n_bits, ntime);

        // prepare standard channel with non-future job
        standard_channel.set_chain_tip(chain_tip);
        standard_channel
            .on_new_template(template.clone(), coinbase_reward_outputs)
            .unwrap();

        // capture what the job is committed to, before rotating the channel's prefix
        let active_standard_job = standard_channel.get_active_job().unwrap();
        let job_id = active_standard_job.get_job_id();
        let job_merkle_root = active_standard_job.get_merkle_root().to_array();
        let job_extranonce_prefix = active_standard_job.get_extranonce_prefix().to_vec();
        assert_eq!(job_extranonce_prefix, extranonce_prefix);

        // rotate the channel to a prefix of a different length
        let rotated_extranonce_prefix = vec![0xab; 16];
        standard_channel
            .set_extranonce_prefix(
                AllocatedExtranoncePrefix::for_test(rotated_extranonce_prefix).unwrap(),
            )
            .unwrap();

        // this share has hash 3c34f63de61283c907b68e3127146d7d11f1fb14e50020a8317a292d11e2dab6
        // which satisfied the network target
        // 7fffff0000000000000000000000000000000000000000000000000000000000
        let share_valid_block = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 0,
            job_id,
            nonce: 0,
            ntime: 1745596932,
            version: 536870912,
        };

        let Ok(ShareValidationResult::BlockFound(_, _, serialized_coinbase)) =
            standard_channel.validate_share(share_valid_block)
        else {
            panic!("expected BlockFound");
        };

        let coinbase: Transaction = deserialize(&serialized_coinbase).unwrap();
        // the witness reserved value the block's witness commitment depends on
        assert_eq!(coinbase.input[0].witness.to_vec(), vec![vec![0u8; 32]]);

        // merkle_path is empty in this template, so the merkle root IS the coinbase txid
        let coinbase_txid: [u8; 32] = *coinbase.compute_txid().as_ref();
        assert_eq!(coinbase_txid, job_merkle_root);

        // the scriptSig must push the job's extranonce prefix, with a matching OP_PUSHBYTES opcode
        let script_sig = coinbase.input[0].script_sig.as_bytes();
        let extranonce_start = script_sig.len() - job_extranonce_prefix.len();
        assert_eq!(
            script_sig[extranonce_start - 1],
            job_extranonce_prefix.len() as u8
        );
        assert_eq!(&script_sig[extranonce_start..], &job_extranonce_prefix[..]);
    }

    #[test]
    fn test_share_validation_block_found_on_group_channel_job() {
        // A job installed via on_group_channel_job shares the group job's coinbase, so the
        // coinbase returned on BlockFound must carry the group job's outputs and hash to the
        // job's merkle root.
        let standard_channel_id = 1;
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            1.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        // network target: 7fffff0000000000000000000000000000000000000000000000000000000000
        let ntime = 1745596910;
        let prev_hash: binary_sv2::U256Owned = [
            251, 175, 106, 40, 35, 87, 122, 90, 58, 51, 78, 32, 202, 236, 228, 36, 154, 174, 206,
            144, 147, 195, 21, 224, 195, 103, 214, 189, 51, 190, 24, 98,
        ]
        .into();
        let n_bits = 545259519;
        standard_channel.set_chain_tip(ChainTip::new(prev_hash.clone(), n_bits, ntime));

        let mut group_job_factory = crate::server::jobs::factory::JobFactory::new(true, None, None);
        let group_job = group_job_factory
            .new_extended_job(
                99,
                Some(ChainTip::new(prev_hash, n_bits, ntime)),
                vec![],
                template,
                coinbase_reward_outputs,
                extranonce_prefix.len(),
            )
            .unwrap();
        let group_job_coinbase_outputs = group_job.get_coinbase_outputs().to_vec();
        standard_channel.on_group_channel_job(group_job).unwrap();

        let active_standard_job = standard_channel.get_active_job().unwrap();
        let job_id = active_standard_job.get_job_id();
        let job_merkle_root = active_standard_job.get_merkle_root().to_array();

        // this share has hash 391f2bd7f3cef610ea09921289adfb7d8dd96e9ec3991fb1f1f0f495fc2a64df
        // which satisfied the network target
        // 7fffff0000000000000000000000000000000000000000000000000000000000
        let share_valid_block = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 0,
            job_id,
            nonce: 0,
            ntime: 1745596932,
            version: 536870912,
        };

        let Ok(ShareValidationResult::BlockFound(_, _, serialized_coinbase)) =
            standard_channel.validate_share(share_valid_block)
        else {
            panic!("expected BlockFound");
        };

        let coinbase: Transaction = deserialize(&serialized_coinbase).unwrap();
        // the witness reserved value the block's witness commitment depends on
        assert_eq!(coinbase.input[0].witness.to_vec(), vec![vec![0u8; 32]]);
        assert_eq!(coinbase.output, group_job_coinbase_outputs);

        // merkle_path is empty in this template, so the merkle root IS the coinbase txid
        let coinbase_txid: [u8; 32] = *coinbase.compute_txid().as_ref();
        assert_eq!(coinbase_txid, job_merkle_root);
    }

    #[test]
    fn test_share_validation_does_not_meet_target() {
        // note:
        // the messages on this test were collected from a sane message flow
        // we use them as test vectors to assert correct behavior of job creation

        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let nominal_hashrate = 100.0; // bigger hashrate to get higher difficulty
        let share_batch_size = 100;
        let expected_share_per_minute = 1.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        // channel target: 000aebbc990fff5144366f000aebbc990fff5144366f000aebbc990fff514435
        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        // match the original script format used to generate the coinbase_reward_outputs for the
        // expected job
        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        // network target: 000000000000d7c0000000000000000000000000000000000000000000000000
        let ntime = 1745596910;
        let prev_hash = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        let n_bits = 453040064;
        let chain_tip = ChainTip::new(prev_hash, n_bits, ntime);

        // prepare standard channel with non-future job
        standard_channel.set_chain_tip(chain_tip);
        standard_channel
            .on_new_template(template.clone(), coinbase_reward_outputs)
            .unwrap();

        let active_standard_job = standard_channel.get_active_job().unwrap();

        // this share has hash a5b65006d89dab9de2b23ececd3b0435f163607f7da1ba2f0bcde62b29e8cd44
        // which does not meet the channel target
        // 000aebbc990fff5144366f000aebbc990fff5144366f000aebbc990fff514435
        let share_low_diff = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 0,
            job_id: active_standard_job.get_job_id(),
            nonce: 3,
            ntime: 1745596932,
            version: 536870912,
        };

        let res = standard_channel.validate_share(share_low_diff);

        assert!(matches!(
            res.unwrap_err(),
            ShareValidationError::DoesNotMeetTarget(_)
        ));
        assert_eq!(
            standard_channel
                .get_share_accounting()
                .get_rejected_shares_error_count(ERROR_CODE_SUBMIT_SHARES_DIFFICULTY_TOO_LOW),
            1
        );
    }

    #[test]
    fn test_share_validation_valid_share() {
        // note:
        // the messages on this test were collected from a sane message flow
        // we use them as test vectors to assert correct behavior of job creation

        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let nominal_hashrate = 1_000.0; // bigger hashrate to get higher difficulty
        let share_batch_size = 100;
        let expected_share_per_minute = 1.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        // channel target is:
        // 0001179d9861a761ffdadd11c307c4fc04eea3a418f7d687584e4434af158205

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        // match the original script format used to generate the coinbase_reward_outputs for the
        // expected job
        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        // network target: 000000000000d7c0000000000000000000000000000000000000000000000000
        // anchor the tip within the pre-mined share's consensus window: the share was
        // mined with ntime 1745611105, and validation rejects ntime beyond the tip's
        // ntime_start + MAX_FUTURE_BLOCK_TIME (the header hash does not depend on the tip's
        // timestamp, so the pre-mined vectors stay valid)
        let ntime = 1745611105 - 60;
        let prev_hash = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        let n_bits = 453040064;
        let chain_tip = ChainTip::new(prev_hash, n_bits, ntime);

        // prepare standard channel with non-future job
        standard_channel.set_chain_tip(chain_tip);
        standard_channel
            .on_new_template(template.clone(), coinbase_reward_outputs)
            .unwrap();

        // this share has hash 0000545efd44aa70bc49d037df93ba3e51ec5937f72a28f9d3c15d8f17c1194e
        // which does meet the channel target
        // 0001179d9861a761ffdadd11c307c4fc04eea3a418f7d687584e4434af158205
        // but does not meet network target
        // 000000000000d7c0000000000000000000000000000000000000000000000000
        let valid_share = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 1,
            job_id: 1,
            nonce: 92092,
            ntime: 1745611105,
            version: 536870912,
        };
        let res = standard_channel.validate_share(valid_share);

        assert!(matches!(res, Ok(ShareValidationResult::Valid(_))));
    }

    #[test]
    fn test_share_validation_invalid_non_rollable_version_bit() {
        // on standard channels, version rolling is always allowed within the BIP323
        // general-purpose bits mask (0x1FFFFFE0)
        // only the bits inside the mask may differ from the job version
        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let nominal_hashrate = 1.0;
        let share_batch_size = 100;
        let expected_share_per_minute = 1.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        // force an easy target so that a share would be valid if not for the version check
        standard_channel.set_target(max_target).unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        // anchor the tip within the pre-mined share's consensus window: the share was
        // mined with ntime 1745611105, and validation rejects ntime beyond the tip's
        // ntime_start + MAX_FUTURE_BLOCK_TIME (the header hash does not depend on the tip's
        // timestamp, so the pre-mined vectors stay valid)
        let ntime = 1745611105 - 60;
        let prev_hash = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        let n_bits = 453040064;
        let chain_tip = ChainTip::new(prev_hash, n_bits, ntime);

        // prepare standard channel with non-future job
        standard_channel.set_chain_tip(chain_tip);
        standard_channel
            .on_new_template(template.clone(), coinbase_reward_outputs)
            .unwrap();

        // the job version is 536870912 (0x20000000)
        // this share has version 0, which clears bit 29, outside the BIP323
        // general-purpose bits mask (0x1FFFFFE0)
        // no nonce should be accepted
        for nonce in 0..1024u32 {
            let share = SubmitSharesStandardOwned {
                channel_id: standard_channel_id,
                sequence_number: nonce,
                job_id: 1,
                nonce,
                ntime: 1745611105,
                version: 0,
            };
            let res = standard_channel.validate_share(share);
            let err = res.expect_err("share with non-rollable version bits must be rejected");
            match err {
                ShareValidationError::Invalid(code) => {
                    assert_eq!(
                        code,
                        ERROR_CODE_SUBMIT_SHARES_INVALID_NON_ROLLABLE_VERSION_BIT
                    );
                }
                other => panic!("expected ShareValidationError::Invalid, got {other:?}"),
            }
        }
    }

    #[test]
    fn test_share_validation_rollable_version_bits() {
        // on standard channels, version rolling is always allowed within the BIP323
        // general-purpose bits mask (0x1FFFFFE0)
        // shares that only differ in the bits inside the mask are accepted
        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let nominal_hashrate = 1.0;
        let share_batch_size = 100;
        let expected_share_per_minute = 1.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        // force an easy target so that finding a valid share is trivial
        standard_channel.set_target(max_target).unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        // anchor the tip within the pre-mined share's consensus window: the share was
        // mined with ntime 1745611105, and validation rejects ntime beyond the tip's
        // ntime_start + MAX_FUTURE_BLOCK_TIME (the header hash does not depend on the tip's
        // timestamp, so the pre-mined vectors stay valid)
        let ntime = 1745611105 - 60;
        let prev_hash = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        let n_bits = 453040064;
        let chain_tip = ChainTip::new(prev_hash, n_bits, ntime);

        // prepare standard channel with non-future job
        standard_channel.set_chain_tip(chain_tip);
        standard_channel
            .on_new_template(template.clone(), coinbase_reward_outputs)
            .unwrap();

        // the job version is 536870912 (0x20000000)
        // this share version only sets bits 5-20, which are inside the BIP323
        // general-purpose bits mask (0x1FFFFFE0)
        let rolled_version = 0x20000000 | 0x1fffe0;

        // this share has hash
        // d4b5578385be26ff3aa10be48dfc907072bc30def0c1a295cf6113b1980c3427
        // which does meet the channel target
        let share = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 0,
            job_id: 1,
            nonce: 0,
            ntime: 1745611105,
            version: rolled_version,
        };

        assert!(standard_channel.validate_share(share).is_ok());
    }

    #[test]
    fn test_new_clamps_target_to_max_target() {
        let channel_id = 1;
        let user_identity = "user_identity".to_string();
        let extranonce_prefix = [0, 0, 0, 1].to_vec();
        let share_batch_size = 100;
        let expected_share_per_minute = 1.0;
        let very_small_hashrate = 0.1;
        // less permissive max_target to exercise constructor clamp path
        let not_so_permissive_max_target = Target::from_le_bytes([
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0x00,
        ]);

        let channel = StandardChannel::new(
            channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix).unwrap(),
            not_so_permissive_max_target,
            very_small_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        assert_eq!(
            channel.get_requested_max_target(),
            &not_so_permissive_max_target
        );
        assert_eq!(channel.get_target(), &not_so_permissive_max_target);
    }

    // standard channels have no rollable extranonce, so a 52 char pool tag places the worst-case
    // scriptSig exactly on the budget:
    // 8 (MAX_COINBASE_PREFIX_SIZE) + 1 + 3 ("Sv2") + 3 + 52 (tag) + 1 + 32 (extranonce prefix)
    // = 100
    const POOL_TAG_AT_SCRIPT_SIG_BUDGET: usize = 52;
    const EXTRANONCE_PREFIX_LEN_AT_SCRIPT_SIG_BUDGET: usize = 32;

    fn new_standard_channel_with_pool_tag(
        pool_tag_len: usize,
        extranonce_prefix_len: usize,
    ) -> Result<StandardChannel, StandardChannelError> {
        StandardChannel::new(
            1,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(vec![0xab; extranonce_prefix_len]).unwrap(),
            Target::from_le_bytes([0xff; 32]),
            1.0,
            100,
            1.0,
            Some("x".repeat(pool_tag_len)),
            None,
            None,
        )
    }

    #[test]
    fn test_new_rejects_oversized_script_sig() {
        // exactly on the budget
        let channel = new_standard_channel_with_pool_tag(
            POOL_TAG_AT_SCRIPT_SIG_BUDGET,
            EXTRANONCE_PREFIX_LEN_AT_SCRIPT_SIG_BUDGET,
        )
        .unwrap();
        assert_eq!(
            channel.job_factory.script_sig_size(
                MAX_COINBASE_PREFIX_SIZE,
                channel.get_extranonce_prefix().len()
            ),
            MAX_SCRIPT_SIG_SIZE
        );

        // one byte over the budget, via a longer tag
        let channel = new_standard_channel_with_pool_tag(
            POOL_TAG_AT_SCRIPT_SIG_BUDGET + 1,
            EXTRANONCE_PREFIX_LEN_AT_SCRIPT_SIG_BUDGET,
        );
        assert!(matches!(
            channel.unwrap_err(),
            StandardChannelError::ScriptSigSizeTooLarge
        ));
    }

    // a 60 char pool tag makes the budget bind below MAX_EXTRANONCE_LEN, so the setter's scriptSig
    // check is exercised on a prefix that is still individually valid:
    // 8 (MAX_COINBASE_PREFIX_SIZE) + 1 + 3 ("Sv2") + 3 + 60 (tag) + 1 + 24 (extranonce prefix)
    // = 100
    const POOL_TAG_BINDING_BELOW_MAX_EXTRANONCE_LEN: usize = 60;
    const EXTRANONCE_PREFIX_LEN_AT_BINDING_BUDGET: usize = 24;

    #[test]
    fn test_set_extranonce_prefix_rejects_oversized_script_sig() {
        // start well within the budget
        let original_prefix_len = 4;
        let mut channel = new_standard_channel_with_pool_tag(
            POOL_TAG_BINDING_BELOW_MAX_EXTRANONCE_LEN,
            original_prefix_len,
        )
        .unwrap();
        let original_prefix = channel.get_extranonce_prefix().to_vec();

        // growing up to the budget is allowed
        channel
            .set_extranonce_prefix(
                AllocatedExtranoncePrefix::for_test(vec![
                    0xcd;
                    EXTRANONCE_PREFIX_LEN_AT_BINDING_BUDGET
                ])
                .unwrap(),
            )
            .unwrap();
        assert_eq!(
            channel.get_extranonce_prefix().len(),
            EXTRANONCE_PREFIX_LEN_AT_BINDING_BUDGET
        );

        // go back to the original prefix, so we can assert the channel is untouched on error
        channel
            .set_extranonce_prefix(
                AllocatedExtranoncePrefix::for_test(original_prefix.clone()).unwrap(),
            )
            .unwrap();

        // a prefix that is individually valid (<= MAX_EXTRANONCE_LEN) but pushes the assembled
        // scriptSig one byte past the budget must be rejected
        let oversized_prefix = vec![0xcd; EXTRANONCE_PREFIX_LEN_AT_BINDING_BUDGET + 1];
        assert!(oversized_prefix.len() <= MAX_EXTRANONCE_LEN as usize);
        let res = channel.set_extranonce_prefix(
            AllocatedExtranoncePrefix::for_test(oversized_prefix.clone()).unwrap(),
        );
        assert!(matches!(
            res.unwrap_err(),
            StandardChannelError::ScriptSigSizeTooLarge
        ));
        assert_eq!(channel.get_extranonce_prefix(), &original_prefix[..]);

        let res = channel.set_upstream_extranonce_prefix(&oversized_prefix);
        assert!(matches!(
            res.unwrap_err(),
            StandardChannelError::ScriptSigSizeTooLarge
        ));
        assert_eq!(channel.get_extranonce_prefix(), &original_prefix[..]);
    }

    #[test]
    fn test_set_upstream_extranonce_prefix_preserves_allocation_transactionally() {
        let mut allocator =
            ExtranonceAllocator::from_upstream_prefix(vec![0xaa], vec![0xbb], 5, 256, 0, [0; 16])
                .unwrap();
        let allocated_prefix = allocator.allocate_standard().unwrap();
        let old_suffix = allocated_prefix.as_bytes()[1..].to_vec();
        let mut channel = StandardChannel::new(
            1,
            "user_identity".to_string(),
            allocated_prefix.into(),
            Target::from_le_bytes([0xff; 32]),
            1.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();

        allocator.set_upstream_prefix(vec![0xcc, 0xdd]).unwrap();
        channel
            .set_upstream_extranonce_prefix(allocator.upstream_prefix())
            .unwrap();
        let mut expected = vec![0xcc, 0xdd];
        expected.extend_from_slice(&old_suffix);
        assert_eq!(channel.get_extranonce_prefix(), &expected);
        assert_eq!(allocator.allocated_count(), 1);

        let prefix_before_error = channel.get_extranonce_prefix().to_vec();
        let result = channel.set_upstream_extranonce_prefix(&[0xee; 29]);
        assert!(matches!(
            result,
            Err(StandardChannelError::ExtranoncePrefixTooLarge)
        ));
        assert_eq!(channel.get_extranonce_prefix(), &prefix_before_error);
        assert_eq!(allocator.allocated_count(), 1);
    }

    #[test]
    fn test_update_channel() {
        let channel_id = 1;
        let user_identity = "user_identity".to_string();
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let expected_share_per_minute = 1.0;
        let initial_hashrate = 10.0;
        let share_batch_size = 100; // this is the most permissive possible max_target
        let max_target = Target::from_le_bytes([0xff; 32]);

        // Create a channel with initial hashrate
        let mut channel = StandardChannel::new(
            channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix).unwrap(),
            max_target,
            initial_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        // Get the initial target
        let initial_target = channel.get_target().clone();

        // Update the channel with a new hashrate (higher)
        let new_hashrate = 100.0;
        channel
            .update_channel(new_hashrate, Some(max_target))
            .unwrap();

        // Get the new target after update
        let new_target = channel.get_target().clone();

        // The target should be different after updating with a different hashrate
        // old target: 006d0b803685c01b42e00da17006d0b803685c01b42e00da17006d0b803685bf
        // new target: 000aebbc990fff5144366f000aebbc990fff5144366f000aebbc990fff514435
        assert_ne!(initial_target, new_target);

        // The nominal hashrate should be updated
        assert_eq!(channel.get_nominal_hashrate(), new_hashrate);

        // Test invalid hashrate (negative)
        let result = channel.update_channel(-1.0, Some(max_target));
        assert!(result.is_err());
        assert!(matches!(
            result,
            Err(StandardChannelError::UpdateChannelInvalidNominalHashrate(_))
        ));

        // Create a not so permissive max_target so we can test a target that exceeds it
        let not_so_permissive_max_target = Target::from_le_bytes([
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0x00,
        ]);

        // Update with a hashrate that would compute a target exceeding max_target.
        // The channel should clamp to not_so_permissive_max_target instead of erroring.
        // calculated target: 2492492492492492492492492492492492492492492492492492492492492491
        // max target:        00ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff
        let very_small_hashrate = 0.1;
        let result =
            channel.update_channel(very_small_hashrate, Some(not_so_permissive_max_target));
        assert!(result.is_ok());
        assert_eq!(channel.get_target(), &not_so_permissive_max_target);

        // Test successful update with not_so_permissive_max_target
        // new target: 0001179d9861a761ffdadd11c307c4fc04eea3a418f7d687584e4434af158205
        // max target: 00ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff
        let sufficiently_big_hashrate = 1000.0;
        let result = channel.update_channel(
            sufficiently_big_hashrate,
            Some(not_so_permissive_max_target),
        );
        assert!(result.is_ok());
    }

    #[test]
    fn test_update_extranonce_prefix() {
        let channel_id = 1;
        let user_identity = "user_identity".to_string();
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let expected_share_per_minute = 1.0;
        let nominal_hashrate = 1_000.0;
        let share_batch_size = 100;
        let mut channel = StandardChannel::new(
            channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        let current_extranonce_prefix = channel.get_extranonce_prefix();
        assert_eq!(current_extranonce_prefix, extranonce_prefix.as_slice());

        let new_extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2,
        ]
        .to_vec();

        channel
            .set_extranonce_prefix(
                AllocatedExtranoncePrefix::for_test(new_extranonce_prefix.clone()).unwrap(),
            )
            .unwrap();
        let current_extranonce_prefix = channel.get_extranonce_prefix();
        assert_eq!(current_extranonce_prefix, new_extranonce_prefix.as_slice());

        let new_extranonce_prefix_too_long = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1,
        ]
        .to_vec();
        assert!(matches!(
            ExtranoncePrefix::from_wire(new_extranonce_prefix_too_long),
            Err(ExtranoncePrefixError::ExceedsMaxLength)
        ));
    }

    #[test]
    fn test_set_new_prev_hash_without_future_jobs_updates_chain_tip() {
        // Regression test: a SetNewPrevHash with no queued future job means the peer broke the
        // Template Distribution Protocol, which requires at least one future NewTemplate
        // beforehand. The channel must still recover from it — record the new chain tip and mark
        // the previously active job stale, rather than reject the message and keep building jobs
        // on a dead prev_hash.
        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let nominal_hashrate = 100.0;
        let share_batch_size = 100;
        let expected_share_per_minute = 1.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            nominal_hashrate,
            share_batch_size,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0];
        script_bytes.push(20);
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        let ntime = 1745596910;
        let prev_hash = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        let n_bits = 453040064;
        let chain_tip = ChainTip::new(prev_hash, n_bits, ntime);

        standard_channel.set_chain_tip(chain_tip);
        standard_channel
            .on_new_template(template.clone(), coinbase_reward_outputs)
            .unwrap();

        let active_standard_job = standard_channel.get_active_job().unwrap();
        let active_job_id = active_standard_job.get_job_id();
        assert!(!standard_channel.job_store.has_future_jobs());

        // No future jobs queued -> on_set_new_prev_hash must still record the chain tip.
        let new_prev_hash: binary_sv2::U256Owned = [
            200, 53, 253, 129, 214, 31, 43, 84, 179, 58, 58, 76, 128, 213, 24, 53, 38, 144, 205,
            88, 172, 20, 251, 22, 217, 141, 21, 221, 21, 0, 0, 0,
        ]
        .into();
        let snph = SetNewPrevHashTdp {
            template_id: 999,
            prev_hash: new_prev_hash.clone(),
            ntime_start: ntime + 600,
            n_bits,
            target: [0xff; 32].into(),
        };
        standard_channel.on_set_new_prev_hash(snph).unwrap();

        let chain_tip = standard_channel.get_chain_tip().unwrap();
        assert_eq!(chain_tip.prev_hash(), new_prev_hash);
        assert_eq!(chain_tip.ntime_start(), ntime + 600);
        assert_eq!(chain_tip.nbits(), n_bits);

        // The previously active job committed to the old chain tip, so it must now be stale
        // and a late share for it rejected accordingly (not panic on a missing
        // job_id_to_target entry).
        assert!(standard_channel.get_active_job().is_none());
        let share_for_old_job = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 0,
            job_id: active_job_id,
            nonce: 3,
            ntime: 1745596932,
            version: 536870912,
        };
        let res = standard_channel.validate_share(share_for_old_job);
        assert!(matches!(res.unwrap_err(), ShareValidationError::Stale(_)));

        // and the channel is not wedged: the next non-future template can be processed,
        // since the chain tip is set
        let mut template = template;
        template.template_id = 2;
        standard_channel
            .on_new_template(
                template,
                vec![TxOut {
                    value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
                    script_pubkey: {
                        let mut script_bytes = vec![0];
                        script_bytes.push(20);
                        script_bytes.extend_from_slice(&pubkey_hash);
                        ScriptBuf::from(script_bytes)
                    },
                }],
            )
            .unwrap();
        assert!(standard_channel.get_active_job().is_some());
    }

    fn standard_channel_with_live_job(
        prefix_1: AllocatedExtranoncePrefix,
        future: bool,
    ) -> (StandardChannel, Vec<u8>) {
        let prefix_1_bytes = prefix_1.as_bytes().to_vec();

        let mut standard_channel = StandardChannel::new_for_pool(
            1,
            "user_identity".to_string(),
            prefix_1,
            Target::from_le_bytes([0xff; 32]),
            100.0,
            100,
            1.0,
            String::new(),
            None,
        )
        .unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: future,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0];
        script_bytes.push(20);
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        let ntime = 1745596910;
        let prev_hash = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        let n_bits = 453040064;
        standard_channel.set_chain_tip(ChainTip::new(prev_hash, n_bits, ntime));
        standard_channel
            .on_new_template(template, coinbase_reward_outputs)
            .unwrap();

        (standard_channel, prefix_1_bytes)
    }

    #[test]
    fn test_mixed_prefix_updates_reserve_slot_until_jobs_go_stale() {
        for future in [false, true] {
            let mut allocator = ExtranonceAllocator::from_upstream_prefix(
                vec![0xaa],
                vec![0xbb],
                32,
                2,
                0,
                [0; 16],
            )
            .unwrap();
            let prefix = allocator.allocate_standard().unwrap();
            let (mut channel, old_bytes) = standard_channel_with_live_job(prefix, future);
            let job_id = if future {
                channel.get_future_job_id_from_template_id(1).unwrap()
            } else {
                channel.get_active_job().unwrap().get_job_id()
            };

            allocator.set_upstream_prefix(vec![0xcc]).unwrap();
            channel.set_upstream_extranonce_prefix(&[0xcc]).unwrap();
            assert_eq!(allocator.allocated_count(), 1);
            assert_eq!(&channel.get_extranonce_prefix()[1..], &old_bytes[1..]);

            let replacement = allocator.allocate_standard().unwrap();
            channel.set_extranonce_prefix(replacement).unwrap();
            let job = if future {
                channel.get_future_job(job_id).unwrap()
            } else {
                channel.get_active_job().unwrap()
            };
            assert_eq!(job.get_extranonce_prefix(), old_bytes);
            assert_eq!(allocator.allocated_count(), 2);
            allocator.set_upstream_prefix(vec![0xaa]).unwrap();
            assert!(matches!(
                allocator.allocate_standard(),
                Err(ExtranonceAllocatorError::CapacityExhausted)
            ));

            // Activating the future job must preserve its old prefix and allocation.
            if future {
                channel
                    .on_set_new_prev_hash(SetNewPrevHashTdp {
                        template_id: 1,
                        prev_hash: [2; 32].into(),
                        ntime_start: 1745596970,
                        n_bits: 453040064,
                        target: [0xff; 32].into(),
                    })
                    .unwrap();
                assert_eq!(
                    channel.get_active_job().unwrap().get_extranonce_prefix(),
                    old_bytes
                );
                assert_eq!(allocator.allocated_count(), 2);
            }

            // A new tip with no matching future job retires the old work.
            channel
                .on_set_new_prev_hash(SetNewPrevHashTdp {
                    template_id: 999,
                    prev_hash: [1; 32].into(),
                    ntime_start: 1745597510,
                    n_bits: 453040064,
                    target: [0xff; 32].into(),
                })
                .unwrap();
            assert!(channel.get_active_job().is_none());
            assert_eq!(allocator.allocated_count(), 1);
            allocator.release_dropped_prefixes();
            let reused = allocator.allocate_standard().unwrap();
            assert_eq!(reused.as_bytes(), old_bytes);
            drop(reused);
            drop(channel);
            assert_eq!(allocator.allocated_count(), 0);
        }
    }

    #[test]
    fn test_rotated_extranonce_prefix_slot_not_reused_while_job_live() {
        // A whole-prefix rotation keeps the old slot reserved while its job accepts shares.
        let mut allocator = ExtranonceAllocator::new(vec![], 32, 2, 0, [0; 16]).unwrap();
        let prefix_1 = allocator.allocate_standard().unwrap();
        let prefix_2 = allocator.allocate_standard().unwrap();
        assert_ne!(prefix_1.as_bytes(), prefix_2.as_bytes());
        assert_eq!(allocator.allocated_count(), 2);
        let (mut standard_channel, prefix_1_bytes) =
            standard_channel_with_live_job(prefix_1, false);

        // rotate the channel onto the second prefix, while the job above is still live
        standard_channel.set_extranonce_prefix(prefix_2).unwrap();

        // the rotated-out slot is still reserved, so the allocator is still full
        assert_eq!(allocator.allocated_count(), 2);
        assert!(matches!(
            allocator.allocate_standard(),
            Err(ExtranonceAllocatorError::CapacityExhausted)
        ));

        // and the pre-rotation job is still live under the old prefix bytes
        assert_eq!(
            standard_channel
                .get_active_job()
                .unwrap()
                .get_extranonce_prefix(),
            prefix_1_bytes.as_slice()
        );
    }

    #[test]
    fn test_future_template_storage_is_bounded() {
        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix).unwrap(),
            Target::from_le_bytes([0xff; 32]),
            10.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        let flood_size = 10_000u64;
        for template_id in 0..flood_size {
            let template = NewTemplate {
                template_id,
                future_template: true,
                version: 536870912,
                coinbase_tx_version: 2,
                coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
                coinbase_tx_input_sequence: 4294967294,
                coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
                coinbase_tx_outputs_count: 1,
                coinbase_tx_outputs: vec![
                    0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113,
                    209, 222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153,
                    98, 180, 139, 235, 216, 54, 151, 78, 140, 249,
                ]
                .try_into()
                .unwrap(),
                coinbase_tx_locktime: 158,
                merkle_path: vec![].try_into().unwrap(),
            };

            standard_channel
                .on_new_template(template, coinbase_reward_outputs.clone())
                .unwrap();
        }

        // only the newest MAX_FUTURE_JOBS templates survive; the oldest were evicted
        for template_id in 0..flood_size - MAX_FUTURE_JOBS as u64 {
            assert!(standard_channel
                .get_future_job_id_from_template_id(template_id)
                .is_none());
        }
        for template_id in flood_size - MAX_FUTURE_JOBS as u64..flood_size {
            assert!(standard_channel
                .get_future_job_id_from_template_id(template_id)
                .is_some());
        }
    }

    #[test]
    fn test_past_job_storage_is_bounded() {
        let standard_channel_id = 1;
        let user_identity = "user_identity".to_string();
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            user_identity,
            ExtranoncePrefix::from_wire(extranonce_prefix).unwrap(),
            Target::from_le_bytes([0xff; 32]),
            10.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();

        let ntime = 1747092633;
        let prev_hash = [
            200, 53, 253, 129, 214, 31, 43, 84, 179, 58, 58, 76, 128, 213, 24, 53, 38, 144, 205,
            88, 172, 20, 251, 22, 217, 141, 21, 221, 21, 0, 0, 0,
        ]
        .into();
        let nbits = 503543726;
        standard_channel.set_chain_tip(ChainTip::new(prev_hash, nbits, ntime));

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let script = ScriptBuf::from(script_bytes);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: script,
        }];

        let flood_size = 10_000u64;
        for template_id in 0..flood_size {
            let template = NewTemplate {
                template_id,
                future_template: false,
                version: 536870912,
                coinbase_tx_version: 2,
                coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
                coinbase_tx_input_sequence: 4294967294,
                coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
                coinbase_tx_outputs_count: 1,
                coinbase_tx_outputs: vec![
                    0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113,
                    209, 222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153,
                    98, 180, 139, 235, 216, 54, 151, 78, 140, 249,
                ]
                .try_into()
                .unwrap(),
                coinbase_tx_locktime: 158,
                merkle_path: vec![].try_into().unwrap(),
            };

            standard_channel
                .on_new_template(template, coinbase_reward_outputs.clone())
                .unwrap();
        }

        // each non-future template retires the previous active job; only the newest
        // MAX_PAST_JOBS retired jobs survive
        let retained = (0..=flood_size as u32)
            .filter(|job_id| standard_channel.get_past_job(*job_id).is_some())
            .count();
        assert_eq!(retained, MAX_PAST_JOBS);
        assert!(standard_channel.get_active_job().is_some());

        // target metadata must not outlive the jobs it belongs to: one entry for the active
        // job plus one per retained past job
        assert_eq!(standard_channel.job_id_to_target.len(), MAX_PAST_JOBS + 1);
    }

    #[test]
    fn test_share_validation_ntime_above_max_future_block_time() {
        // Regression test: a share ntime beyond the chain tip's ntime_start +
        // MAX_FUTURE_BLOCK_TIME would put a consensus-invalid timestamp in the block header,
        // so it must be rejected; ntime exactly on the bound is still accepted.
        let standard_channel_id = 1;

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(extranonce_prefix).unwrap(),
            Target::from_le_bytes([0xff; 32]),
            1_000.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        // anchor the tip so the pre-mined share (ntime 1745611105, nonce 92092, from
        // test_share_validation_valid_share) sits exactly on the upper bound
        let share_ntime: u32 = 1745611105;
        let ntime = share_ntime - crate::MAX_FUTURE_BLOCK_TIME;
        let prev_hash = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        let n_bits = 453040064;
        standard_channel.set_chain_tip(ChainTip::new(prev_hash, n_bits, ntime));
        standard_channel
            .on_new_template(template, coinbase_reward_outputs)
            .unwrap();

        let share = |sequence_number: u32, ntime: u32| SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number,
            job_id: 1,
            nonce: 92092,
            ntime,
            version: 536870912,
        };

        // one second above the bound: rejected before any PoW evaluation
        let res = standard_channel.validate_share(share(0, share_ntime + 1));
        assert!(matches!(res.unwrap_err(), ShareValidationError::Invalid(_)));

        // u32::MAX is likewise rejected (the bound saturates instead of wrapping)
        let res = standard_channel.validate_share(share(1, u32::MAX));
        assert!(matches!(res.unwrap_err(), ShareValidationError::Invalid(_)));

        // exactly on the bound: the pre-mined share is accepted
        let res = standard_channel.validate_share(share(2, share_ntime));
        assert!(matches!(res, Ok(ShareValidationResult::Valid(_))));
    }

    #[test]
    fn test_validate_share_fails_once_seen_shares_budget_is_exhausted() {
        // Regression test: `seen_shares` grows with every accepted share, and a chain-tip
        // transition does not release it (see ShareAccounting::set_prev_hash). The budget derived
        // from the channel's expected share rate must turn overflow into an explicit error (so
        // the embedding application closes the channel) instead of unbounded memory growth.
        let standard_channel_id = 1;

        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let expected_share_per_minute = 1.0;
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(extranonce_prefix).unwrap(),
            Target::from_le_bytes([0xff; 32]),
            1_000.0,
            100,
            expected_share_per_minute,
            None,
            None,
            None,
        )
        .unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        let share_ntime: u32 = 1745611105;
        let prev_hash = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        standard_channel.set_chain_tip(ChainTip::new(prev_hash, 453040064, share_ntime - 60));
        standard_channel
            .on_new_template(template, coinbase_reward_outputs)
            .unwrap();

        // fill the dedup cache up to the channel's budget (1 share/min derives 1 200,
        // clamped up to MIN_SEEN_SHARES_CAP = 4 096)
        let budget = crate::seen_shares_budget(expected_share_per_minute as f64);
        for i in 0..budget as u32 {
            let mut bytes = [0u8; 32];
            bytes[..4].copy_from_slice(&i.to_le_bytes());
            standard_channel.share_accounting.update_share_accounting(
                1.0,
                i,
                <bitcoin::hashes::sha256d::Hash as bitcoin::hashes::Hash>::from_slice(&bytes)
                    .unwrap(),
            );
        }

        // the pre-mined valid share (from test_share_validation_valid_share) must now be
        // refused with the budget error rather than grow the cache further
        let valid_share = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 1,
            job_id: 1,
            nonce: 92092,
            ntime: share_ntime,
            version: 536870912,
        };
        let res = standard_channel.validate_share(valid_share);
        assert!(matches!(
            res.unwrap_err(),
            ShareValidationError::SeenSharesBudgetExhausted
        ));
    }

    #[test]
    fn test_share_validation_ntime_below_group_job_ntime_start() {
        // A job installed via on_group_channel_job carries the group job's own ntime_start, which
        // is later than this channel's tip if the application fans the group job out before
        // updating the channel's chain tip. A share in the gap
        // (chain_tip.ntime_start <= ntime < job.ntime_start) must be rejected.
        let standard_channel_id = 1;
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            1.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();
        // permissive channel target, so that acceptance only hinges on the nTime bounds
        standard_channel.set_target(max_target).unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        // network target: 000000000000d7c0... (hard, so no accidental BlockFound)
        let n_bits = 453040064;
        let prev_hash: binary_sv2::U256Owned = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        let tip_ntime = 1745596910;
        standard_channel.set_chain_tip(ChainTip::new(prev_hash.clone(), n_bits, tip_ntime));

        // the group channel had already advanced to a later tip when it built this job
        let job_ntime_start = tip_ntime + 3;
        let mut group_job_factory = crate::server::jobs::factory::JobFactory::new(true, None, None);
        let group_job = group_job_factory
            .new_extended_job(
                99,
                Some(ChainTip::new(prev_hash, n_bits, job_ntime_start)),
                vec![],
                template,
                coinbase_reward_outputs,
                extranonce_prefix.len(),
            )
            .unwrap();
        assert_eq!(group_job.get_ntime_start(), Some(job_ntime_start));
        standard_channel.on_group_channel_job(group_job).unwrap();
        let job_id = standard_channel.get_active_job().unwrap().get_job_id();

        let share = |sequence_number: u32, ntime: u32| SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number,
            job_id,
            nonce: 0,
            ntime,
            version: 536870912,
        };

        // a share in the gap (at or above the tip's ntime_start, below the job's) is rejected
        let res = standard_channel.validate_share(share(0, job_ntime_start - 1));
        assert!(matches!(res.unwrap_err(), ShareValidationError::Invalid(_)));
        assert_eq!(
            standard_channel
                .get_share_accounting()
                .get_shares_accepted(),
            0
        );

        // the upper bound is anchored at the job's ntime_start as well: one second past it is
        // rejected, exactly on it is accepted
        let res = standard_channel
            .validate_share(share(2, job_ntime_start + crate::MAX_FUTURE_BLOCK_TIME + 1));
        assert!(matches!(res.unwrap_err(), ShareValidationError::Invalid(_)));
        let res = standard_channel
            .validate_share(share(3, job_ntime_start + crate::MAX_FUTURE_BLOCK_TIME));
        assert!(matches!(res, Ok(ShareValidationResult::Valid(_))));

        // at the job's ntime_start the share is accepted (channel target is permissive)
        let res = standard_channel.validate_share(share(1, job_ntime_start));
        assert!(matches!(res, Ok(ShareValidationResult::Valid(_))));
    }

    #[test]
    fn test_repeated_prev_hash_keeps_seen_shares() {
        // Template and job IDs are not committed into the block header, so a non-conforming
        // Template Provider can queue an identical future template under a new template_id and
        // repeat the same SetNewPrevHash. The replacement job commits to the same headers as
        // the previous one, so the accepted-share hashes must survive the repeated tip or the
        // same proof becomes creditable again under the new job_id.
        let standard_channel_id = 1;
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(extranonce_prefix).unwrap(),
            max_target,
            1.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();
        // permissive channel target, so that the share is accepted under both jobs
        standard_channel.set_target(max_target).unwrap();

        let template = |template_id: u64| NewTemplate {
            template_id,
            future_template: true,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        // network target: 000000000000d7c0... (hard, so no accidental BlockFound)
        let prev_hash: binary_sv2::U256Owned = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        let set_new_prev_hash = |template_id: u64| SetNewPrevHashTdp {
            template_id,
            prev_hash: prev_hash.clone(),
            ntime_start: 1745596910,
            n_bits: 453040064,
            target: [0xff; 32].into(),
        };

        standard_channel
            .on_new_template(template(1), coinbase_reward_outputs.clone())
            .unwrap();
        standard_channel
            .on_set_new_prev_hash(set_new_prev_hash(1))
            .unwrap();
        let first_job_id = standard_channel.get_active_job().unwrap().get_job_id();

        let share = |sequence_number: u32, job_id: u32| SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number,
            job_id,
            nonce: 0,
            ntime: 1745596910,
            version: 536870912,
        };
        assert!(matches!(
            standard_channel.validate_share(share(0, first_job_id)),
            Ok(ShareValidationResult::Valid(_))
        ));

        // the peer repeats the tip under a new template_id: same header space, new job_id
        standard_channel
            .on_new_template(template(2), coinbase_reward_outputs.clone())
            .unwrap();
        standard_channel
            .on_set_new_prev_hash(set_new_prev_hash(2))
            .unwrap();
        let second_job_id = standard_channel.get_active_job().unwrap().get_job_id();
        assert_ne!(first_job_id, second_job_id);
        assert_eq!(
            standard_channel.get_active_job().unwrap().get_merkle_root(),
            standard_channel
                .get_stale_job(first_job_id)
                .unwrap()
                .get_merkle_root()
        );

        // the identical proof under the new job_id is a duplicate, not a second credit
        assert!(matches!(
            standard_channel.validate_share(share(1, second_job_id)),
            Err(ShareValidationError::DuplicateShare(_))
        ));
        assert_eq!(
            standard_channel
                .get_share_accounting()
                .get_shares_accepted(),
            1
        );

        // the channel leaves the tip and returns to it: the job of the returning tip commits to
        // the same headers again, so the proof credited during the first visit stays a duplicate
        for (template_id, prev_hash) in [(3, [7; 32].into()), (4, prev_hash.clone())] {
            standard_channel
                .on_new_template(template(template_id), coinbase_reward_outputs.clone())
                .unwrap();
            standard_channel
                .on_set_new_prev_hash(SetNewPrevHashTdp {
                    prev_hash,
                    ..set_new_prev_hash(template_id)
                })
                .unwrap();
        }
        let returning_job_id = standard_channel.get_active_job().unwrap().get_job_id();
        assert!(matches!(
            standard_channel.validate_share(share(2, returning_job_id)),
            Err(ShareValidationError::DuplicateShare(_))
        ));
        assert_eq!(
            standard_channel
                .get_share_accounting()
                .get_shares_accepted(),
            1
        );
    }

    #[test]
    fn test_set_new_prev_hash_moves_seen_shares_through_the_retained_tips() {
        // Every SetNewPrevHash that carries another prev_hash is a tip change for share
        // accounting. A proof credited on a tip stays a duplicate when the channel returns to it
        // after PAST_PREV_HASHES other tips, and the tip is forgotten after one more than
        // that: the hashes of a left tip are released, not held for the life of the channel.
        let standard_channel_id = 1;
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(extranonce_prefix).unwrap(),
            max_target,
            1.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();
        // permissive channel target, so that the share is accepted under every job
        standard_channel.set_target(max_target).unwrap();

        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        // network target: 000000000000d7c0... (hard, so no accidental BlockFound)
        let prev_hash = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ];
        let share = |sequence_number: u32, job_id: u32| SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number,
            job_id,
            nonce: 0,
            ntime: 1745596910,
            version: 536870912,
        };
        let mut template_id = 0;
        // the same template activated on `prev_hash`, after being activated on each of
        // `other_tips`
        let mut job_on_prev_hash_after = |channel: &mut StandardChannel, other_tips: &[u8]| {
            for tip in other_tips.iter().map(|tip| [*tip; 32]).chain([prev_hash]) {
                template_id += 1;
                let template = NewTemplate {
                    template_id,
                    future_template: true,
                    version: 536870912,
                    coinbase_tx_version: 2,
                    coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
                    coinbase_tx_input_sequence: 4294967294,
                    coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
                    coinbase_tx_outputs_count: 1,
                    coinbase_tx_outputs: vec![
                        0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63,
                        113, 209, 222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137,
                        121, 153, 98, 180, 139, 235, 216, 54, 151, 78, 140, 249,
                    ]
                    .try_into()
                    .unwrap(),
                    coinbase_tx_locktime: 158,
                    merkle_path: vec![].try_into().unwrap(),
                };
                channel
                    .on_new_template(template, coinbase_reward_outputs.clone())
                    .unwrap();
                channel
                    .on_set_new_prev_hash(SetNewPrevHashTdp {
                        template_id,
                        prev_hash: tip.into(),
                        ntime_start: 1745596910,
                        n_bits: 453040064,
                        target: [0xff; 32].into(),
                    })
                    .unwrap();
            }
            channel.get_active_job().unwrap().get_job_id()
        };
        let past_tips = crate::PAST_PREV_HASHES as u8;

        let job_id = job_on_prev_hash_after(&mut standard_channel, &[]);
        assert!(matches!(
            standard_channel.validate_share(share(0, job_id)),
            Ok(ShareValidationResult::Valid(_))
        ));

        // as many other tips as are retained: still a duplicate
        let other_tips: Vec<u8> = (1..=past_tips).collect();
        let job_id = job_on_prev_hash_after(&mut standard_channel, &other_tips);
        assert!(matches!(
            standard_channel.validate_share(share(1, job_id)),
            Err(ShareValidationError::DuplicateShare(_))
        ));
        assert_eq!(
            standard_channel
                .get_share_accounting()
                .get_shares_accepted(),
            1
        );

        // one more: the tip was forgotten on the way, so its hashes no longer count
        let other_tips: Vec<u8> = (101..=101 + past_tips).collect();
        let job_id = job_on_prev_hash_after(&mut standard_channel, &other_tips);
        assert!(matches!(
            standard_channel.validate_share(share(2, job_id)),
            Ok(ShareValidationResult::Valid(_))
        ));
        assert_eq!(
            standard_channel
                .get_share_accounting()
                .get_shares_accepted(),
            2
        );
    }

    #[test]
    fn test_zero_max_target_is_rejected() {
        // a zero max_target is refused at open, on update and on set_target, leaving the
        // channel unchanged (see OpenChannelInvalidMaxTarget)
        let res = StandardChannel::new(
            1,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(vec![0, 0, 0, 1]).unwrap(),
            Target::ZERO,
            1.0,
            100,
            1.0,
            None,
            None,
            None,
        );
        match res {
            Err(StandardChannelError::OpenChannelInvalidMaxTarget(code)) => {
                assert_eq!(code, ERROR_CODE_OPEN_MINING_CHANNEL_MAX_TARGET_OUT_OF_RANGE);
            }
            other => panic!("expected OpenChannelInvalidMaxTarget, got {other:?}"),
        }

        let max_target = Target::from_le_bytes([0xff; 32]);
        let nominal_hashrate = 1.0;
        let mut channel = StandardChannel::new(
            1,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(vec![0, 0, 0, 1]).unwrap(),
            max_target,
            nominal_hashrate,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();
        let target_before = *channel.get_target();

        let res = channel.update_channel(100.0, Some(Target::ZERO));
        match res {
            Err(StandardChannelError::UpdateChannelInvalidMaxTarget(code)) => {
                assert_eq!(code, ERROR_CODE_UPDATE_CHANNEL_MAX_TARGET_OUT_OF_RANGE);
            }
            other => panic!("expected UpdateChannelInvalidMaxTarget, got {other:?}"),
        }
        assert!(matches!(
            channel.set_target(Target::ZERO),
            Err(StandardChannelError::InvalidTarget)
        ));

        // the channel is left unchanged
        assert_eq!(channel.get_target(), &target_before);
        assert_eq!(channel.get_requested_max_target(), &max_target);
        assert_eq!(channel.get_nominal_hashrate(), nominal_hashrate);
    }

    #[test]
    fn test_upstream_target() {
        let target_with_top_byte = |top_byte: u8| {
            let mut bytes = [0xff; 32];
            bytes[31] = top_byte;
            Target::from_le_bytes(bytes)
        };
        let max_target = target_with_top_byte(0x0f);
        let mut channel = StandardChannel::new(
            1,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(vec![0, 0, 0, 1]).unwrap(),
            max_target,
            1_000_000.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();

        // the hashrate target is clamped to max_target
        channel
            .update_channel(1.0, Some(target_with_top_byte(0x00)))
            .unwrap();
        assert_eq!(channel.get_hashrate_target(), &target_with_top_byte(0x00));
        assert_eq!(channel.get_target(), &target_with_top_byte(0x00));
        channel
            .update_channel(1_000_000.0, Some(max_target))
            .unwrap();

        // without an upstream target, the channel is at its hashrate target
        let hashrate_target = *channel.get_hashrate_target();
        assert_eq!(channel.get_target(), &hashrate_target);
        assert!(hashrate_target < target_with_top_byte(0x00));

        // an easier upstream target is the channel's target
        let easier = target_with_top_byte(0x07);
        assert!(channel.set_upstream_target(Some(easier)));
        assert_eq!(channel.get_target(), &easier);
        assert_eq!(channel.get_hashrate_target(), &hashrate_target);
        assert!(!channel.set_upstream_target(Some(easier)));

        // update_channel keeps it, with and without a new max_target
        channel.update_channel(2_000_000.0, None).unwrap();
        assert!(channel.get_hashrate_target() < &hashrate_target);
        assert_eq!(channel.get_target(), &easier);
        channel
            .update_channel(1_000_000.0, Some(max_target))
            .unwrap();
        assert_eq!(channel.get_hashrate_target(), &hashrate_target);
        assert_eq!(channel.get_target(), &easier);

        // an upstream target above max_target is clamped to it, also when max_target changes
        assert!(channel.set_upstream_target(Some(Target::from_le_bytes([0xff; 32]))));
        assert_eq!(channel.get_target(), &max_target);
        channel
            .update_channel(1_000_000.0, Some(target_with_top_byte(0x03)))
            .unwrap();
        assert_eq!(channel.get_target(), &target_with_top_byte(0x03));

        // an upstream target the cap hides is kept, and applies once the cap allows it
        assert!(!channel.set_upstream_target(Some(target_with_top_byte(0x7f))));
        channel
            .update_channel(1_000_000.0, Some(Target::from_le_bytes([0xff; 32])))
            .unwrap();
        assert_eq!(channel.get_target(), &target_with_top_byte(0x7f));
        channel
            .update_channel(1_000_000.0, Some(max_target))
            .unwrap();

        // a harder upstream target leaves the hashrate target
        let mut harder = [0; 32];
        harder[20] = 1;
        let harder = Target::from_le_bytes(harder);
        assert!(harder < hashrate_target);
        assert!(channel.set_upstream_target(Some(harder)));
        assert_eq!(channel.get_target(), &hashrate_target);

        // so does clearing it
        assert!(channel.set_upstream_target(Some(easier)));
        assert!(channel.set_upstream_target(None));
        assert_eq!(channel.get_target(), &hashrate_target);
        channel.update_channel(2_000_000.0, None).unwrap();
        assert_eq!(channel.get_target(), channel.get_hashrate_target());

        // set_target holds until the upstream target is set again
        channel.set_target(target_with_top_byte(0x01)).unwrap();
        assert_eq!(channel.get_target(), &target_with_top_byte(0x01));
        assert!(channel.set_upstream_target(None));
        assert_eq!(channel.get_target(), channel.get_hashrate_target());
    }

    #[test]
    fn test_set_target_rejects_target_above_max_target() {
        // a SetTarget target MUST NOT exceed the max_target most recently accepted for the
        // channel, at open or by the last accepted UpdateChannel (Sv2 spec §5.3.21)
        let max_target = Target::from_le_bytes([
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0x00,
        ]);
        let above_max_target = Target::from_le_bytes([0xff; 32]);
        let mut channel = StandardChannel::new(
            1,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(vec![0, 0, 0, 1]).unwrap(),
            max_target,
            // large enough that the computed target sits below both ceilings used here
            1_000_000.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();

        let target_before = *channel.get_target();
        assert!(target_before < max_target);
        assert!(matches!(
            channel.set_target(above_max_target),
            Err(StandardChannelError::InvalidTarget)
        ));
        assert_eq!(channel.get_target(), &target_before);
        channel.set_target(max_target).unwrap();
        assert_eq!(channel.get_target(), &max_target);

        // an accepted UpdateChannel that lowers max_target lowers the ceiling with it
        let lower_max_target = Target::from_le_bytes([
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0x00, 0x00,
        ]);
        channel
            .update_channel(1_000_000.0, Some(lower_max_target))
            .unwrap();
        let target_before = *channel.get_target();
        assert!(target_before < lower_max_target);
        assert!(matches!(
            channel.set_target(max_target),
            Err(StandardChannelError::InvalidTarget)
        ));
        assert_eq!(channel.get_target(), &target_before);
        channel.set_target(lower_max_target).unwrap();
        assert_eq!(channel.get_target(), &lower_max_target);
    }

    #[test]
    fn test_on_group_channel_job_rejects_ntime_start_below_chain_tip() {
        // A non-future job installed via on_group_channel_job is mined against this channel's
        // chain tip, whose ntime_start is the smallest nTime available for it, so a group job built
        // under an older tip (a lower ntime_start) must be refused and leave the channel unchanged.
        // An ntime_start equal to the tip's is the lowest allowed.
        let standard_channel_id = 1;
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            Target::from_le_bytes([0xff; 32]),
            1.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };
        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        let n_bits = 453040064;
        let prev_hash: binary_sv2::U256Owned = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        let tip_ntime = 1745596910;
        standard_channel.set_chain_tip(ChainTip::new(prev_hash.clone(), n_bits, tip_ntime));

        let mut group_job_factory = crate::server::jobs::factory::JobFactory::new(true, None, None);
        let mut group_job = |ntime_start: u32| {
            group_job_factory
                .new_extended_job(
                    99,
                    Some(ChainTip::new(prev_hash.clone(), n_bits, ntime_start)),
                    vec![],
                    template.clone(),
                    coinbase_reward_outputs.clone(),
                    extranonce_prefix.len(),
                )
                .unwrap()
        };

        assert!(matches!(
            standard_channel.on_group_channel_job(group_job(tip_ntime - 1)),
            Err(StandardChannelError::JobNtimeStartBelowChainTip)
        ));
        assert!(standard_channel.get_active_job().is_none());

        standard_channel
            .on_group_channel_job(group_job(tip_ntime))
            .unwrap();
        assert!(standard_channel.get_active_job().is_some());
    }

    #[test]
    fn test_group_job_reusing_a_stale_job_id_replaces_the_stale_job() {
        // Job IDs come from whichever factory built the job: the channel's own factory at open,
        // the group channel's afterwards. A group job can thus arrive under the ID of a job that
        // went stale on the last tip transition; the stale namesake is dropped and shares for
        // the ID validate against the live job.
        let standard_channel_id = 1;
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            1.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();
        // permissive channel target, so that acceptance only hinges on job resolution
        standard_channel.set_target(max_target).unwrap();

        let template = NewTemplate {
            template_id: 1,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };
        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        // network target: 000000000000d7c0... (hard, so no accidental BlockFound)
        let n_bits = 453040064;
        let tip_ntime = 1745596910;
        let prev_hash: binary_sv2::U256Owned = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        standard_channel.set_chain_tip(ChainTip::new(prev_hash, n_bits, tip_ntime));

        // the channel's own factory mints job 1
        standard_channel
            .on_new_template(template.clone(), coinbase_reward_outputs.clone())
            .unwrap();
        assert_eq!(standard_channel.get_active_job().unwrap().get_job_id(), 1);

        // a tip transition with no future job queued retires it as stale
        let next_prev_hash: binary_sv2::U256Owned = [
            200, 53, 253, 129, 214, 31, 43, 84, 179, 58, 58, 76, 128, 213, 24, 53, 38, 144, 205,
            88, 172, 20, 251, 22, 217, 141, 21, 221, 21, 0, 0, 0,
        ]
        .into();
        let next_tip_ntime = tip_ntime + 600;
        standard_channel
            .on_set_new_prev_hash(SetNewPrevHashTdp {
                template_id: 999,
                prev_hash: next_prev_hash.clone(),
                ntime_start: next_tip_ntime,
                n_bits,
                target: [0xff; 32].into(),
            })
            .unwrap();
        let share = |sequence_number: u32| SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number,
            job_id: 1,
            nonce: 0,
            ntime: next_tip_ntime,
            version: 536870912,
        };
        assert!(matches!(
            standard_channel.validate_share(share(0)),
            Err(ShareValidationError::Stale(_))
        ));

        // a fresh group factory mints its job 1 under the new tip
        let mut group_job_factory = crate::server::jobs::factory::JobFactory::new(true, None, None);
        let group_job = group_job_factory
            .new_extended_job(
                99,
                Some(ChainTip::new(next_prev_hash, n_bits, next_tip_ntime)),
                vec![],
                template,
                coinbase_reward_outputs,
                extranonce_prefix.len(),
            )
            .unwrap();
        assert_eq!(group_job.get_job_id(), 1);
        standard_channel.on_group_channel_job(group_job).unwrap();

        // ID 1 names the group job only: shares for it are validated, not rejected as stale
        assert_eq!(standard_channel.get_active_job().unwrap().get_job_id(), 1);
        assert!(matches!(
            standard_channel.validate_share(share(1)),
            Ok(ShareValidationResult::Valid(_))
        ));
    }

    #[test]
    fn test_reused_job_id_evicted_from_past_jobs_keeps_the_active_job_target() {
        // The channel's own factory and its group channel's both count from 1, so the job the
        // channel's factory mints can share its ID with the past job that its installation
        // evicts. The target mapping of the new job must survive that eviction, or every share
        // for the current job is rejected as InvalidJobId until the next job arrives.
        let standard_channel_id = 1;
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(extranonce_prefix.clone()).unwrap(),
            max_target,
            1.0,
            100,
            1.0,
            None,
            None,
            Some(2),
        )
        .unwrap();
        // permissive channel target, so that acceptance only hinges on job resolution
        standard_channel.set_target(max_target).unwrap();

        let template = |template_id: u64| NewTemplate {
            template_id,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };
        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        // network target: 000000000000d7c0... (hard, so no accidental BlockFound)
        let n_bits = 453040064;
        let tip_ntime = 1745596910;
        let prev_hash: binary_sv2::U256Owned = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        standard_channel.set_chain_tip(ChainTip::new(prev_hash.clone(), n_bits, tip_ntime));

        // group jobs 1, 2 and 3 fill the channel: 3 is active, 1 and 2 are past
        let mut group_job_factory = crate::server::jobs::factory::JobFactory::new(true, None, None);
        for template_id in 1..=3 {
            let group_job = group_job_factory
                .new_extended_job(
                    99,
                    Some(ChainTip::new(prev_hash.clone(), n_bits, tip_ntime)),
                    vec![],
                    template(template_id),
                    coinbase_reward_outputs.clone(),
                    extranonce_prefix.len(),
                )
                .unwrap();
            standard_channel.on_group_channel_job(group_job).unwrap();
        }
        assert_eq!(standard_channel.get_active_job().unwrap().get_job_id(), 3);

        // the channel's own factory mints job 1; installing it evicts group job 1
        standard_channel
            .on_new_template(template(4), coinbase_reward_outputs)
            .unwrap();
        assert_eq!(standard_channel.get_active_job().unwrap().get_job_id(), 1);

        let share = SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 0,
            job_id: 1,
            nonce: 0,
            ntime: tip_ntime,
            version: 536870912,
        };
        assert!(matches!(
            standard_channel.validate_share(share),
            Ok(ShareValidationResult::Valid(_))
        ));
    }

    #[test]
    fn test_get_job_target_is_the_target_each_job_was_created_with() {
        // A job keeps the channel target it was created with, so after a set_target the active
        // job and the past jobs are worth different targets: the per-job getter must report the
        // one validate_share checks against, and nothing for a job the channel dropped.
        let standard_channel_id = 1;
        let extranonce_prefix = [
            83, 116, 114, 97, 116, 117, 109, 32, 86, 50, 32, 83, 82, 73, 32, 80, 111, 111, 108, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]
        .to_vec();
        let max_target = Target::from_le_bytes([0xff; 32]);
        let mut standard_channel = StandardChannel::new(
            standard_channel_id,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(extranonce_prefix).unwrap(),
            max_target,
            1.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap();

        let template = |template_id: u64| NewTemplate {
            template_id,
            future_template: false,
            version: 536870912,
            coinbase_tx_version: 2,
            coinbase_prefix: vec![2, 159, 0, 0].try_into().unwrap(),
            coinbase_tx_input_sequence: 4294967294,
            coinbase_tx_value_remaining: SATS_AVAILABLE_IN_TEMPLATE,
            coinbase_tx_outputs_count: 1,
            coinbase_tx_outputs: vec![
                0, 0, 0, 0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209,
                222, 253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180,
                139, 235, 216, 54, 151, 78, 140, 249,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_locktime: 158,
            merkle_path: vec![].try_into().unwrap(),
        };
        let pubkey_hash = [
            235, 225, 183, 220, 194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194,
            8, 252,
        ];
        let mut script_bytes = vec![0]; // SegWit version 0
        script_bytes.push(20); // Push 20 bytes (length of pubkey hash)
        script_bytes.extend_from_slice(&pubkey_hash);
        let coinbase_reward_outputs = vec![TxOut {
            value: Amount::from_sat(SATS_AVAILABLE_IN_TEMPLATE),
            script_pubkey: ScriptBuf::from(script_bytes),
        }];

        // network target: 000000000000d7c0... (hard, so no accidental BlockFound)
        let n_bits = 453040064;
        let tip_ntime = 1745596910;
        let prev_hash: binary_sv2::U256Owned = [
            154, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        standard_channel.set_chain_tip(ChainTip::new(prev_hash, n_bits, tip_ntime));

        // job 1 is created at T1, the max target: any hash meets it
        let t1 = max_target;
        standard_channel.set_target(t1).unwrap();
        standard_channel
            .on_new_template(template(1), coinbase_reward_outputs.clone())
            .unwrap();
        assert_eq!(standard_channel.get_active_job().unwrap().get_job_id(), 1);

        // job 2 is created at T2, a target of 1: no hash meets it
        let mut t2_bytes = [0u8; 32];
        t2_bytes[0] = 1;
        let t2 = Target::from_le_bytes(t2_bytes);
        standard_channel.set_target(t2).unwrap();
        standard_channel
            .on_new_template(template(2), coinbase_reward_outputs.clone())
            .unwrap();
        assert_eq!(standard_channel.get_active_job().unwrap().get_job_id(), 2);

        assert_eq!(standard_channel.get_job_target(1), Some(&t1));
        assert_eq!(standard_channel.get_job_target(2), Some(&t2));
        assert_eq!(standard_channel.get_job_target(3), None);

        // the same share is accepted on job 1 (checked against T1) and refused on job 2
        // (checked against T2), so validate_share uses the target the getter reports
        let share = |job_id: u32| SubmitSharesStandardOwned {
            channel_id: standard_channel_id,
            sequence_number: 0,
            job_id,
            nonce: 0,
            ntime: tip_ntime,
            version: 536870912,
        };
        assert!(matches!(
            standard_channel.validate_share(share(1)),
            Ok(ShareValidationResult::Valid(_))
        ));
        assert!(matches!(
            standard_channel.validate_share(share(2)),
            Err(ShareValidationError::DoesNotMeetTarget(_))
        ));

        // the tip moves: jobs 1 and 2 go stale and are no longer worth any target
        let mut future_template = template(3);
        future_template.future_template = true;
        standard_channel
            .on_new_template(future_template, coinbase_reward_outputs)
            .unwrap();
        let future_job_id = standard_channel
            .get_future_job_id_from_template_id(3)
            .unwrap();
        // a future job is worth no target until it is activated
        assert_eq!(standard_channel.get_job_target(future_job_id), None);
        let new_prev_hash: binary_sv2::U256Owned = [
            155, 124, 239, 231, 221, 122, 160, 173, 164, 175, 87, 33, 74, 214, 191, 107, 73, 34, 0,
            162, 227, 16, 44, 40, 33, 73, 0, 0, 0, 0, 0, 0,
        ]
        .into();
        standard_channel
            .activate_future_job(
                future_job_id,
                ChainTip::new(new_prev_hash, n_bits, tip_ntime),
            )
            .unwrap();
        assert_eq!(standard_channel.get_job_target(1), None);
        assert_eq!(standard_channel.get_job_target(2), None);
        assert_eq!(standard_channel.get_job_target(future_job_id), Some(&t2));
    }

    /// The bytes of a prebuilt job: here the `NewExtendedMiningJob` a group channel
    /// built from the template of `test_future_job_activation_flow` with a 32-byte extranonce
    /// slot (`Sv2///` tag included), so that the pre-mined shares of the template tests apply.
    fn prebuilt_job() -> PrebuiltJob {
        PrebuiltJob {
            ntime_start: None,
            version: 536870912,
            coinbase_tx_prefix: vec![
                2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 42, 82, 0, 6, 83, 118, 50, 47, 47,
                47, 32,
            ]
            .try_into()
            .unwrap(),
            coinbase_tx_suffix: vec![
                255, 255, 255, 255, 2, 0, 242, 5, 42, 1, 0, 0, 0, 22, 0, 20, 235, 225, 183, 220,
                194, 147, 204, 170, 14, 231, 67, 168, 111, 137, 223, 130, 88, 194, 8, 252, 0, 0, 0,
                0, 0, 0, 0, 0, 38, 106, 36, 170, 33, 169, 237, 226, 246, 28, 63, 113, 209, 222,
                253, 63, 169, 153, 223, 163, 105, 83, 117, 92, 105, 6, 137, 121, 153, 98, 180, 139,
                235, 216, 54, 151, 78, 140, 249, 0, 0, 0, 0,
            ]
            .try_into()
            .unwrap(),
            merkle_path: vec![].try_into().unwrap(),
        }
    }

    // network target: 7fffff0000000000000000000000000000000000000000000000000000000000
    fn prebuilt_job_chain_tip() -> ChainTip {
        let prev_hash = [
            251, 175, 106, 40, 35, 87, 122, 90, 58, 51, 78, 32, 202, 236, 228, 36, 154, 174, 206,
            144, 147, 195, 21, 224, 195, 103, 214, 189, 51, 190, 24, 98,
        ]
        .into();
        ChainTip::new(prev_hash, 545259519, 1745596910)
    }

    /// Fills the 32-byte extranonce slot of `prebuilt_job` the way the extended channel of
    /// `test_share_validation_block_found` does with its prefix and the share's extranonce, so
    /// that the block that share finds is found here too.
    const PREBUILT_JOB_EXTRANONCE_PREFIX: [u8; 32] = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0,
        0, 0,
    ];

    fn prebuilt_job_channel() -> StandardChannel {
        StandardChannel::new(
            1,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(PREBUILT_JOB_EXTRANONCE_PREFIX.to_vec()).unwrap(),
            Target::from_le_bytes([0xff; 32]),
            1.0,
            100,
            1.0,
            None,
            None,
            None,
        )
        .unwrap()
    }

    // this share has hash 6b356f9f445f4cdfab140f69ff66803f8f98a0d8bcd089dc7d2bdeeee74a5f83
    // which satisfies the network target
    // 7fffff0000000000000000000000000000000000000000000000000000000000
    fn prebuilt_job_block_share(job_id: u32) -> SubmitSharesStandardOwned {
        SubmitSharesStandardOwned {
            channel_id: 1,
            sequence_number: 0,
            job_id,
            nonce: 0,
            ntime: 1745596971,
            version: 536870912,
        }
    }

    #[test]
    fn test_prebuilt_job_future_activation_flow_and_block_found() {
        let mut channel = prebuilt_job_channel();

        // an active job needs a chain tip the channel does not have yet
        let chain_tip = prebuilt_job_chain_tip();
        assert!(matches!(
            channel.on_prebuilt_job(PrebuiltJob {
                ntime_start: Some(chain_tip.ntime_start()),
                ..prebuilt_job()
            }),
            Err(StandardChannelError::ChainTipNotSet)
        ));

        let job_id = channel.on_prebuilt_job(prebuilt_job()).unwrap();
        assert!(channel.get_active_job().is_none());
        let future_job = channel.get_future_job(job_id).unwrap();
        assert!(future_job.is_future());
        assert_eq!(future_job.get_origin(), &JobOrigin::Prebuilt);
        assert_eq!(future_job.get_version(), 536870912);
        assert_eq!(
            future_job.get_extranonce_prefix(),
            &PREBUILT_JOB_EXTRANONCE_PREFIX
        );
        assert!(future_job.get_coinbase_outputs().is_empty());

        // an unknown job id activates nothing and leaves the channel untouched
        assert!(matches!(
            channel.activate_future_job(job_id + 1, chain_tip.clone()),
            Err(StandardChannelError::JobIdNotFound)
        ));
        assert!(channel.get_chain_tip().is_none());
        assert!(channel.get_future_job(job_id).is_some());

        channel
            .activate_future_job(job_id, chain_tip.clone())
            .unwrap();
        assert_eq!(channel.get_chain_tip(), Some(&chain_tip));
        assert!(channel.get_future_job(job_id).is_none());
        let active_job = channel.get_active_job().unwrap();
        assert_eq!(active_job.get_job_id(), job_id);
        assert_eq!(active_job.get_ntime_start(), Some(chain_tip.ntime_start()));

        // the found block's coinbase is the given bytes around the extranonce prefix, with no
        // template to report
        let Ok(ShareValidationResult::BlockFound(_, template_id, coinbase)) =
            channel.validate_share(prebuilt_job_block_share(job_id))
        else {
            panic!("expected BlockFound");
        };
        assert_eq!(template_id, None);
        let job = prebuilt_job();
        let mut expected_coinbase = job.coinbase_tx_prefix.to_owned_bytes();
        expected_coinbase.extend_from_slice(&PREBUILT_JOB_EXTRANONCE_PREFIX);
        expected_coinbase.extend_from_slice(&job.coinbase_tx_suffix.to_owned_bytes());
        assert_eq!(coinbase, expected_coinbase);
        assert_eq!(channel.get_share_accounting().get_blocks_found(), 1);
    }

    #[test]
    fn test_prebuilt_job_active_under_chain_tip() {
        let mut channel = prebuilt_job_channel();
        let chain_tip = prebuilt_job_chain_tip();
        channel.set_chain_tip(chain_tip.clone());

        // a job under the current tip (a target change) carries the ntime_start it is given,
        // here the tip's, and retires the previously active job to the past set, where it still
        // accepts shares
        let job = PrebuiltJob {
            ntime_start: Some(chain_tip.ntime_start()),
            ..prebuilt_job()
        };
        let first_job_id = channel.on_prebuilt_job(job.clone()).unwrap();
        let second_job_id = channel.on_prebuilt_job(job).unwrap();
        assert_ne!(first_job_id, second_job_id);
        let active_job = channel.get_active_job().unwrap();
        assert_eq!(active_job.get_job_id(), second_job_id);
        assert_eq!(active_job.get_ntime_start(), Some(chain_tip.ntime_start()));
        assert!(channel.get_past_job(first_job_id).is_some());
        assert!(matches!(
            channel.validate_share(prebuilt_job_block_share(first_job_id)),
            Ok(ShareValidationResult::BlockFound(_, None, _))
        ));
    }

    #[test]
    fn test_prebuilt_job_imported_from_group_channel() {
        // the member channel imports the group's prebuilt job like a template one, and it
        // serves the job the channel would build for the same bytes
        let mut group_channel = GroupChannel::new_for_pool(99, 32, true, String::new()).unwrap();
        let group_job_id = group_channel.on_prebuilt_job(prebuilt_job()).unwrap();
        let group_job = group_channel.get_future_job(group_job_id).unwrap().clone();

        let mut channel = prebuilt_job_channel();
        channel.on_group_channel_job(group_job).unwrap();
        let imported_job = channel.get_future_job(group_job_id).unwrap().clone();

        let mut direct_channel = prebuilt_job_channel();
        let direct_job_id = direct_channel.on_prebuilt_job(prebuilt_job()).unwrap();
        let direct_job = direct_channel.get_future_job(direct_job_id).unwrap();

        assert_eq!(imported_job.get_origin(), &JobOrigin::Prebuilt);
        assert_eq!(
            imported_job.get_extranonce_prefix(),
            &PREBUILT_JOB_EXTRANONCE_PREFIX
        );
        assert_eq!(imported_job.get_merkle_root(), direct_job.get_merkle_root());
        assert_eq!(
            imported_job.get_coinbase_tx_prefix(),
            direct_job.get_coinbase_tx_prefix()
        );
        assert_eq!(
            imported_job.get_coinbase_tx_suffix(),
            direct_job.get_coinbase_tx_suffix()
        );
    }

    #[test]
    fn test_prebuilt_job_that_is_not_a_coinbase_is_refused() {
        // the merkle root is computed from the bytes around the extranonce prefix, so bytes that
        // do not deserialize as a coinbase transaction have no job to serve
        let mut channel = prebuilt_job_channel();
        let job = PrebuiltJob {
            coinbase_tx_prefix: vec![1, 2, 3].try_into().unwrap(),
            coinbase_tx_suffix: vec![4, 5].try_into().unwrap(),
            ..prebuilt_job()
        };
        assert!(matches!(
            channel.on_prebuilt_job(job),
            Err(StandardChannelError::JobFactoryError(
                JobFactoryError::InvalidPrebuiltCoinbase
            ))
        ));
        assert!(channel.get_future_job(1).is_none());
    }

    #[test]
    fn test_prebuilt_job_carries_its_own_ntime_start() {
        // the application stamps the job with the time it was produced, which is above the
        // tip's ntime_start once the tip has aged (§5.3.15), and the miner starts hashing there
        // (§5.3.11); shares are bounded by the job's ntime_start, not the tip's, whether the job
        // is installed directly or imported from a group channel, and a job below the tip's is
        // refused
        let tip_ntime = 1745596910;
        // network target 000000000000d7c0..., so that no share finds a block by accident
        let chain_tip = ChainTip::new([9u8; 32].into(), 453040064, tip_ntime);
        let job_ntime_start = tip_ntime + 7300;
        let job = PrebuiltJob {
            ntime_start: Some(job_ntime_start),
            ..prebuilt_job()
        };

        // permissive channel target, recorded for the jobs installed below, so that acceptance
        // only hinges on the nTime bounds
        let max_target = Target::from_le_bytes([0xff; 32]);
        let mut direct = prebuilt_job_channel();
        direct.set_target(max_target).unwrap();
        direct.set_chain_tip(chain_tip.clone());
        assert!(matches!(
            direct.on_prebuilt_job(PrebuiltJob {
                ntime_start: Some(tip_ntime - 1),
                ..prebuilt_job()
            }),
            Err(StandardChannelError::JobNtimeStartBelowChainTip)
        ));
        assert!(direct.get_active_job().is_none());
        // the refused job consumed no job id
        let direct_job_id = direct.on_prebuilt_job(job.clone()).unwrap();
        assert_eq!(direct_job_id, 1);

        let mut group_channel = GroupChannel::new_for_pool(99, 32, true, String::new()).unwrap();
        group_channel.set_chain_tip(chain_tip.clone());
        let group_job_id = group_channel.on_prebuilt_job(job).unwrap();
        let mut imported = prebuilt_job_channel();
        imported.set_target(max_target).unwrap();
        imported.set_chain_tip(chain_tip);
        imported
            .on_group_channel_job(group_channel.get_active_job().unwrap().clone())
            .unwrap();

        for (channel, job_id) in [(&mut direct, direct_job_id), (&mut imported, group_job_id)] {
            assert_eq!(
                channel.get_active_job().unwrap().get_ntime_start(),
                Some(job_ntime_start)
            );
            let share = |sequence_number: u32, ntime: u32| SubmitSharesStandardOwned {
                channel_id: 1,
                sequence_number,
                job_id,
                nonce: 0,
                ntime,
                version: 536870912,
            };
            assert!(matches!(
                channel.validate_share(share(0, job_ntime_start - 1)),
                Err(ShareValidationError::Invalid(_))
            ));
            assert!(matches!(
                channel
                    .validate_share(share(1, job_ntime_start + crate::MAX_FUTURE_BLOCK_TIME + 1)),
                Err(ShareValidationError::Invalid(_))
            ));
            assert!(matches!(
                channel.validate_share(share(2, job_ntime_start)),
                Ok(ShareValidationResult::Valid(_))
            ));
        }
    }

    // The largest `coinbase_tx_outputs` of a template, as one output whose script fills the
    // `B064K` and as the most outputs that fit, each with its `coinbase_tx_outputs_count`.
    fn largest_coinbase_tx_outputs() -> [(u32, Vec<u8>); 2] {
        let max_len = u16::MAX as usize;

        // the value and the script length take 11 bytes
        let mut one_script = vec![0, 0, 0, 0, 0, 0, 0, 0, 0xfd];
        one_script.extend_from_slice(&((max_len - 11) as u16).to_le_bytes());
        one_script.resize(max_len, 0x51);

        // an output with an empty script takes 9 bytes
        let count = max_len / 9;

        [(1, one_script), (count as u32, vec![0; count * 9])]
    }

    fn channel_with_template_jobs(
        coinbase_tx_outputs_count: u32,
        coinbase_tx_outputs: &[u8],
        jobs: usize,
        max_past_jobs: Option<usize>,
    ) -> StandardChannel {
        let mut channel = StandardChannel::new(
            1,
            "user_identity".to_string(),
            ExtranoncePrefix::from_wire(vec![0xab; 32]).unwrap(),
            Target::from_le_bytes([0xff; 32]),
            1.0,
            100,
            1.0,
            None,
            None,
            max_past_jobs,
        )
        .unwrap();
        channel.set_chain_tip(ChainTip::new([0; 32].into(), 545259519, 1745596910));
        for template_id in 0..jobs as u64 {
            let template = NewTemplate {
                template_id,
                future_template: false,
                version: 536870912,
                coinbase_tx_version: 2,
                coinbase_prefix: vec![82, 0].try_into().unwrap(),
                coinbase_tx_input_sequence: 4294967295,
                coinbase_tx_value_remaining: 0,
                coinbase_tx_outputs_count,
                coinbase_tx_outputs: coinbase_tx_outputs.to_vec().try_into().unwrap(),
                coinbase_tx_locktime: 0,
                merkle_path: vec![].try_into().unwrap(),
            };
            channel.on_new_template(template, vec![]).unwrap();
        }
        channel
    }

    #[test]
    fn test_standard_job_debug_output_is_bounded() {
        for (count, coinbase_tx_outputs) in largest_coinbase_tx_outputs() {
            let channel = channel_with_template_jobs(count, &coinbase_tx_outputs, 1, None);
            let rendered = format!("{:?}", channel.get_active_job().unwrap());
            assert!(rendered.len() < 8 * 1024, "{}", rendered.len());
        }

        // short fields are printed in full
        let channel = channel_with_template_jobs(1, &[0, 0, 0, 0, 0, 0, 0, 0, 1, 0x51], 1, None);
        let job = channel.get_active_job().unwrap();
        let output = &job.get_coinbase_outputs()[0];
        assert_eq!(
            format!("{job:?}"),
            format!(
                "StandardJob {{ origin: {:?}, extranonce_prefix: {}, coinbase_outputs: \
                 [TxOut {{ value: {:?}, script_pubkey: {} }}], coinbase_tx_prefix: {}, \
                 coinbase_tx_suffix: {}, job_message: {:?} }}",
                job.get_origin(),
                bytes_to_hex(job.get_extranonce_prefix()),
                output.value,
                bytes_to_hex(output.script_pubkey.as_bytes()),
                bytes_to_hex(job.get_coinbase_tx_prefix()),
                bytes_to_hex(job.get_coinbase_tx_suffix()),
                job.get_job_message(),
            )
        );
    }

    #[test]
    fn test_standard_channel_debug_output_is_bounded() {
        // what a channel holds by default, the active job and MAX_PAST_JOBS past jobs, and more
        // accepted shares than are listed
        for (count, coinbase_tx_outputs) in largest_coinbase_tx_outputs() {
            let mut channel =
                channel_with_template_jobs(count, &coinbase_tx_outputs, MAX_PAST_JOBS + 1, None);
            for sequence_number in 0..100u32 {
                let mut share_hash = [0; 32];
                share_hash[..4].copy_from_slice(&sequence_number.to_le_bytes());
                channel.share_accounting.update_share_accounting(
                    1.0,
                    sequence_number,
                    Hash::from_byte_array(share_hash),
                );
            }
            let rendered = format!("{channel:?}");
            assert!(rendered.len() < 128 * 1024, "{}", rendered.len());
            // the three targets of the channel and the target of every job
            assert_eq!(rendered.matches("Target(").count(), 3 + MAX_PAST_JOBS + 1);
        }

        let short_outputs = [0, 0, 0, 0, 0, 0, 0, 0, 1, 0x51];

        // a channel that keeps three past jobs more lists no more targets, and says so
        let channel = channel_with_template_jobs(
            1,
            &short_outputs,
            MAX_PAST_JOBS + 4,
            Some(MAX_PAST_JOBS + 3),
        );
        let rendered = format!("{channel:?}");
        assert_eq!(rendered.matches("Target(").count(), 3 + MAX_PAST_JOBS + 1);
        assert!(
            rendered.contains("…<truncated 3 items>], nominal_hashrate: "),
            "{rendered}"
        );

        // short fields are printed in full
        let channel = channel_with_template_jobs(1, &short_outputs, 1, None);
        assert_eq!(
            format!("{channel:?}"),
            format!(
                "StandardChannel {{ channel_id: 1, user_identity: \"user_identity\", \
                 extranonce_prefix: {:?}, requested_max_target: {:?}, target: {:?}, \
                 hashrate_target: {:?}, upstream_target: None, \
                 job_id_to_target: [(1, {:?})], nominal_hashrate: 1.0, \
                 stable_hashrate: false, share_accounting: {:?}, \
                 expected_share_per_minute: 1.0, job_store: {:?}, job_factory: {:?}, \
                 chain_tip: {:?} }}",
                channel.extranonce_prefix,
                channel.requested_max_target,
                channel.target,
                channel.hashrate_target,
                channel.target,
                channel.share_accounting,
                channel.job_store,
                channel.job_factory,
                channel.chain_tip,
            )
        );
    }
}
