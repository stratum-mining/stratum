//! Internal job storage and lifecycle management for server-side SV2 channels.
//!
//! ## Responsibilities
//!
//! - **Job Storage**: Manages collections of jobs indexed by job ID and template ID.
//! - **Job Activation**: Handles transitions between future, active, past, and stale jobs.
//! - **Template Mapping**: Tracks mappings from template IDs to job IDs for future jobs.
//! - **Lifecycle Management**: Ensures correct state transitions when activating jobs or updating
//!   chain tips.
//! - **Retired Extranonce Prefixes**: Holds on to extranonce prefixes that were rotated out of the
//!   channel while jobs created under them can still accept shares, so that their allocator slots
//!   are not handed to another channel too early.
use std::collections::{HashMap, VecDeque};

use super::MeasuredJob;
use crate::extranonce_manager::{prefix::RetiredExtranoncePrefixes, ExtranoncePrefix};

/// Maximum number of future jobs a server channel retains while waiting for their activation.
///
/// Template Distribution peers control how many future templates they send, so the number of
/// future jobs is peer-driven. Bounding it prevents a malicious or buggy peer from exhausting
/// server memory by streaming future templates while withholding `SetNewPrevHash`. On overflow,
/// the oldest future job is evicted.
pub(crate) const MAX_FUTURE_JOBS: usize = 16;

/// Maximum estimated retained memory, in bytes, for a server channel's future jobs.
///
/// Complements [`MAX_FUTURE_JOBS`] when a peer inflates variable-length fields (for example,
/// packing thousands of tiny coinbase outputs into a `B064K`). At 8 KiB per job slot
/// (`16 × 8 KiB = 128 KiB`), ordinary jobs (~1.5–4.5 KiB) retain all [`MAX_FUTURE_JOBS`]
/// entries; oversized jobs evict the oldest future jobs first while always keeping at least the
/// most recently received future job so a single max-size job can still be activated and mined
/// on.
pub(crate) const MAX_FUTURE_JOBS_BYTES: usize = MAX_FUTURE_JOBS * 8 * 1024;

/// Maximum number of past jobs a server channel retains under the current chain tip.
///
/// Past jobs serve late-share validation, so the cap must stay nonzero. On overflow the oldest is
/// evicted and a share against it is rejected as `InvalidJobId` — a bounded loss of creditable
/// work, the price of bounding memory against a hostile peer.
///
/// The cap is a retention *window* — `cap / job rate` — and the rate belongs to the deployment.
/// Measurement bounded the requirement at ~16 s (PR #2307), so 16 covers the fastest configurable
/// rate of one job per second. Operators who know their own interval `T` should set
/// `ceil(16 s / T)` and reclaim the memory, at ~4.5 kB per retained job per channel (PR #2290).
///
/// Channels accepting `SetCustomMiningJob` are the exception — each accepted job retires the
/// active one, so the rate is the client's. Size against the rate the pool permits, or keep 16.
///
/// Constructors take a `max_past_jobs` override, falling back here on `None`/`Some(0)`.
pub(crate) const MAX_PAST_JOBS: usize = 16;

/// Maximum estimated retained memory, in bytes, for a server channel's past jobs at the default
/// [`MAX_PAST_JOBS`] cap.
///
/// Complements [`MAX_PAST_JOBS`] against oversized peer jobs: each configured past-job slot
/// carries an 8 KiB budget (`max_past_jobs × 8 KiB`, or `128 KiB` at the default of 16), so
/// ordinary jobs retain the full `max_past_jobs` window while inflated jobs evict oldest-first
/// down to at least one retained past job. Because tip transitions move `past_jobs` plus the
/// single displaced `active_job` into `stale_jobs`, this also bounds stale-job memory to at
/// most the past-job bound plus one job.
pub(crate) const MAX_PAST_JOBS_BYTES: usize = MAX_PAST_JOBS * 8 * 1024;

/// Per-slot byte budget used to derive a store's past-job memory bound from `max_past_jobs`.
const PAST_JOB_BYTES_PER_SLOT: usize = MAX_PAST_JOBS_BYTES / MAX_PAST_JOBS;

/// Internal implementation for tracking mining job states in SV2 server channels.
///
/// Maintains collections for future, active, past, and stale jobs, and tracks template-to-job ID
/// mappings for the activation of future jobs that came from a template. A future job without a
/// template is reached by its job ID only.
///
/// Job IDs come from whichever factory built the job, the channel's own or its group channel's,
/// so an ID can repeat within one channel. A job installed under the ID of a stale job replaces
/// it: an ID names either a live job or a stale one, never both, and a late share for the
/// dropped namesake is validated against the live job, as the store cannot tell the two apart.
/// A job installed or retiring under the ID of a past job replaces that one likewise: share
/// validation resolves the active job first, so the namesake would never be reached.
#[derive(Debug)]
pub(crate) struct JobStore<T: MeasuredJob> {
    future_template_to_job_id: HashMap<u64, u32>,
    // Future job IDs ordered by receipt, oldest at the front and newest at the back.
    // Replaced IDs move to the back; overflow evicts from the front.
    future_job_order: VecDeque<u32>,
    // Future jobs are indexed with job_id (u32)
    future_jobs: HashMap<u32, T>,
    // Estimated retained memory, in bytes, of all entries currently in `future_jobs`.
    future_jobs_bytes: usize,
    active_job: Option<T>,
    // Past jobs are indexed with job_id (u32)
    past_jobs: HashMap<u32, T>,
    // Past job IDs ordered by retirement, oldest at the front and newest at the back.
    // Replaced IDs move to the back; overflow evicts from the front.
    past_job_order: VecDeque<u32>,
    // Estimated retained memory, in bytes, of all entries currently in `past_jobs`.
    past_jobs_bytes: usize,
    // Stale jobs are indexed with job_id (u32)
    stale_jobs: HashMap<u32, T>,
    // Extranonce prefixes rotated out of the channel that are still referenced by at least one job
    // that can accept shares, so that their allocator slots stay reserved.
    retired_extranonce_prefixes: RetiredExtranoncePrefixes,
    // Cap on `past_jobs` under the current chain tip. Nonzero by construction: channel
    // constructors resolve `None`/`Some(0)` to `MAX_PAST_JOBS` before reaching here.
    max_past_jobs: usize,
    // Byte cap on `past_jobs` derived from `max_past_jobs * PAST_JOB_BYTES_PER_SLOT`.
    max_past_jobs_bytes: usize,
}

impl<T: MeasuredJob> JobStore<T> {
    /// Creates a new empty job store retaining at most `max_past_jobs` past jobs under the
    /// current chain tip.
    pub fn new(max_past_jobs: usize) -> Self {
        // channel constructors resolve `None`/`Some(0)` to `MAX_PAST_JOBS`, so a zero cap cannot
        // arrive here; it would evict the just-retired job immediately and reject the most common
        // late share as `InvalidJobId`
        debug_assert!(max_past_jobs > 0, "max_past_jobs must be nonzero");
        Self {
            future_template_to_job_id: HashMap::new(),
            future_job_order: VecDeque::new(),
            future_jobs: HashMap::new(),
            future_jobs_bytes: 0,
            active_job: None,
            past_jobs: HashMap::new(),
            past_job_order: VecDeque::new(),
            past_jobs_bytes: 0,
            stale_jobs: HashMap::new(),
            retired_extranonce_prefixes: RetiredExtranoncePrefixes::default(),
            max_past_jobs,
            max_past_jobs_bytes: max_past_jobs.saturating_mul(PAST_JOB_BYTES_PER_SLOT),
        }
    }
}

impl<T: MeasuredJob> Default for JobStore<T> {
    fn default() -> Self {
        Self::new(MAX_PAST_JOBS)
    }
}

impl<T: MeasuredJob> JobStore<T> {
    /// Adds a future job, mapped from `template_id` when it came from a template.
    ///
    /// If the template ID was already mapped to a future job, that job is dropped, since it could
    /// never be activated again (template activation resolves jobs through this mapping). A
    /// future job stored under the new job's ID is dropped too, along with its template mapping,
    /// if any.
    ///
    /// At most `MAX_FUTURE_JOBS` future jobs and `MAX_FUTURE_JOBS_BYTES` of estimated memory are
    /// kept: storing a new one beyond either limit evicts the oldest, while always keeping at
    /// least the newest job so a single max-size job can still be activated.
    ///
    /// Returns the new job's ID.
    pub fn add_future_job(&mut self, template_id: Option<u64>, new_job: T) -> u32 {
        let mut dropped_job = false;

        let new_job_id = new_job.get_job_id();
        let new_job_bytes = new_job.memory_bytes();
        if let Some(template_id) = template_id {
            if let Some(old_job_id) = self
                .future_template_to_job_id
                .insert(template_id, new_job_id)
            {
                if let Some(removed) = self.future_jobs.remove(&old_job_id) {
                    self.future_jobs_bytes = self
                        .future_jobs_bytes
                        .saturating_sub(removed.memory_bytes());
                }
                dropped_job = true;
            }
        }
        // a job stored under the same job ID is replaced as well; its template, if any, could
        // only resolve to the new job now, so it leaves the mapping
        if let Some(replaced) = self.future_jobs.insert(new_job_id, new_job) {
            self.future_jobs_bytes = self
                .future_jobs_bytes
                .saturating_sub(replaced.memory_bytes());
            self.future_template_to_job_id
                .retain(|id, job_id| Some(*id) == template_id || *job_id != new_job_id);
            dropped_job = true;
        }
        self.future_jobs_bytes = self.future_jobs_bytes.saturating_add(new_job_bytes);

        // dropped jobs leave the eviction order; a replaced job ID moves to its back
        self.future_job_order
            .retain(|id| *id != new_job_id && self.future_jobs.contains_key(id));
        self.future_job_order.push_back(new_job_id);

        while self.future_jobs.len() > 1
            && (self.future_jobs.len() > MAX_FUTURE_JOBS
                || self.future_jobs_bytes > MAX_FUTURE_JOBS_BYTES)
        {
            let Some(evicted_job_id) = self.future_job_order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.future_jobs.remove(&evicted_job_id) {
                self.future_jobs_bytes = self
                    .future_jobs_bytes
                    .saturating_sub(evicted.memory_bytes());
                self.future_template_to_job_id
                    .retain(|_, job_id| *job_id != evicted_job_id);
                dropped_job = true;
            }
        }

        // a dropped job (replaced template ID, replaced job ID or evicted-oldest) may have been
        // the last one holding a retired extranonce prefix alive; release such slots now rather
        // than at the next chain transition, which a peer can withhold
        if dropped_job {
            self.prune_retired_extranonce_prefixes();
        }

        debug_assert_eq!(self.future_job_order.len(), self.future_jobs.len());
        debug_assert_eq!(
            self.future_jobs_bytes,
            self.future_jobs
                .values()
                .map(MeasuredJob::memory_bytes)
                .sum::<usize>()
        );

        new_job_id
    }

    /// Moves a displaced job into past jobs, evicting the oldest past jobs beyond this store's
    /// `max_past_jobs` or `max_past_jobs_bytes` while keeping at least the newly retired job.
    /// A share against an evicted job is rejected as `InvalidJobId` even though it would
    /// otherwise have been accepted and credited: a bounded loss of creditable work, the price of
    /// bounding memory under a hostile upstream.
    ///
    /// Returns every evicted job's ID so callers can drop metadata they key by job ID.
    fn retire_to_past(&mut self, job: T) -> Vec<u32> {
        let job_id = job.get_job_id();
        let job_bytes = job.memory_bytes();
        let replaced = if let Some(old_job) = self.past_jobs.insert(job_id, job) {
            self.past_jobs_bytes = self.past_jobs_bytes.saturating_sub(old_job.memory_bytes());
            true
        } else {
            false
        };
        self.past_jobs_bytes = self.past_jobs_bytes.saturating_add(job_bytes);

        // a replaced job_id moves to the back of the eviction order
        self.past_job_order.retain(|id| *id != job_id);
        self.past_job_order.push_back(job_id);

        let mut evicted_job_ids = Vec::new();
        while self.past_jobs.len() > 1
            && (self.past_jobs.len() > self.max_past_jobs
                || self.past_jobs_bytes > self.max_past_jobs_bytes)
        {
            let Some(evicted_job_id) = self.past_job_order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.past_jobs.remove(&evicted_job_id) {
                self.past_jobs_bytes = self.past_jobs_bytes.saturating_sub(evicted.memory_bytes());
                evicted_job_ids.push(evicted_job_id);
            }
        }

        if replaced || !evicted_job_ids.is_empty() {
            // an evicted or replaced job may have been the last one holding a retired extranonce
            // prefix alive; release such slots now rather than at the next chain transition,
            // which a peer can withhold
            self.prune_retired_extranonce_prefixes();
        }

        debug_assert_eq!(self.past_job_order.len(), self.past_jobs.len());
        debug_assert_eq!(
            self.past_jobs_bytes,
            self.past_jobs
                .values()
                .map(MeasuredJob::memory_bytes)
                .sum::<usize>()
        );

        evicted_job_ids
    }

    /// Moves the active job (if any) into past jobs without the `max_past_jobs` cap and without
    /// pruning retired extranonce prefixes.
    ///
    /// Only for tip transitions, where past jobs immediately drain into stale jobs: `stale_jobs`
    /// stays bounded at `max_past_jobs + 1`, no job is dropped from the stale set (which would
    /// misclassify its late shares as `InvalidJobId` instead of `Stale`), and no prune runs
    /// while an in-flight future job is outside every collection (which would release its
    /// retired extranonce prefix while the job goes on to accept shares under it).
    fn retire_active_to_past_uncapped(&mut self) {
        if let Some(active_job) = self.active_job.take() {
            let job_id = active_job.get_job_id();
            let job_bytes = active_job.memory_bytes();
            if let Some(old_job) = self.past_jobs.insert(job_id, active_job) {
                self.past_jobs_bytes = self.past_jobs_bytes.saturating_sub(old_job.memory_bytes());
            }
            self.past_jobs_bytes = self.past_jobs_bytes.saturating_add(job_bytes);

            // a replaced job_id moves to the back of the eviction order
            self.past_job_order.retain(|id| *id != job_id);
            self.past_job_order.push_back(job_id);
        }
    }

    /// Adds an active job, moving the previous active job (if any) to past jobs.
    ///
    /// At most `max_past_jobs` past jobs and `max_past_jobs_bytes` of estimated memory are kept:
    /// retiring one beyond either limit evicts the oldest (giving up shares that would still have
    /// been creditable), and every evicted ID is returned so callers can drop metadata they key
    /// by job ID (e.g. the per-job target mapping of standard and extended channels).
    pub fn add_active_job(&mut self, job: T) -> Vec<u32> {
        let job_id = job.get_job_id();
        // an ID names one job: a stale or past namesake is dropped, as share validation
        // resolves the active job first and would never reach it
        self.stale_jobs.remove(&job_id);
        // the new job is installed before the displaced one is retired: retirement may prune
        // retired extranonce prefixes, and the new job is a live user of its bytes
        let evicted_job_ids = match self.active_job.replace(job) {
            Some(displaced_job) => self.retire_to_past(displaced_job),
            None => Vec::new(),
        };
        // the displaced job may itself carry the new job's ID, so the past namesake is dropped
        // only now; it may have been the last one holding a retired extranonce prefix alive
        if let Some(removed) = self.past_jobs.remove(&job_id) {
            self.past_jobs_bytes = self.past_jobs_bytes.saturating_sub(removed.memory_bytes());
            self.past_job_order.retain(|id| *id != job_id);
            self.prune_retired_extranonce_prefixes();
        }
        evicted_job_ids
    }

    /// Replaces the active job, dropping the previous active job (if any).
    ///
    /// For channels that never validate shares (group channels), where retaining the replaced
    /// job would be pure memory growth under peer-controlled message streams.
    pub fn replace_active_job(&mut self, job: T) {
        self.active_job = Some(job);
    }

    /// Activates the future job `job_id` under the header timestamp `prev_hash_ntime_start`,
    /// dropping the previously active job (if any) instead of keeping it as stale.
    /// Returns `true` if successful, `false` if there is no such future job.
    ///
    /// For channels that never validate shares (group channels), which keep no past or stale
    /// job history. A failed activation leaves channel state untouched.
    pub fn activate_future_job_replacing_active(
        &mut self,
        job_id: u32,
        prev_hash_ntime_start: u32,
    ) -> bool {
        let activated = self.activate_future_job(job_id, prev_hash_ntime_start);
        if activated {
            // group channels keep no job history: the job displaced by this activation went
            // stale above and is dropped here
            self.stale_jobs.clear();
        }
        activated
    }

    /// Activates the future job `job_id` under the header timestamp `prev_hash_ntime_start`.
    /// Returns `true` if successful, `false` if there is no such future job.
    ///
    /// A job that came from a template is resolved by the caller through
    /// [`Self::get_future_job_id_from_template_id`]; every other future job is only reachable by
    /// its job ID. All other future jobs are dropped, since their activation can no longer be
    /// referenced by a `SetNewPrevHash` after this one.
    pub fn activate_future_job(&mut self, job_id: u32, prev_hash_ntime_start: u32) -> bool {
        let Some(mut future_job) = self.future_jobs.remove(&job_id) else {
            return false;
        };

        // Move currently active job to past jobs (so it can be marked as stale). The
        // retirement is uncapped: past jobs drain into stale jobs below, so the displaced job
        // must not push another one out of the stale set, and no prune may run while the
        // in-flight future job is outside every collection.
        self.retire_active_to_past_uncapped();

        // Activate the future job
        future_job.activate(prev_hash_ntime_start);
        let activated_job_id = future_job.get_job_id();
        self.active_job = Some(future_job);
        self.future_jobs.clear();
        self.future_template_to_job_id.clear();
        self.future_job_order.clear();
        self.future_jobs_bytes = 0;

        self.mark_past_jobs_as_stale();
        // the activated job may reuse the ID of a job that just went stale; an ID names either
        // a live job or a stale one, never both
        self.stale_jobs.remove(&activated_job_id);

        true
    }

    /// Moves the active job (if any) into past jobs, without the `max_past_jobs` cap.
    ///
    /// Only for tip transitions, right before [`Self::mark_past_jobs_as_stale`] drains past
    /// jobs into stale jobs: the displaced job must go stale with the rest, not push another
    /// job out of the stale set.
    pub fn deactivate_job(&mut self) {
        self.retire_active_to_past_uncapped();
    }

    /// Drops the active job (if any) without retaining it.
    ///
    /// For channels that never validate shares against stored jobs (group channels), routing
    /// the job through the past → stale rotation would only retain state that can never be
    /// referenced again.
    pub fn clear_active_job(&mut self) {
        self.active_job = None;
    }

    /// Marks all past jobs as stale so shares can be rejected with the proper error code.
    pub fn mark_past_jobs_as_stale(&mut self) {
        // Transfer past jobs to stale jobs collection and reset past jobs to empty
        self.stale_jobs = std::mem::take(&mut self.past_jobs);
        self.past_job_order.clear();
        self.past_jobs_bytes = 0;
        // jobs that just went stale can no longer accept shares, so any retired extranonce prefix
        // they were the last reference to is now releasable
        self.prune_retired_extranonce_prefixes();
    }

    /// Retains a rotated-out prefix or an upstream-update snapshot while a live job uses its
    /// bytes. Snapshots can share an allocation with the channel's current prefix; its slot is
    /// released only after the last allocation owner drops. See
    /// [`RetiredExtranoncePrefixes`].
    pub fn retire_extranonce_prefix(&mut self, extranonce_prefix: ExtranoncePrefix) {
        self.retired_extranonce_prefixes.retire(
            extranonce_prefix,
            self.future_jobs
                .values()
                .chain(self.active_job.iter())
                .chain(self.past_jobs.values())
                .map(|job| job.get_extranonce_prefix()),
        );
    }

    /// Drops every retired extranonce prefix that no future, active or past job still references.
    /// Dropping the last owner of an allocation releases its slot back to its allocator.
    /// Stale jobs are not live: shares against them are rejected, so they retain no allocation.
    fn prune_retired_extranonce_prefixes(&mut self) {
        self.retired_extranonce_prefixes.prune(
            self.future_jobs
                .values()
                .chain(self.active_job.iter())
                .chain(self.past_jobs.values())
                .map(|job| job.get_extranonce_prefix()),
        );
    }

    /// Returns the job ID for a future job from a template ID, if any.
    pub fn get_future_job_id_from_template_id(&self, template_id: u64) -> Option<u32> {
        self.future_template_to_job_id.get(&template_id).cloned()
    }

    /// Returns a reference to the currently active job, if any.
    pub fn get_active_job(&self) -> Option<&T> {
        self.active_job.as_ref()
    }

    /// Returns true if there are any future jobs, false otherwise.
    pub fn has_future_jobs(&self) -> bool {
        !self.future_jobs.is_empty()
    }

    /// Returns a reference to a future job from its job ID, if any.
    pub fn get_future_job(&self, job_id: u32) -> Option<&T> {
        self.future_jobs.get(&job_id)
    }

    /// Returns a reference to a past job from its job ID, if any.
    pub fn get_past_job(&self, job_id: u32) -> Option<&T> {
        self.past_jobs.get(&job_id)
    }

    /// Returns a reference to a stale job from its job ID, if any.
    pub fn get_stale_job(&self, job_id: u32) -> Option<&T> {
        self.stale_jobs.get(&job_id)
    }

    #[cfg(test)]
    pub(crate) fn future_jobs_len(&self) -> usize {
        self.future_jobs.len()
    }

    #[cfg(test)]
    pub(crate) fn future_jobs_bytes(&self) -> usize {
        self.future_jobs_bytes
    }

    #[cfg(test)]
    pub(crate) fn past_jobs_len(&self) -> usize {
        self.past_jobs.len()
    }

    #[cfg(test)]
    pub(crate) fn past_jobs_bytes(&self) -> usize {
        self.past_jobs_bytes
    }

    #[cfg(test)]
    pub(crate) fn stale_jobs_len(&self) -> usize {
        self.stale_jobs.len()
    }
}

#[cfg(test)]
mod tests {
    use super::super::Job;
    use super::*;
    use crate::extranonce_manager::ExtranonceAllocator;

    struct DummyJob {
        job_id: u32,
    }

    impl Job for DummyJob {
        fn get_job_id(&self) -> u32 {
            self.job_id
        }

        fn get_extranonce_prefix(&self) -> &[u8] {
            &[]
        }

        fn activate(&mut self, _prev_hash_ntime_start: u32) {}
    }

    impl MeasuredJob for DummyJob {
        fn memory_bytes(&self) -> usize {
            core::mem::size_of::<Self>()
        }
    }

    #[test]
    fn future_jobs_are_bounded() {
        let mut store = JobStore::new(MAX_PAST_JOBS);

        let flood_size = 10_000u64;
        for template_id in 0..flood_size {
            store.add_future_job(
                Some(template_id),
                DummyJob {
                    job_id: template_id as u32,
                },
            );
        }

        // only the newest MAX_FUTURE_JOBS survive; the oldest were evicted
        for template_id in 0..flood_size - MAX_FUTURE_JOBS as u64 {
            assert!(store
                .get_future_job_id_from_template_id(template_id)
                .is_none());
            assert!(store.get_future_job(template_id as u32).is_none());
        }
        for template_id in flood_size - MAX_FUTURE_JOBS as u64..flood_size {
            assert!(store
                .get_future_job_id_from_template_id(template_id)
                .is_some());
            assert!(store.get_future_job(template_id as u32).is_some());
        }
    }

    #[test]
    fn past_jobs_respect_a_custom_cap() {
        // a store built with a cap below the default must evict against that cap, not the default
        let custom_cap = 2;
        assert!(custom_cap < MAX_PAST_JOBS);
        let mut store = JobStore::new(custom_cap);

        for job_id in 0..10u32 {
            let evicted_job_ids = store.add_active_job(DummyJob { job_id });
            if job_id as usize > custom_cap {
                assert_eq!(evicted_job_ids, vec![job_id - custom_cap as u32 - 1]);
            } else {
                assert!(evicted_job_ids.is_empty());
            }
        }

        assert_eq!(store.past_jobs.len(), custom_cap);
        assert_eq!(store.past_job_order.len(), custom_cap);
        // job 9 is active; only the two most recently retired survive
        assert!(store.get_past_job(8).is_some());
        assert!(store.get_past_job(7).is_some());
        for job_id in 0..7u32 {
            assert!(store.get_past_job(job_id).is_none());
        }
    }

    #[test]
    fn default_job_store_uses_the_default_cap() {
        let store: JobStore<DummyJob> = JobStore::default();
        assert_eq!(store.max_past_jobs, MAX_PAST_JOBS);
    }

    #[test]
    fn past_jobs_are_bounded() {
        let mut store = JobStore::new(MAX_PAST_JOBS);

        let flood_size = 10_000u32;
        for job_id in 0..flood_size {
            let evicted_job_ids = store.add_active_job(DummyJob { job_id });
            // the first eviction happens once MAX_PAST_JOBS past jobs already exist; from
            // then on each retirement evicts the oldest and reports its ID
            if job_id as usize > MAX_PAST_JOBS {
                assert_eq!(evicted_job_ids, vec![job_id - MAX_PAST_JOBS as u32 - 1]);
            } else {
                assert!(evicted_job_ids.is_empty());
            }
        }

        // the last job is active; of the retired ones, only the newest MAX_PAST_JOBS survive
        for job_id in 0..flood_size - 1 - MAX_PAST_JOBS as u32 {
            assert!(store.get_past_job(job_id).is_none());
        }
        for job_id in flood_size - 1 - MAX_PAST_JOBS as u32..flood_size - 1 {
            assert!(store.get_past_job(job_id).is_some());
        }
        assert_eq!(
            store.get_active_job().map(|job| job.get_job_id()),
            Some(flood_size - 1)
        );
    }

    struct PrefixedJob {
        job_id: u32,
        prefix: Vec<u8>,
    }

    impl Job for PrefixedJob {
        fn get_job_id(&self) -> u32 {
            self.job_id
        }

        fn get_extranonce_prefix(&self) -> &[u8] {
            &self.prefix
        }

        fn activate(&mut self, _prev_hash_ntime_start: u32) {}
    }

    impl MeasuredJob for PrefixedJob {
        fn memory_bytes(&self) -> usize {
            core::mem::size_of::<Self>() + self.prefix.capacity()
        }
    }

    #[test]
    fn tip_transition_moves_displaced_and_all_past_jobs_to_stale() {
        let mut store = JobStore::new(MAX_PAST_JOBS);

        // fill past jobs to the cap, plus an active job
        for job_id in 0..=MAX_PAST_JOBS as u32 {
            store.add_active_job(DummyJob { job_id });
        }

        let future_job_id = 100;
        store.add_future_job(
            Some(1),
            DummyJob {
                job_id: future_job_id,
            },
        );
        assert!(store.activate_future_job(future_job_id, 0));

        // the displaced active job and every past job must land in the stale set: dropping
        // any of them would misclassify its late shares as InvalidJobId instead of Stale
        for job_id in 0..=MAX_PAST_JOBS as u32 {
            assert!(store.get_stale_job(job_id).is_some());
        }
        assert_eq!(store.stale_jobs.len(), MAX_PAST_JOBS + 1);
        assert!(store.past_jobs.is_empty());
        assert_eq!(
            store.get_active_job().map(|job| job.get_job_id()),
            Some(future_job_id)
        );
    }

    #[test]
    fn activation_keeps_retired_prefix_of_activated_job() {
        let mut store = JobStore::new(MAX_PAST_JOBS);
        // the allocator outlives the test, so the retired prefix keeps holding its slot
        let mut allocator = ExtranonceAllocator::new(vec![], 1, 2, 0, [0; 16]).unwrap();
        let old_prefix = allocator.allocate_extended(0).unwrap();

        // a future job created under the old prefix, which is then rotated out
        store.add_future_job(
            Some(1),
            PrefixedJob {
                job_id: 100,
                prefix: old_prefix.as_bytes().to_vec(),
            },
        );
        store.retire_extranonce_prefix(old_prefix.into());
        assert_eq!(store.retired_extranonce_prefixes.len(), 1);

        // fill past jobs to the cap with jobs under the new prefix, so that a capped
        // retirement during activation would evict (and prune) mid-flight
        for job_id in 0..=MAX_PAST_JOBS as u32 {
            store.add_active_job(PrefixedJob {
                job_id,
                prefix: vec![2u8],
            });
        }

        assert!(store.activate_future_job(100, 0));

        // the activated job is the only remaining reference to the retired prefix; its slot
        // must stay reserved while the job keeps accepting shares under those bytes
        assert_eq!(store.retired_extranonce_prefixes.len(), 1);
    }

    #[test]
    fn dropped_jobs_release_retired_extranonce_prefixes() {
        let mut store = JobStore::new(MAX_PAST_JOBS);
        // the allocator outlives the test, so the retired prefix keeps holding its slot
        let mut allocator = ExtranonceAllocator::new(vec![], 1, 2, 0, [0; 16]).unwrap();
        let old_prefix = allocator.allocate_extended(0).unwrap();

        // a future job created under the old prefix keeps the retired prefix alive
        store.add_future_job(
            Some(1),
            PrefixedJob {
                job_id: 1,
                prefix: old_prefix.as_bytes().to_vec(),
            },
        );
        store.retire_extranonce_prefix(old_prefix.into());
        assert_eq!(store.retired_extranonce_prefixes.len(), 1);

        // replacing the future job under the same template ID drops the last job referencing
        // the retired prefix, so its slot must be released without waiting for a chain
        // transition
        store.add_future_job(
            Some(1),
            PrefixedJob {
                job_id: 2,
                prefix: vec![2u8],
            },
        );
        assert!(store.retired_extranonce_prefixes.is_empty());
    }

    #[test]
    fn reused_template_id_evicts_superseded_future_job() {
        let mut store = JobStore::new(MAX_PAST_JOBS);

        let old_job_id = store.add_future_job(Some(1), DummyJob { job_id: 10 });
        let new_job_id = store.add_future_job(Some(1), DummyJob { job_id: 11 });

        // the superseded job could never be activated again, so it must not be retained
        assert!(store.get_future_job(old_job_id).is_none());
        assert!(store.get_future_job(new_job_id).is_some());
        assert_eq!(
            store.get_future_job_id_from_template_id(1),
            Some(new_job_id)
        );
    }

    #[test]
    fn reused_job_id_releases_retired_extranonce_prefixes() {
        let mut store = JobStore::new(MAX_PAST_JOBS);
        // the allocator outlives the test, so the retired prefix keeps holding its slot
        let mut allocator = ExtranonceAllocator::new(vec![], 1, 2, 0, [0; 16]).unwrap();
        let old_prefix = allocator.allocate_extended(0).unwrap();

        store.add_future_job(
            Some(1),
            PrefixedJob {
                job_id: 1,
                prefix: old_prefix.as_bytes().to_vec(),
            },
        );
        store.retire_extranonce_prefix(old_prefix.into());
        assert_eq!(store.retired_extranonce_prefixes.len(), 1);

        // a job for another template under the same job ID replaces the last job referencing
        // the retired prefix, so its slot must be released right away
        store.add_future_job(
            Some(2),
            PrefixedJob {
                job_id: 1,
                prefix: vec![2u8],
            },
        );
        assert!(store.retired_extranonce_prefixes.is_empty());
        assert!(store.get_future_job_id_from_template_id(1).is_none());
        assert_eq!(store.get_future_job_id_from_template_id(2), Some(1));
    }

    #[test]
    fn reused_job_id_keeps_eviction_on_the_surviving_templates() {
        let mut store = JobStore::new(MAX_PAST_JOBS);

        store.add_future_job(Some(1), DummyJob { job_id: 1 });
        store.add_future_job(Some(2), DummyJob { job_id: 2 });
        // template 3 takes over job ID 1 from template 1
        store.add_future_job(Some(3), DummyJob { job_id: 1 });

        // fill the store up to the cap, then push one more template in
        for template_id in 4..=MAX_FUTURE_JOBS as u64 + 2 {
            store.add_future_job(
                Some(template_id),
                DummyJob {
                    job_id: template_id as u32 + 100,
                },
            );
        }

        // template 2 is now the oldest and gets evicted; the job owned by template 3 survives
        // and the cap still holds
        assert!(store.get_future_job_id_from_template_id(2).is_none());
        assert!(store.get_future_job(2).is_none());
        assert_eq!(store.get_future_job_id_from_template_id(3), Some(1));
        assert!(store.get_future_job(1).is_some());
        assert_eq!(store.future_jobs.len(), MAX_FUTURE_JOBS);
        assert_eq!(store.future_job_order.len(), MAX_FUTURE_JOBS);
    }

    #[test]
    fn a_future_job_without_a_template_is_reached_by_job_id_only() {
        let mut store = JobStore::new(MAX_PAST_JOBS);

        store.add_future_job(Some(1), DummyJob { job_id: 1 });
        store.add_future_job(None, DummyJob { job_id: 2 });
        assert!(store.get_future_job(2).is_some());
        assert_eq!(store.get_future_job_id_from_template_id(1), Some(1));

        // activating a job by ID drops every other future job, mapped or not
        assert!(store.activate_future_job(2, 0));
        assert_eq!(store.get_active_job().map(|job| job.get_job_id()), Some(2));
        assert!(store.get_future_job(1).is_none());
        assert!(store.get_future_job_id_from_template_id(1).is_none());
        assert!(!store.activate_future_job(1, 0));

        // a job without a template evicts and is evicted like any other; the one that replaces
        // it under its ID drops it from the eviction order as well
        store.add_future_job(None, DummyJob { job_id: 3 });
        store.add_future_job(Some(4), DummyJob { job_id: 3 });
        for job_id in 10..10 + MAX_FUTURE_JOBS as u32 {
            store.add_future_job(None, DummyJob { job_id });
        }
        assert!(store.get_future_job(3).is_none());
        assert!(store.get_future_job_id_from_template_id(4).is_none());
        assert_eq!(store.future_jobs.len(), MAX_FUTURE_JOBS);
        assert_eq!(store.future_job_order.len(), MAX_FUTURE_JOBS);
    }

    #[test]
    fn dead_allocation_tokens_are_not_retained() {
        // A retired prefix whose allocator is gone reserves nothing, so retaining it would only
        // let byte-identical rotations (fresh allocators minting the same bytes) grow the retired
        // set once per update while one matching job stays alive.
        let prefix = vec![0u8];
        let mut store = JobStore::new(MAX_PAST_JOBS);
        store.add_active_job(PrefixedJob {
            job_id: 1,
            prefix: prefix.clone(),
        });

        for _ in 0..10_000 {
            // a single slot, so that local_index is always 0
            let mut allocator = ExtranonceAllocator::new(vec![], 1, 1, 0, [0; 16]).unwrap();
            let allocated = allocator.allocate_extended(0).unwrap();
            assert_eq!(allocated.as_bytes(), prefix.as_slice());
            // the token still holds its slot when retired; its allocator goes away right after
            store.retire_extranonce_prefix(allocated.into());
        }
        // at most the last token survives: every earlier one was dead by the next retirement
        assert_eq!(store.retired_extranonce_prefixes.len(), 1);

        // a token whose allocator is already gone when it is retired is never kept, and neither
        // is a wire-sourced prefix (which never held a slot)
        let allocated = ExtranonceAllocator::new(vec![], 1, 2, 0, [0; 16])
            .unwrap()
            .allocate_extended(0)
            .unwrap();
        store.retire_extranonce_prefix(allocated.into());
        assert!(store.retired_extranonce_prefixes.is_empty());
        store.retire_extranonce_prefix(ExtranoncePrefix::from_wire(prefix).unwrap());
        assert!(store.retired_extranonce_prefixes.is_empty());
    }

    #[test]
    fn a_job_installed_under_a_stale_id_replaces_the_stale_job() {
        // job IDs come from whichever factory built the job, so a job can arrive under the ID of
        // a job that went stale on the last tip transition, whether installed directly or
        // activated from the future set; the stale namesake is dropped either way
        let mut store = JobStore::new(MAX_PAST_JOBS);
        store.add_active_job(DummyJob { job_id: 1 });
        store.deactivate_job();
        store.mark_past_jobs_as_stale();
        assert!(store.get_stale_job(1).is_some());

        store.add_active_job(DummyJob { job_id: 1 });
        assert_eq!(store.get_active_job().unwrap().get_job_id(), 1);
        assert!(store.get_stale_job(1).is_none());

        // the displaced job goes stale under the very ID the activated job carries
        store.add_future_job(Some(7), DummyJob { job_id: 1 });
        assert!(store.activate_future_job(1, 0));
        assert_eq!(store.get_active_job().unwrap().get_job_id(), 1);
        assert!(store.get_stale_job(1).is_none());
        assert!(store.stale_jobs.is_empty());
    }

    #[test]
    fn a_job_retiring_under_a_past_id_replaces_the_past_job() {
        // the eviction order must not hold an ID twice, or the cap would evict the newer job
        // early and later pop an ID that no longer maps to anything
        let mut store = JobStore::new(2);
        store.add_active_job(DummyJob { job_id: 1 });
        store.add_active_job(DummyJob { job_id: 2 });
        store.add_active_job(DummyJob { job_id: 1 });

        // past: {1, 2}, active: 1; retiring it again overwrites past job 1
        assert!(store.add_active_job(DummyJob { job_id: 3 }).is_empty());
        assert_eq!(store.past_job_order, VecDeque::from(vec![2, 1]));
        assert_eq!(store.past_jobs.len(), 2);

        // the cap evicts 2, the oldest, rather than the re-retired 1
        assert_eq!(store.add_active_job(DummyJob { job_id: 4 }), vec![2]);
        assert!(store.get_past_job(1).is_some());
        assert!(store.get_past_job(3).is_some());
    }

    #[test]
    fn install_keeps_retired_prefix_of_the_installed_job() {
        // add_active_job may evict a past job and prune retired prefixes; the job being
        // installed is a live user of its prefix bytes, so it must be in place when that prune
        // runs, or a retired prefix sharing those bytes (an allocator recreated over the same
        // extranonce space) would be released while the job goes on to accept shares under them
        let mut store = JobStore::new(1);
        // the allocator outlives the test, so the retired prefix keeps holding its slot
        let mut allocator = ExtranonceAllocator::new(vec![], 1, 2, 0, [0; 16]).unwrap();
        let old_prefix = allocator.allocate_extended(0).unwrap();
        let old_prefix_bytes = old_prefix.as_bytes().to_vec();

        // job 1 under the old prefix, which is then rotated out; job 2 under another prefix
        // pushes job 1 into past jobs
        store.add_active_job(PrefixedJob {
            job_id: 1,
            prefix: old_prefix_bytes.clone(),
        });
        store.retire_extranonce_prefix(old_prefix.into());
        store.add_active_job(PrefixedJob {
            job_id: 2,
            prefix: vec![2u8],
        });
        assert_eq!(store.retired_extranonce_prefixes.len(), 1);

        // installing job 3 under the old prefix's bytes evicts job 1, the last past job under
        // them; job 3 itself keeps the retired prefix alive
        assert_eq!(
            store.add_active_job(PrefixedJob {
                job_id: 3,
                prefix: old_prefix_bytes,
            }),
            vec![1]
        );
        assert_eq!(store.retired_extranonce_prefixes.len(), 1);
    }

    #[test]
    fn a_job_installed_under_a_past_id_replaces_the_past_job() {
        // share validation resolves the active job first, so a past job sharing the new active
        // job's ID would be unreachable while still occupying a max_past_jobs slot
        let mut store = JobStore::new(3);
        store.add_active_job(DummyJob { job_id: 2 });
        store.add_active_job(DummyJob { job_id: 1 });
        store.add_active_job(DummyJob { job_id: 3 });
        assert!(store.get_past_job(1).is_some());

        // past: {2, 1}, active: 3; installing job 1 again drops the past namesake, and the
        // retiring job 3 fits the cap, so nothing is evicted
        assert!(store.add_active_job(DummyJob { job_id: 1 }).is_empty());
        assert!(store.get_past_job(1).is_none());
        assert_eq!(store.get_active_job().unwrap().get_job_id(), 1);
        assert_eq!(store.past_job_order, VecDeque::from(vec![2, 3]));
        assert_eq!(store.past_jobs.len(), 2);
    }

    struct SizedJob {
        job_id: u32,
        prefix: Vec<u8>,
        bytes: usize,
    }

    impl Job for SizedJob {
        fn get_job_id(&self) -> u32 {
            self.job_id
        }

        fn get_extranonce_prefix(&self) -> &[u8] {
            &self.prefix
        }

        fn activate(&mut self, _prev_hash_ntime_start: u32) {}
    }

    impl MeasuredJob for SizedJob {
        fn memory_bytes(&self) -> usize {
            self.bytes
        }
    }

    #[test]
    fn future_jobs_are_bounded_by_memory() {
        let mut store = JobStore::new(MAX_PAST_JOBS);
        let mut allocator = ExtranonceAllocator::new(vec![], 1, 2, 0, [0; 16]).unwrap();
        let old_prefix = allocator.allocate_extended(0).unwrap();
        let old_prefix_bytes = old_prefix.as_bytes().to_vec();

        // Store 4 small jobs under a retired prefix (well within count & byte caps).
        for i in 0..4u32 {
            store.add_future_job(
                Some(i as u64),
                SizedJob {
                    job_id: i,
                    prefix: old_prefix_bytes.clone(),
                    bytes: 4 * 1024,
                },
            );
        }
        store.retire_extranonce_prefix(old_prefix.into());
        assert_eq!(store.retired_extranonce_prefixes.len(), 1);
        assert_eq!(store.future_jobs.len(), 4);

        // One oversized job (> MAX_FUTURE_JOBS_BYTES) evicts all 4 older jobs, clears their
        // template mappings, releases their retired prefix, and stays retained itself so it can
        // still be activated.
        let oversized_bytes = MAX_FUTURE_JOBS_BYTES * 4;
        store.add_future_job(
            Some(100),
            SizedJob {
                job_id: 100,
                prefix: vec![9u8],
                bytes: oversized_bytes,
            },
        );
        assert_eq!(store.future_jobs.len(), 1);
        assert_eq!(store.future_jobs_bytes, oversized_bytes);
        assert_eq!(store.retired_extranonce_prefixes.len(), 0);
        for i in 0..4u32 {
            assert!(store.get_future_job(i).is_none());
            assert!(store.get_future_job_id_from_template_id(i as u64).is_none());
        }
        assert_eq!(store.get_future_job_id_from_template_id(100), Some(100));

        // Flooding additional oversized jobs never retains more than one.
        for i in 101..120u32 {
            store.add_future_job(
                Some(i as u64),
                SizedJob {
                    job_id: i,
                    prefix: vec![9u8],
                    bytes: oversized_bytes,
                },
            );
            assert_eq!(store.future_jobs.len(), 1);
            assert_eq!(store.future_jobs_bytes, oversized_bytes);
        }

        // The single surviving oversized future job can still be activated.
        assert!(store.activate_future_job(119, 1_700_000_000));
        assert_eq!(store.future_jobs_bytes, 0);
        assert_eq!(store.get_active_job().map(|j| j.get_job_id()), Some(119));
    }

    #[test]
    fn past_and_stale_jobs_are_bounded_by_memory() {
        let mut store = JobStore::new(MAX_PAST_JOBS);
        let mut allocator = ExtranonceAllocator::new(vec![], 1, 2, 0, [0; 16]).unwrap();
        let old_prefix = allocator.allocate_extended(0).unwrap();
        let old_prefix_bytes = old_prefix.as_bytes().to_vec();

        // Populate 4 small past jobs under a retired prefix plus 1 active oversized job.
        for i in 0..4u32 {
            assert!(store
                .add_active_job(SizedJob {
                    job_id: i,
                    prefix: old_prefix_bytes.clone(),
                    bytes: 4 * 1024,
                })
                .is_empty());
        }
        store.retire_extranonce_prefix(old_prefix.into());

        let oversized_bytes = MAX_PAST_JOBS_BYTES * 4;
        assert!(store
            .add_active_job(SizedJob {
                job_id: 4,
                prefix: vec![9u8],
                bytes: oversized_bytes,
            })
            .is_empty());
        assert_eq!(store.past_jobs.len(), 4);
        assert_eq!(store.retired_extranonce_prefixes.len(), 1);

        // Retiring the oversized job evicts all 4 older small jobs in one call and prunes their
        // retired prefix.
        let evicted = store.add_active_job(SizedJob {
            job_id: 5,
            prefix: vec![9u8],
            bytes: oversized_bytes,
        });
        assert_eq!(evicted, vec![0, 1, 2, 3]);
        assert_eq!(store.past_jobs.len(), 1);
        assert_eq!(store.past_jobs_bytes, oversized_bytes);
        assert_eq!(store.retired_extranonce_prefixes.len(), 0);
        assert!(store.get_past_job(4).is_some());

        // Tip transition drains past + displaced active into stale_jobs (at most 2 oversized jobs)
        // and resets past_jobs_bytes.
        store.add_future_job(
            Some(50),
            SizedJob {
                job_id: 50,
                prefix: vec![9u8],
                bytes: 4 * 1024,
            },
        );
        assert!(store.activate_future_job(50, 1_700_000_000));
        assert_eq!(store.past_jobs_bytes, 0);
        assert_eq!(store.stale_jobs.len(), 2);
        assert!(store.get_stale_job(4).is_some());
        assert!(store.get_stale_job(5).is_some());
    }
}
