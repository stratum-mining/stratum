//! Share Validation - Mining Server Abstraction.
//!
//! This module provides types and logic for validating mining shares and tracking share accounting
//! state on a mining server. It is used to determine the outcome of submitted shares, track
//! duplicate submissions, maintain batch acknowledgment state, and compute share statistics for
//! downstream Stratum V2 (SV2) messaging.
//!
//! ## Responsibilities
//!
//! - **Share Validation Result**: Encapsulates the result of validating a mining share, including
//!   success, batch acknowledgment, and block discovery.
//! - **Share Validation Error**: Enumerates possible failure reasons when validating a share.
//! - **Share Accounting**: Tracks per-channel share statistics, acknowledges batches, detects
//!   duplicate shares, tracks rejected shares, and maintains best difficulty found.
//!
//! ## Usage
//!
//! Intended for use within mining server implementations that process SV2 share submissions and
//! issue `SubmitShares.Success` or `SubmitShares.Error` messages. Not intended for use by mining
//! clients.

use crate::server::{FirstItems, HexPrefix, MAX_DEBUG_ITEMS};
use binary_sv2::U256Owned;
use bitcoin::hashes::sha256d::Hash;
use std::collections::{HashMap, HashSet, VecDeque};

/// The outcome of share validation, from the perspective of a Mining Server.
///
/// The [`ShareValidationResult::Valid`] variant carries the hash of the accepted share.
///
/// The [`ShareValidationResult::BlockFound`] variant carries:
/// - `share_hash`: The hash of the share that solved the block.
/// - `template_id`: The template ID associated with the job (as `Option<u64>`), or `None` for custom and prebuilt jobs.
/// - `coinbase`: The serialized coinbase transaction for the block (as `Vec<u8>`). For a prebuilt
///   job this is `coinbase_tx_prefix || extranonce || coinbase_tx_suffix` as handed over, without
///   the BIP141 data a SegWit block needs; see
///   [`PrebuiltJob`](crate::server::jobs::PrebuiltJob).
///
/// `Debug` prints the coinbase as hex, cut down to its first 255 bytes.
pub enum ShareValidationResult {
    /// The share is valid and accepted.
    Valid(Hash),
    /// The share solves a block.
    /// Contains:
    /// - `share_hash`: The hash of the share that solved the block.
    /// - `template_id`: The template ID associated with the job, or `None` for custom and prebuilt jobs.
    /// - `coinbase`: The serialized coinbase transaction for the block. For a prebuilt job this is
    ///   `coinbase_tx_prefix || extranonce || coinbase_tx_suffix` as handed over, without the
    ///   BIP141 data a SegWit block needs; see [`PrebuiltJob`](crate::server::jobs::PrebuiltJob).
    BlockFound(Hash, Option<u64>, Vec<u8>),
}

impl core::fmt::Debug for ShareValidationResult {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Valid(share_hash) => f.debug_tuple("Valid").field(share_hash).finish(),
            Self::BlockFound(share_hash, template_id, coinbase) => f
                .debug_tuple("BlockFound")
                .field(share_hash)
                .field(template_id)
                .field(&HexPrefix(coinbase))
                .finish(),
        }
    }
}

/// The error variants that can occur during share validation.
///
/// Variants carrying `&'static str` are intended to be used as `error_code` values in
/// [`SubmitSharesError`](mining_sv2::SubmitSharesError).
///
/// Variants without `&'static str` SHOULD lead to a client disconnection or application
/// shutdown.
#[derive(Debug)]
pub enum ShareValidationError {
    /// The share is invalid for unspecified reasons.
    Invalid(&'static str),
    /// The share is stale due to chain tip changes.
    Stale(&'static str),
    /// The submitted job ID does not refer to any known job for this channel.
    InvalidJobId(&'static str),
    /// The share does not meet the required target difficulty.
    DoesNotMeetTarget(&'static str),
    /// The submitted share attempts version rolling when not allowed.
    VersionRollingNotAllowed(&'static str),
    /// The share is a duplicate of a previously accepted share.
    DuplicateShare(&'static str),
    /// The share extranonce size is different from the channel's rollable extranonce size.
    BadExtranonceSize(&'static str),
    /// No chain tip is set for the channel (required for share validation).
    NoChainTip,
    /// The accepted-share dedup cache is full (see [`crate::seen_shares_budget`]).
    ///
    /// Forgetting a still-valid hash would re-enable duplicate-share replay (double-counted
    /// shares are payout fraud), so on the server side the budget is a hard limit rather than an
    /// eviction threshold. Reaching it means the share rate has far outrun the channel's
    /// configured expectation across the retained chain tips (see
    /// [`crate::seen_shares_budget`], including its block-cadence assumption), so the embedding
    /// application should close the channel.
    SeenSharesBudgetExhausted,
}

/// The state of share validation in the context of some specific channel (either Extended or
/// Standard).
///
/// This struct manages per-channel share statistics, batch acknowledgment, duplicate detection,
/// rejected-share accounting, and difficulty tracking. Only meant for usage on Mining Servers.
///
/// `Debug` lists at most 16 of the accepted share hashes of each `prev_hash`.
#[derive(Clone)]
pub struct ShareAccounting {
    last_share_sequence_number: u32,
    shares_accepted: u32,
    rejected_shares: HashMap<String, u32>,
    share_work_sum: f64,
    last_batch_accepted: u32,
    last_batch_work_sum: f64,
    batch_acknowledged: bool,
    share_batch_size: usize,
    // hashes accepted under `prev_hash`
    seen_shares: HashSet<Hash>,
    prev_hash: Option<U256Owned>,
    // hashes accepted under the prev_hashes the channel left, least recently left first; at most
    // `PAST_PREV_HASHES` entries
    past_seen_shares: VecDeque<(U256Owned, HashSet<Hash>)>,
    seen_shares_budget: usize,
    best_diff: f64,
    blocks_found: u32,
}

impl core::fmt::Debug for ShareAccounting {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // one entry per `prev_hash` the channel left, at most `PAST_PREV_HASHES`: only the hashes
        // of each are cut
        let past_seen_shares = self
            .past_seen_shares
            .iter()
            .map(|(prev_hash, hashes)| (prev_hash, FirstItems(hashes.iter(), MAX_DEBUG_ITEMS)));
        f.debug_struct("ShareAccounting")
            .field(
                "last_share_sequence_number",
                &self.last_share_sequence_number,
            )
            .field("shares_accepted", &self.shares_accepted)
            .field("rejected_shares", &self.rejected_shares)
            .field("share_work_sum", &self.share_work_sum)
            .field("last_batch_accepted", &self.last_batch_accepted)
            .field("last_batch_work_sum", &self.last_batch_work_sum)
            .field("batch_acknowledged", &self.batch_acknowledged)
            .field("share_batch_size", &self.share_batch_size)
            .field(
                "seen_shares",
                &FirstItems(self.seen_shares.iter(), MAX_DEBUG_ITEMS),
            )
            .field("prev_hash", &self.prev_hash)
            .field(
                "past_seen_shares",
                &FirstItems(past_seen_shares, MAX_DEBUG_ITEMS),
            )
            .field("seen_shares_budget", &self.seen_shares_budget)
            .field("best_diff", &self.best_diff)
            .field("blocks_found", &self.blocks_found)
            .finish()
    }
}

impl ShareAccounting {
    /// Constructs a new `ShareAccounting` instance for a channel.
    ///
    /// `share_batch_size` controls how many accepted shares trigger a batch acknowledgment.
    ///
    /// `seen_shares_budget` bounds the accepted-share dedup cache; channels derive it from their
    /// expected share rate via [`crate::seen_shares_budget`]. Once
    /// [`is_seen_shares_budget_exhausted`](Self::is_seen_shares_budget_exhausted) reports `true`,
    /// share validation fails with [`ShareValidationError::SeenSharesBudgetExhausted`].
    pub fn new(share_batch_size: usize, seen_shares_budget: usize) -> Self {
        Self {
            last_share_sequence_number: 0,
            shares_accepted: 0,
            rejected_shares: HashMap::new(),
            share_work_sum: 0.0,
            last_batch_accepted: 0,
            last_batch_work_sum: 0.0,
            batch_acknowledged: false,
            share_batch_size,
            seen_shares: HashSet::new(),
            prev_hash: None,
            past_seen_shares: VecDeque::new(),
            seen_shares_budget,
            best_diff: 0.0,
            blocks_found: 0,
        }
    }

    /// Increments rejected-share accounting for a share-validation `error_code`.
    ///
    /// Intended to be called by channel validation paths when returning a
    /// [`ShareValidationError`] variant that carries an `error_code`.
    /// Validation errors that do not map to `SubmitShares.Error` should not be counted here.
    ///
    /// Saturates at `u32::MAX`.
    pub fn increment_rejected_shares(&mut self, error_code: &str) {
        if let Some(count) = self.rejected_shares.get_mut(error_code) {
            *count = count.saturating_add(1);
        } else {
            self.rejected_shares.insert(error_code.to_string(), 1);
        }
    }

    /// Updates internal accounting for a newly accepted share.
    ///
    /// - Increments total shares accepted (saturates at `u32::MAX`) and work sum.
    /// - Increments last batch accepted (saturates at `u32::MAX`) and work sum,
    ///   resetting when a new batch starts.
    /// - Updates last accepted sequence number.
    /// - Records the share hash to detect duplicates.
    pub fn update_share_accounting(
        &mut self,
        share_work: f64,
        share_sequence_number: u32,
        share_hash: Hash,
    ) {
        self.last_share_sequence_number = share_sequence_number;
        self.shares_accepted = self.shares_accepted.saturating_add(1);
        self.share_work_sum += share_work;
        self.seen_shares.insert(share_hash);

        if self.batch_acknowledged || self.should_acknowledge() {
            self.last_batch_accepted = 1;
            self.last_batch_work_sum = share_work;
            self.batch_acknowledged = false;
        } else {
            self.last_batch_accepted = self.last_batch_accepted.saturating_add(1);
            self.last_batch_work_sum += share_work;
        }
    }

    /// Tells the accounting which `prev_hash` the shares accepted from now on are mined on.
    ///
    /// Must be called whenever the channel's chain tip is set. Setting the current `prev_hash`
    /// again changes nothing: job and template IDs are not committed into the block header, so a
    /// job replaced under the same `prev_hash` commits to the same header space as its
    /// predecessor.
    ///
    /// A different `prev_hash` sets the current hashes aside instead of discarding them, and
    /// brings back the ones accepted under the new `prev_hash` if the channel has been on it
    /// before: a chain tip can come back (a reorg, competing blocks at the same height, a custom
    /// job on another tip), and a job that commits to the same coinbase and merkle path as one
    /// served during the earlier visit reproduces the same headers, so a proof credited then must
    /// still be a duplicate. Hashes of different `prev_hash`es never collide, as the header
    /// commits to it, so keeping them costs memory only.
    ///
    /// The hashes of the [`crate::PAST_PREV_HASHES`] most recently left `prev_hash`es are
    /// kept; beyond that the least recently left one is forgotten, whatever its size. A
    /// `prev_hash` is never forgotten to make room for hashes: retained hashes all count towards
    /// the seen-shares budget, see
    /// [`is_seen_shares_budget_exhausted`](Self::is_seen_shares_budget_exhausted).
    pub fn set_prev_hash(&mut self, prev_hash: U256Owned) {
        let Some(left) = self.prev_hash.replace(prev_hash.clone()) else {
            // first tip: whatever was accepted before it is attributed to it
            return;
        };
        if left == prev_hash {
            return;
        }
        let returning = self
            .past_seen_shares
            .iter()
            .position(|(past, _)| *past == prev_hash)
            .and_then(|i| self.past_seen_shares.remove(i))
            .map(|(_, hashes)| hashes)
            .unwrap_or_default();
        let left_hashes = core::mem::replace(&mut self.seen_shares, returning);
        self.past_seen_shares.push_back((left, left_hashes));
        if self.past_seen_shares.len() > crate::PAST_PREV_HASHES {
            self.past_seen_shares.pop_front();
        }
    }

    /// Returns `true` once the accepted-share dedup cache has reached its budget.
    ///
    /// The budget covers every retained hash: the ones accepted under the current `prev_hash`
    /// and the ones kept for the `prev_hash`es the channel left (see
    /// [`set_prev_hash`](Self::set_prev_hash)).
    ///
    /// Evicting a still-valid hash is never acceptable on a server (it would re-enable
    /// duplicate-share replay), so overflow is an explicit failure instead: share validation
    /// returns [`ShareValidationError::SeenSharesBudgetExhausted`] and the embedding application
    /// should close the channel. The budget is unreachable by a well-behaved channel, see
    /// [`crate::seen_shares_budget`].
    pub fn is_seen_shares_budget_exhausted(&self) -> bool {
        let retained = self.seen_shares.len()
            + self
                .past_seen_shares
                .iter()
                .map(|(_, hashes)| hashes.len())
                .sum::<usize>();
        retained >= self.seen_shares_budget
    }

    /// Returns the sequence number of the last accepted share.
    pub fn get_last_share_sequence_number(&self) -> u32 {
        self.last_share_sequence_number
    }

    /// Returns the number of shares accepted in the last batch.
    pub fn get_last_batch_accepted(&self) -> u32 {
        self.last_batch_accepted
    }

    /// Returns the sum of work contributed by shares in the last batch.
    ///
    /// Note: this is meant to be used for `SubmitShares.Success` messages.
    /// Therefore, it truncates `f64` into `u64`.
    pub fn get_last_batch_work_sum(&self) -> u64 {
        self.last_batch_work_sum as u64
    }

    /// Returns the total number of shares accepted on this channel.
    ///
    /// Note: this is not what we use for `SubmitShares.Success` messages.
    /// Instead, there we should use `get_last_batch_accepted()`.
    pub fn get_shares_accepted(&self) -> u32 {
        self.shares_accepted
    }

    /// Returns the number of rejected shares tracked for a specific `error_code`.
    pub fn get_rejected_shares_error_count(&self, error_code: &str) -> u32 {
        self.rejected_shares.get(error_code).copied().unwrap_or(0)
    }

    /// Returns an iterator over rejected shares by error code.
    pub fn get_rejected_shares(&self) -> impl Iterator<Item = (&str, u32)> + '_ {
        self.rejected_shares
            .iter()
            .map(|(error_code, count)| (error_code.as_str(), *count))
    }

    /// Returns the total number of rejected shares on this channel.
    ///
    /// Saturates at `u32::MAX`.
    pub fn get_rejected_shares_count(&self) -> u32 {
        self.rejected_shares
            .values()
            .copied()
            .fold(0, u32::saturating_add)
    }

    /// Returns the sum of work contributed by all accepted shares.
    ///
    /// Note: this is not what we use for `SubmitShares.Success` messages.
    /// Instead, there we should use `get_last_batch_work_sum()`.
    pub fn get_share_work_sum(&self) -> f64 {
        self.share_work_sum
    }

    /// Returns the configured batch size for share acknowledgments.
    pub fn get_share_batch_size(&self) -> usize {
        self.share_batch_size
    }

    /// Returns true if the current batch is full and ready for acknowledgment.
    pub fn should_acknowledge(&self) -> bool {
        self.last_batch_accepted == self.share_batch_size as u32
    }

    /// Checks if the share hash has already been accepted (duplicate detection).
    ///
    /// Only the hashes accepted under the current `prev_hash` are looked up: the header commits
    /// to `prev_hash`, so a share mined on it cannot match a hash accepted under another one.
    /// Those are kept aside and looked up again once the channel returns to their `prev_hash`,
    /// see [`set_prev_hash`](Self::set_prev_hash).
    pub fn is_share_seen(&self, share_hash: Hash) -> bool {
        self.seen_shares.contains(&share_hash)
    }

    /// Returns the highest difficulty found among accepted shares.
    pub fn get_best_diff(&self) -> f64 {
        self.best_diff
    }

    /// Updates the best difficulty if the new value is higher.
    pub fn update_best_diff(&mut self, diff: f64) {
        if diff > self.best_diff {
            self.best_diff = diff;
        }
    }

    /// Increments the blocks found counter.
    ///
    /// Saturates at `u32::MAX`.
    pub fn increment_blocks_found(&mut self) {
        self.blocks_found = self.blocks_found.saturating_add(1);
    }

    /// Marks the current batch as acknowledged so the next accepted share starts a fresh batch.
    ///
    /// Call this after a mid-batch `SubmitShares.Success` is guaranteed to be sent (e.g. on
    /// block-found events) to avoid double-counting shares in the next batch boundary
    /// acknowledgment.
    ///
    /// To acknowledge a batch that is not full for any other reason (e.g. on a timer), use
    /// [`close_partial_batch`](Self::close_partial_batch), which also tells whether there is
    /// anything to acknowledge.
    pub fn mark_batch_acknowledged(&mut self) {
        self.batch_acknowledged = true;
    }

    /// Closes the current batch before it is full, so that its shares can be acknowledged
    /// without waiting for the rest of the batch.
    ///
    /// Returns `true` if the batch holds accepted shares that no `SubmitShares.Success` has
    /// reported yet. The caller must then send one, taking `last_sequence_number` from
    /// [`get_last_share_sequence_number`](Self::get_last_share_sequence_number),
    /// `new_submits_accepted_count` from
    /// [`get_last_batch_accepted`](Self::get_last_batch_accepted) and `new_shares_sum` from
    /// [`get_last_batch_work_sum`](Self::get_last_batch_work_sum). The next accepted share starts
    /// a fresh batch.
    ///
    /// Returns `false` otherwise: the batch is empty, it has been closed already, or it is full.
    /// A full batch is not acknowledged through this method: the caller does it as soon as
    /// [`should_acknowledge`](Self::should_acknowledge) returns `true`.
    #[must_use = "when this returns `true`, a `SubmitShares.Success` must be sent for the batch"]
    pub fn close_partial_batch(&mut self) -> bool {
        if self.batch_acknowledged || self.should_acknowledge() || self.last_batch_accepted == 0 {
            return false;
        }
        self.batch_acknowledged = true;
        true
    }

    /// Returns the total number of blocks found on this channel.
    pub fn get_blocks_found(&self) -> u32 {
        self.blocks_found
    }
}

#[cfg(test)]
mod tests {
    use super::ShareAccounting;
    use bitcoin::hashes::Hash as _;

    #[test]
    fn rejected_shares_are_tracked_by_error_code() {
        let mut accounting = ShareAccounting::new(10, 1_200);

        accounting.increment_rejected_shares("difficulty-too-low");
        accounting.increment_rejected_shares("duplicate-share");
        accounting.increment_rejected_shares("difficulty-too-low");

        assert_eq!(accounting.get_rejected_shares_count(), 3);
        assert_eq!(
            accounting.get_rejected_shares_error_count("difficulty-too-low"),
            2
        );
        assert_eq!(
            accounting.get_rejected_shares_error_count("duplicate-share"),
            1
        );
    }

    #[test]
    fn counters_saturate_at_u32_max() {
        let mut accounting = ShareAccounting::new(10, 1_200);

        accounting.shares_accepted = u32::MAX - 1;
        accounting.blocks_found = u32::MAX;
        accounting.last_batch_accepted = u32::MAX - 1;

        accounting.update_share_accounting(1.0, 0, bitcoin::hashes::sha256d::Hash::all_zeros());
        assert_eq!(accounting.shares_accepted, u32::MAX);
        assert_eq!(accounting.last_batch_accepted, u32::MAX);

        accounting.update_share_accounting(1.0, 1, bitcoin::hashes::sha256d::Hash::all_zeros());
        assert_eq!(accounting.shares_accepted, u32::MAX);
        assert_eq!(accounting.last_batch_accepted, u32::MAX);

        accounting.increment_blocks_found();
        assert_eq!(accounting.blocks_found, u32::MAX);
        accounting.increment_blocks_found();
        assert_eq!(accounting.blocks_found, u32::MAX);
    }

    // Feeds `shares` accepted shares of work 1.0 each, acknowledging the way a server does: a full
    // batch right after the share that fills it, and a partial batch whenever `close_at` says so.
    // Returns the `(new_submits_accepted_count, new_shares_sum)` of every acknowledgment.
    fn acknowledgments(
        accounting: &mut ShareAccounting,
        shares: u32,
        close_at: &[u32],
    ) -> Vec<(u32, u64)> {
        let mut sent = Vec::new();
        for sequence_number in 1..=shares {
            let mut hash = [0; 32];
            hash[..4].copy_from_slice(&sequence_number.to_le_bytes());
            accounting.update_share_accounting(
                1.0,
                sequence_number,
                bitcoin::hashes::sha256d::Hash::from_byte_array(hash),
            );
            if accounting.should_acknowledge()
                || (close_at.contains(&sequence_number) && accounting.close_partial_batch())
            {
                sent.push((
                    accounting.get_last_batch_accepted(),
                    accounting.get_last_batch_work_sum(),
                ));
            }
        }
        sent
    }

    #[test]
    fn partial_batch_is_reported_once() {
        let mut accounting = ShareAccounting::new(10, 1_200);
        assert!(!accounting.close_partial_batch(), "no share accepted yet");

        assert_eq!(acknowledgments(&mut accounting, 3, &[3]), [(3, 3)]);
        assert!(!accounting.close_partial_batch(), "already closed");
    }

    #[test]
    fn every_share_is_reported_exactly_once_across_full_and_partial_batches() {
        let mut accounting = ShareAccounting::new(4, 1_200);

        // closing is asked for after shares 2, 4, 5, 6 and 11, none of which fills its batch
        let sent = acknowledgments(&mut accounting, 11, &[2, 4, 5, 6, 11]);

        assert_eq!(sent, [(2, 2), (2, 2), (1, 1), (1, 1), (4, 4), (1, 1)]);
        assert!(!accounting.close_partial_batch());
        assert_eq!(
            sent.iter().map(|(accepted, _)| accepted).sum::<u32>(),
            accounting.get_shares_accepted()
        );
        assert_eq!(
            sent.iter().map(|(_, work)| work).sum::<u64>(),
            accounting.get_share_work_sum() as u64
        );
    }

    #[test]
    fn full_batch_is_not_reported_again() {
        let mut accounting = ShareAccounting::new(4, 1_200);

        assert_eq!(acknowledgments(&mut accounting, 4, &[]), [(4, 4)]);

        assert!(!accounting.close_partial_batch());
    }

    #[test]
    fn batch_reported_with_a_block_is_not_reported_again() {
        let mut accounting = ShareAccounting::new(10, 1_200);

        acknowledgments(&mut accounting, 2, &[]);
        accounting.mark_batch_acknowledged();

        assert!(!accounting.close_partial_batch());
    }

    #[test]
    fn full_batch_reported_with_a_block_is_not_reported_again() {
        let mut accounting = ShareAccounting::new(2, 1_200);

        assert_eq!(acknowledgments(&mut accounting, 2, &[]), [(2, 2)]);
        accounting.mark_batch_acknowledged();

        assert!(accounting.should_acknowledge());
        assert!(!accounting.close_partial_batch());
        // the next share starts a fresh batch
        assert_eq!(acknowledgments(&mut accounting, 1, &[1]), [(1, 1)]);
    }

    #[test]
    fn batch_size_zero_is_only_acknowledged_by_closing() {
        let mut accounting = ShareAccounting::new(0, 1_200);
        assert!(!accounting.close_partial_batch(), "no share accepted yet");

        assert_eq!(
            acknowledgments(&mut accounting, 5, &[2, 5]),
            [(2, 2), (3, 3)]
        );
        assert!(!accounting.close_partial_batch(), "already closed");
    }

    #[test]
    fn rejected_shares_count_saturates() {
        let mut accounting = ShareAccounting::new(10, 1_200);

        accounting.rejected_shares.insert("a".to_string(), u32::MAX);
        accounting.rejected_shares.insert("b".to_string(), 1);

        assert_eq!(accounting.get_rejected_shares_count(), u32::MAX);
    }

    #[test]
    fn increment_rejected_shares_saturates() {
        let mut accounting = ShareAccounting::new(10, 1_200);

        accounting
            .rejected_shares
            .insert("err".to_string(), u32::MAX);
        accounting.increment_rejected_shares("err");

        assert_eq!(accounting.rejected_shares.get("err"), Some(&u32::MAX));
    }

    #[test]
    fn seen_shares_budget_is_a_hard_limit() {
        fn hash(i: u32) -> bitcoin::hashes::sha256d::Hash {
            let mut bytes = [0u8; 32];
            bytes[..4].copy_from_slice(&i.to_le_bytes());
            <bitcoin::hashes::sha256d::Hash as bitcoin::hashes::Hash>::from_slice(&bytes).unwrap()
        }

        let budget = 100;
        let mut accounting = ShareAccounting::new(10, budget);

        for i in 0..budget as u32 {
            assert!(!accounting.is_seen_shares_budget_exhausted());
            accounting.update_share_accounting(1.0, i, hash(i));
        }
        assert!(accounting.is_seen_shares_budget_exhausted());

        // every hash accepted within the budget stays resident: nothing is evicted, so no
        // duplicate can ever be re-admitted
        for i in 0..budget as u32 {
            assert!(accounting.is_share_seen(hash(i)));
        }

        // leaving the prev_hash frees nothing: its hashes are retained, and still count
        accounting.set_prev_hash([1; 32].into());
        accounting.set_prev_hash([2; 32].into());
        assert!(accounting.is_seen_shares_budget_exhausted());
        accounting.set_prev_hash([1; 32].into());
        assert!(accounting.is_share_seen(hash(0)));
    }

    #[test]
    fn seen_shares_survive_a_prev_hash_revisit_until_the_tip_is_forgotten() {
        fn hash(i: u32) -> bitcoin::hashes::sha256d::Hash {
            let mut bytes = [0u8; 32];
            bytes[..4].copy_from_slice(&i.to_le_bytes());
            <bitcoin::hashes::sha256d::Hash as bitcoin::hashes::Hash>::from_slice(&bytes).unwrap()
        }
        let tip = |i: u8| -> binary_sv2::U256Owned { [i; 32].into() };
        let past_tips = crate::PAST_PREV_HASHES as u8;

        let mut accounting = ShareAccounting::new(10, 1_200);
        // one hash per tip, hash i under tip i; tip 0 is then the least recently left
        for i in 0..=past_tips {
            accounting.set_prev_hash(tip(i));
            accounting.update_share_accounting(1.0, i as u32, hash(i as u32));
        }
        // each tip's hashes come back with it, and returning displaces no other tip
        for i in 0..=past_tips {
            accounting.set_prev_hash(tip(i));
            assert!(accounting.is_share_seen(hash(i as u32)));
            assert!(!accounting.is_share_seen(hash((i as u32 + 1) % (past_tips as u32 + 1))));
        }

        // one tip more than is retained: the least recently left one (tip 0) is forgotten, the
        // next one (tip 1) is not
        accounting.set_prev_hash(tip(past_tips + 1));
        accounting.set_prev_hash(tip(1));
        assert!(accounting.is_share_seen(hash(1)));
        accounting.set_prev_hash(tip(0));
        assert!(!accounting.is_share_seen(hash(0)));
    }

    #[test]
    fn debug_output_lists_at_most_sixteen_seen_shares() {
        fn hash(i: u32) -> bitcoin::hashes::sha256d::Hash {
            let mut bytes = [0u8; 32];
            bytes[..4].copy_from_slice(&i.to_le_bytes());
            <bitcoin::hashes::sha256d::Hash as bitcoin::hashes::Hash>::from_slice(&bytes).unwrap()
        }
        let tip = |i: u8| -> binary_sv2::U256Owned { [i; 32].into() };
        let listed = |rendered: &str| {
            (0..17)
                .filter(|i| rendered.contains(&format!("{:?}", hash(*i))))
                .count()
        };

        let mut accounting = ShareAccounting::new(10, 1_200);
        accounting.set_prev_hash(tip(1));
        for i in 0..16 {
            accounting.update_share_accounting(1.0, i, hash(i));
        }
        let rendered = format!("{accounting:?}");
        assert_eq!(listed(&rendered), 16);
        assert!(!rendered.contains("truncated"), "{rendered}");

        accounting.update_share_accounting(1.0, 16, hash(16));
        let rendered = format!("{accounting:?}");
        assert_eq!(listed(&rendered), 16);
        assert!(
            rendered.contains("…<truncated 1 items>], prev_hash: "),
            "{rendered}"
        );

        // the hashes kept for a prev_hash the channel left are listed the same way
        accounting.set_prev_hash(tip(2));
        let rendered = format!("{accounting:?}");
        assert_eq!(listed(&rendered), 16);
        assert!(
            rendered.contains("…<truncated 1 items>])], seen_shares_budget: "),
            "{rendered}"
        );

        // short fields are printed in full
        let mut accounting = ShareAccounting::new(10, 1_200);
        accounting.increment_rejected_shares("duplicate-share");
        accounting.set_prev_hash(tip(1));
        accounting.update_share_accounting(1.0, 0, hash(0));
        accounting.set_prev_hash(tip(2));
        accounting.update_share_accounting(1.0, 1, hash(1));
        assert_eq!(
            format!("{accounting:?}"),
            format!(
                "ShareAccounting {{ last_share_sequence_number: 1, shares_accepted: 2, \
                 rejected_shares: {{\"duplicate-share\": 1}}, share_work_sum: 2.0, \
                 last_batch_accepted: 2, last_batch_work_sum: 2.0, batch_acknowledged: false, \
                 share_batch_size: 10, seen_shares: [{:?}], prev_hash: Some({:?}), \
                 past_seen_shares: [({:?}, [{:?}])], seen_shares_budget: 1200, \
                 best_diff: 0.0, blocks_found: 0 }}",
                hash(1),
                tip(2),
                tip(1),
                hash(0),
            )
        );
    }
}
