extern crate alloc;

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use binary_sv2::U256Owned;
use bitcoin::hashes::siphash24;

use super::prefix::AllocatedExtranoncePrefix;
use super::{bitvector::BitVector, bytes_needed, MAX_EXTRANONCE_LEN};
use crate::PAST_PREV_HASHES;

/// Manages extranonce prefix allocation for downstream channels.
///
/// A single allocator handles both standard and extended channels. Each call to
/// [`allocate_standard`](Self::allocate_standard) or [`allocate_extended`](Self::allocate_extended)
/// returns a unique [`AllocatedExtranoncePrefix`] whose bytes can be passed
/// directly to channel constructors. Because both channel types draw from the
/// same `local_index` pool (a single shared bitmap), their extranonces are
/// guaranteed never to overlap.
///
/// # Unpredictable prefixes
///
/// A client that can tell which `extranonce_prefix` a channel is going to be
/// assigned can search that space before the server assigns it. The
/// `local_index` of each allocation is therefore derived from the `seed` given
/// to the constructor: SipHash-2-4, keyed by the seed, of a counter gives an
/// index, and the first free index from there on is taken (one neither held by
/// a prefix nor reserved by a dropped one). Without the seed, the indices a
/// client has seen tell it nothing about where the next search starts.
///
/// A free index that follows a run of indices that are not free is taken
/// whenever the search starts within that run or on the index itself, so out
/// of `max_channels` guesses at it, one more than the run is long are right.
/// A client can lengthen a run by keeping the channels that extend it, and an
/// allocator with few channels, or with few free ones, cannot make its
/// prefixes hard to guess, whatever its seed.
///
/// A client does not have to guess, either: it can search the spaces of a
/// few prefixes and open channels until it is assigned one of them, and the
/// indices are few enough for that. Every prefix therefore also carries
/// `random_len` bytes that are derived from the seed for that allocation
/// alone. An index is not allocated again until
/// [`set_prev_hash`](Self::set_prev_hash) releases it, and each time it is
/// allocated, a prefix that the client has searched on it comes up with a
/// probability of one in `256^random_len`. The application chooses
/// `random_len`; with 0, prefixes differ by their index alone.
///
/// The seed must come from a cryptographically secure random number generator
/// and must be drawn anew for every allocator, never stored or reused: a fresh
/// seed is also what keeps an allocator created after a restart from repeating
/// the values assigned before it in the same order. This crate has no entropy
/// source of its own, so the application provides one.
///
/// # Layout
///
/// ```text
/// [ upstream_prefix ][ local_prefix ][ local_index ][ random ][ rollable ]
///      upstream          caller         allocator     allocator    miner
/// ```
///
/// - `upstream_prefix`: Bytes assigned by an upstream node
///   (empty for a pool / root allocator).
/// - `local_prefix`: Caller-owned static bytes placed inside the allocator's
///   region, typically used as a node identifier or to shrink `rollable` to a
///   specific target size.
/// - `local_index`: Per-channel dynamic bytes managed by the allocator; width
///   is derived from `max_channels` via [`bytes_needed`].
/// - `random`: `random_len` per-allocation bytes derived from the seed.
/// - `rollable`: Bytes left for downstream rolling (extended channels) or
///   zero-padded (standard channels).
///
/// # Lifecycle
///
/// Allocation lifetime is managed by ownership: each
/// [`AllocatedExtranoncePrefix`] ends its allocation automatically when
/// dropped. Store the prefix alongside the channel state and the allocation
/// ends when the channel state is dropped.
///
/// The index of a dropped prefix is not allocated again while the application
/// may still return to a `prev_hash` its channel worked on. The application
/// reports every `prev_hash` through [`set_prev_hash`](Self::set_prev_hash).
///
/// # Memory
///
/// The allocator uses two internal bitmaps of `max_channels` bits each
/// (`max_channels / 4` bytes), and one more for each `prev_hash` it keeps
/// track of, [`PAST_PREV_HASHES`] + 1 at most. See the module-level
/// documentation for a reference table.
pub struct ExtranonceAllocator {
    upstream_prefix: Vec<u8>,
    local_prefix_bytes: Vec<u8>,
    total_extranonce_len: u8,
    /// Indices that cannot be allocated: held by a prefix, or dropped and not released yet.
    allocation_bitmap: BitVector,
    /// Indices whose prefix was dropped since the newest entry of `prev_hashes` was added.
    ///
    /// `Arc` so each outstanding [`AllocatedExtranoncePrefix`] can hold a
    /// `Weak` reference and set its own bit from `Drop` without any locking.
    dropped_bitmap: Arc<BitVector>,
    /// SipHash keys taken from the constructor's `seed`.
    index_keys: (u64, u64),
    /// Number of indices derived from `index_keys` so far.
    derived_indices: u64,
    /// Length of the `random` region.
    random_len: u8,
    /// The current `prev_hash` and the [`PAST_PREV_HASHES`] most recently left ones, oldest
    /// entry first. Returning to one of them does not move it.
    prev_hashes: Vec<TrackedPrevHash>,
    /// Position in `prev_hashes` of the current `prev_hash`.
    current_prev_hash: usize,
    /// Number of times the `prev_hash` changed.
    prev_hash_changes: u64,
}

// A `prev_hash` the application is on or may return to.
struct TrackedPrevHash {
    prev_hash: U256Owned,
    // value of `prev_hash_changes` when the application last left it
    left_at: u64,
    // Indices that stay reserved while this entry or one before it is tracked: their prefix
    // was dropped after this entry was added and before the next one that is still tracked
    // was, so their channels could have had shares accepted on these `prev_hash`es.
    dropped: BitVector,
}

impl core::fmt::Debug for ExtranonceAllocator {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ExtranonceAllocator")
            .field("upstream_prefix_len", &self.upstream_prefix_len())
            .field("local_prefix_len", &self.local_prefix_len())
            .field("local_index_len", &self.local_index_len())
            .field("random_len", &self.random_len)
            .field("rollable_extranonce_size", &self.rollable_extranonce_size())
            .field("total_extranonce_len", &self.total_extranonce_len)
            .field("max_channels", &self.max_channels())
            .field("allocated_count", &self.allocated_count())
            .field("reserved_count", &self.reserved_count())
            .finish()
    }
}

impl ExtranonceAllocator {
    /// Create a fresh allocator (for pool / root nodes with no upstream).
    ///
    /// - `local_prefix_bytes`: Caller-owned static bytes placed at the start
    ///   of the allocator's region. Can be empty. Typically used as a server
    ///   identifier.
    /// - `total_extranonce_len`: Total extranonce length in bytes (≤ 32).
    /// - `max_channels`: Maximum number of channels, counting the ones that are open and
    ///   the closed ones whose prefix [`set_prev_hash`](Self::set_prev_hash) still keeps
    ///   reserved. Determines the size of
    ///   the internal bitmaps (up to `max_channels * 3 / 4` bytes) and the
    ///   width of the `local_index` region. See the
    ///   [Memory](#memory) section on [`ExtranonceAllocator`] for a reference
    ///   table.
    /// - `random_len`: Number of bytes of each prefix that are derived from the seed for
    ///   that allocation alone. Can be 0. See
    ///   [Unpredictable prefixes](#unpredictable-prefixes).
    /// - `seed`: 16 bytes from a cryptographically secure random number
    ///   generator, drawn anew for this allocator. See
    ///   [Unpredictable prefixes](#unpredictable-prefixes).
    pub fn new(
        local_prefix_bytes: Vec<u8>,
        total_extranonce_len: u8,
        max_channels: u32,
        random_len: u8,
        seed: [u8; 16],
    ) -> Result<Self, ExtranonceAllocatorError> {
        Self::validate_and_create(
            Vec::new(),
            local_prefix_bytes,
            total_extranonce_len,
            max_channels,
            random_len,
            seed,
        )
    }

    /// Create an allocator seeded with an upstream-assigned prefix (for
    /// proxies such as JDC, Translator, and any node that sub-allocates an
    /// upstream-assigned prefix).
    ///
    /// Use this when the node receives an `extranonce_prefix` from the
    /// upstream node (via `OpenExtendedMiningChannelSuccess` or
    /// `SetExtranoncePrefix`) and needs to subdivide the remaining space for
    /// its own downstream channels.
    ///
    /// - `upstream_prefix_bytes`: The prefix bytes received from the upstream
    ///   node.
    /// - `local_prefix_bytes`: Caller-owned static bytes placed immediately
    ///   after the upstream prefix. Can be empty. Useful for shrinking
    ///   `rollable` to a specific target size, or for embedding a tag/identifier.
    /// - `total_extranonce_len`: Total extranonce length in bytes (≤ 32).
    /// - `max_channels`: Maximum number of channels, counting the ones that are open and
    ///   the closed ones whose prefix [`set_prev_hash`](Self::set_prev_hash) still keeps
    ///   reserved. Determines the width of
    ///   `local_index` and the size of the internal bitmaps. See
    ///   the [Memory](#memory) section on [`ExtranonceAllocator`] for a
    ///   reference table.
    /// - `random_len`: Number of bytes of each prefix that are derived from the seed for
    ///   that allocation alone. Can be 0. See
    ///   [Unpredictable prefixes](#unpredictable-prefixes).
    /// - `seed`: 16 bytes from a cryptographically secure random number
    ///   generator, drawn anew for this allocator. See
    ///   [Unpredictable prefixes](#unpredictable-prefixes).
    pub fn from_upstream_prefix(
        upstream_prefix_bytes: Vec<u8>,
        local_prefix_bytes: Vec<u8>,
        total_extranonce_len: u8,
        max_channels: u32,
        random_len: u8,
        seed: [u8; 16],
    ) -> Result<Self, ExtranonceAllocatorError> {
        Self::validate_and_create(
            upstream_prefix_bytes,
            local_prefix_bytes,
            total_extranonce_len,
            max_channels,
            random_len,
            seed,
        )
    }

    /// Allocate a prefix for an extended channel.
    ///
    /// `min_rollable_size` is the downstream's requested minimum extranonce
    /// space for rolling (from the `OpenExtendedMiningChannel` message). It
    /// must be ≤ [`rollable_extranonce_size`](Self::rollable_extranonce_size).
    ///
    /// Returns a prefix of length [`full_prefix_len`](Self::full_prefix_len)
    /// (= `upstream_prefix_len + local_prefix_len + local_index_len + random_len`).
    ///
    /// # Lifecycle
    ///
    /// The allocation ends automatically when the returned
    /// [`AllocatedExtranoncePrefix`] is dropped. Store the prefix on the
    /// channel state and let ownership handle cleanup. Its index becomes
    /// available again once [`set_prev_hash`](Self::set_prev_hash) releases it.
    pub fn allocate_extended(
        &mut self,
        min_rollable_size: usize,
    ) -> Result<AllocatedExtranoncePrefix, ExtranonceAllocatorError> {
        if min_rollable_size > self.rollable_extranonce_size() as usize {
            return Err(ExtranonceAllocatorError::InvalidRollableSize);
        }
        let idx = self
            .find_free_index()
            .ok_or(ExtranonceAllocatorError::CapacityExhausted)?;
        self.mark_allocated(idx);
        Ok(AllocatedExtranoncePrefix::from_allocation(
            idx as u32,
            self.upstream_prefix_len(),
            self.build_extended_prefix(idx),
            Arc::downgrade(&self.dropped_bitmap),
        ))
    }

    /// Allocate a prefix for a standard channel.
    ///
    /// Returns a prefix of length `total_extranonce_len` (the full extranonce).
    /// The `rollable` portion is zero-padded since standard channels
    /// don't roll.
    ///
    /// # Lifecycle
    ///
    /// The allocation ends automatically when the returned
    /// [`AllocatedExtranoncePrefix`] is dropped. Store the prefix on the
    /// channel state and let ownership handle cleanup. Its index becomes
    /// available again once [`set_prev_hash`](Self::set_prev_hash) releases it.
    pub fn allocate_standard(
        &mut self,
    ) -> Result<AllocatedExtranoncePrefix, ExtranonceAllocatorError> {
        let idx = self
            .find_free_index()
            .ok_or(ExtranonceAllocatorError::CapacityExhausted)?;
        self.mark_allocated(idx);
        Ok(AllocatedExtranoncePrefix::from_allocation(
            idx as u32,
            self.upstream_prefix_len(),
            self.build_standard_prefix(idx),
            Arc::downgrade(&self.dropped_bitmap),
        ))
    }

    /// Tell the allocator which `prev_hash` the application's channels work on from now on.
    ///
    /// A prefix must not be assigned to a second channel while a share can still be accepted
    /// on a `prev_hash` that the first channel worked on: the second channel could repeat that
    /// search, and its client could submit the shares that were accepted on the first one all
    /// over again. A dropped prefix therefore keeps its index reserved for as long as the
    /// allocator still tracks one of the `prev_hash`es it was tracking when the prefix was
    /// dropped.
    ///
    /// The allocator tracks the current `prev_hash` and the [`PAST_PREV_HASHES`] most recently
    /// left ones, which are the ones a channel remembers its accepted shares for. Returning to
    /// a tracked `prev_hash` does not make room for another one, so the prefixes dropped under
    /// two `prev_hash`es that keep replacing each other stay reserved.
    ///
    /// There is one window for all the channels of the allocator, whichever channel a
    /// `prev_hash` is reported for. A `prev_hash` is forgotten once more than
    /// [`PAST_PREV_HASHES`] other ones have been reported since it was last the one reported,
    /// even if a channel still works on it. From then on the application must not let any
    /// channel accept a share on it, neither a channel that returns to it nor one that is put
    /// on it for the first time: a prefix dropped under it may have been assigned again.
    ///
    /// The application calls this with every `prev_hash` it puts its channels on, the first
    /// one included, before any channel accepts a share on it. A repeated `prev_hash` changes
    /// nothing. A prefix dropped before the first call is treated as dropped under the first
    /// `prev_hash`.
    ///
    /// The indices of reserved prefixes count against `max_channels` like the ones that are
    /// held, and an application that never calls this, or never moves to a new `prev_hash`,
    /// runs out of indices.
    pub fn set_prev_hash(&mut self, prev_hash: U256Owned) {
        if let Some(current) = self.prev_hashes.get_mut(self.current_prev_hash) {
            if current.prev_hash == prev_hash {
                return;
            }
            self.prev_hash_changes += 1;
            current.left_at = self.prev_hash_changes;
        }
        if let Some(returned_to) = self
            .prev_hashes
            .iter()
            .position(|tracked| tracked.prev_hash == prev_hash)
        {
            self.current_prev_hash = returned_to;
            return;
        }

        if let Some(newest) = self.prev_hashes.last() {
            newest.dropped.set_bits_taken_from(&self.dropped_bitmap);
        }
        if self.prev_hashes.len() > PAST_PREV_HASHES {
            // the least recently left one makes room
            let forgotten = (0..self.prev_hashes.len())
                .min_by_key(|&i| self.prev_hashes[i].left_at)
                .expect("not empty");
            let forgotten_dropped = self.prev_hashes.remove(forgotten).dropped;
            match forgotten.checked_sub(1) {
                // still reserved for the entries before the forgotten one
                Some(previous) => self.prev_hashes[previous]
                    .dropped
                    .set_bits_taken_from(&forgotten_dropped),
                None => self
                    .allocation_bitmap
                    .clear_bits_taken_from(&forgotten_dropped),
            }
        }
        self.prev_hashes.push(TrackedPrevHash {
            prev_hash,
            left_at: 0,
            dropped: BitVector::new(self.allocation_bitmap.capacity()),
        });
        self.current_prev_hash = self.prev_hashes.len() - 1;
    }

    /// Make the index of every dropped prefix available again, whatever `prev_hash` it is
    /// reserved for.
    #[cfg(test)]
    pub(crate) fn release_dropped_prefixes(&mut self) {
        self.allocation_bitmap
            .clear_bits_taken_from(&self.dropped_bitmap);
        for tracked in &self.prev_hashes {
            self.allocation_bitmap
                .clear_bits_taken_from(&tracked.dropped);
        }
    }

    /// The `upstream_prefix` region bytes.
    #[inline]
    pub fn upstream_prefix(&self) -> &[u8] {
        &self.upstream_prefix
    }

    /// Length of the `upstream_prefix` region.
    ///
    /// Bounded by `total_extranonce_len` (≤ 32), hence `u8`.
    #[inline]
    pub fn upstream_prefix_len(&self) -> u8 {
        self.upstream_prefix.len() as u8
    }

    /// Sets the bytes assigned by the upstream while preserving the allocator's
    /// locally managed layout and rollable extranonce size.
    ///
    /// This operation is intended for handling `SetExtranoncePrefix` on a
    /// channel whose extranonce space is subdivided for downstream channels.
    /// It preserves `local_prefix`, `local_index`, `random_len`, the allocation bitmap, and
    /// [`rollable_extranonce_size`](Self::rollable_extranonce_size). As a
    /// consequence, [`total_extranonce_len`](Self::total_extranonce_len) grows
    /// or shrinks with the upstream prefix.
    ///
    /// Prefixes already returned by this allocator are not modified
    /// automatically. Update each live channel through its `set_upstream_extranonce_prefix`
    /// method so its bytes remain consistent with the allocator and its live jobs keep their
    /// allocation reserved. For standalone prefixes not owned by a channel, use
    /// [`ExtranoncePrefix::set_upstream_prefix`](crate::extranonce_manager::ExtranoncePrefix::set_upstream_prefix).
    ///
    /// Applications must coordinate the complete transition. Validate the proposed layout for the
    /// allocator and every live channel before mutating any state; then update the allocator and
    /// channels, update group-channel size where applicable, and finally send
    /// `SetExtranoncePrefix` downstream. If the transition cannot be completed, retain the old
    /// layout or enter the application's fallback path. Jobs created before a successful update
    /// continue using the prefix bytes captured when they were created.
    ///
    /// The allocator is left unchanged if the resulting full extranonce would
    /// exceed [`MAX_EXTRANONCE_LEN`].
    pub fn set_upstream_prefix(
        &mut self,
        upstream_prefix_bytes: Vec<u8>,
    ) -> Result<(), ExtranonceAllocatorError> {
        let total_extranonce_len = upstream_prefix_bytes.len()
            + self.local_prefix_len() as usize
            + self.local_index_len() as usize
            + self.random_len as usize
            + self.rollable_extranonce_size() as usize;

        if total_extranonce_len > MAX_EXTRANONCE_LEN as usize {
            return Err(ExtranonceAllocatorError::ExceedsMaxLength);
        }

        self.upstream_prefix = upstream_prefix_bytes;
        self.total_extranonce_len = total_extranonce_len as u8;

        Ok(())
    }

    /// The `local_prefix` region bytes (caller-owned static bytes only).
    ///
    /// Does **not** include the `local_index` region; use
    /// [`local_index_len`](Self::local_index_len) for that.
    #[inline]
    pub fn local_prefix(&self) -> &[u8] {
        &self.local_prefix_bytes
    }

    /// Length of the `local_prefix` region (caller-owned static bytes only).
    ///
    /// Does **not** include the `local_index` region; use
    /// [`local_index_len`](Self::local_index_len) for that. Bounded by
    /// `total_extranonce_len` (≤ 32), hence `u8`.
    #[inline]
    pub fn local_prefix_len(&self) -> u8 {
        self.local_prefix_bytes.len() as u8
    }

    /// Length of the `local_index` region (allocator-managed per-channel bytes).
    ///
    /// Derived from `max_channels` via [`bytes_needed`]. Bounded by
    /// `total_extranonce_len` (≤ 32), hence `u8`.
    #[inline]
    pub fn local_index_len(&self) -> u8 {
        bytes_needed(self.max_channels())
    }

    /// Length of the `random` region (per-allocation bytes derived from the seed).
    #[inline]
    pub fn random_len(&self) -> u8 {
        self.random_len
    }

    /// Bytes available for downstream rolling (extended channels).
    ///
    /// Equal to `total_extranonce_len − upstream_prefix_len − local_prefix_len −
    /// local_index_len − random_len`.
    /// Bounded by `total_extranonce_len` (≤ 32), hence `u8`.
    #[inline]
    pub fn rollable_extranonce_size(&self) -> u8 {
        self.total_extranonce_len
            - self.upstream_prefix_len()
            - self.local_prefix_len()
            - self.local_index_len()
            - self.random_len
    }

    /// Length of the full prefix produced by this allocator:
    /// `upstream_prefix_len + local_prefix_len + local_index_len + random_len`.
    ///
    /// This is the length of every [`AllocatedExtranoncePrefix`] returned by
    /// [`allocate_extended`](Self::allocate_extended). Standard prefixes are
    /// longer by `rollable_extranonce_size` (zero-padded).
    #[inline]
    pub fn full_prefix_len(&self) -> u8 {
        self.upstream_prefix_len()
            + self.local_prefix_len()
            + self.local_index_len()
            + self.random_len
    }

    /// Total extranonce length.
    #[inline]
    pub fn total_extranonce_len(&self) -> u8 {
        self.total_extranonce_len
    }

    /// Number of prefixes currently held, i.e. allocated and not dropped yet.
    ///
    /// The index of a dropped prefix is not counted, although it stays reserved until
    /// [`set_prev_hash`](Self::set_prev_hash) releases it.
    ///
    /// Bounded by `max_channels` (`u32`).
    #[inline]
    pub fn allocated_count(&self) -> u32 {
        self.allocation_bitmap
            .count_ones()
            .saturating_sub(self.reserved_count())
    }

    /// Number of dropped prefixes whose index [`set_prev_hash`](Self::set_prev_hash) has not
    /// released yet.
    ///
    /// With [`allocated_count`](Self::allocated_count), it adds up to the indices that cannot
    /// be allocated: an allocation fails once the two reach `max_channels`.
    #[inline]
    pub fn reserved_count(&self) -> u32 {
        self.dropped_bitmap.count_ones()
            + self
                .prev_hashes
                .iter()
                .map(|tracked| tracked.dropped.count_ones())
                .sum::<u32>()
    }

    /// Maximum number of channels, counting the ones that are open and the closed ones whose
    /// prefix [`set_prev_hash`](Self::set_prev_hash) still keeps reserved.
    #[inline]
    pub fn max_channels(&self) -> u32 {
        // The bitmap was constructed from a `u32` passed to `new`/`from_upstream_prefix`,
        // so this cast is lossless.
        self.allocation_bitmap.capacity() as u32
    }

    /// Validate configuration and create the allocator. Shared by `new()` and `from_upstream_prefix()`.
    fn validate_and_create(
        upstream_prefix: Vec<u8>,
        local_prefix_bytes: Vec<u8>,
        total_extranonce_len: u8,
        max_channels: u32,
        random_len: u8,
        seed: [u8; 16],
    ) -> Result<Self, ExtranonceAllocatorError> {
        if total_extranonce_len > MAX_EXTRANONCE_LEN {
            return Err(ExtranonceAllocatorError::ExceedsMaxLength);
        }
        if max_channels == 0 {
            return Err(ExtranonceAllocatorError::ZeroMaxChannels);
        }

        let local_index_len = bytes_needed(max_channels) as usize;
        let needed = upstream_prefix.len()
            + local_prefix_bytes.len()
            + local_index_len
            + random_len as usize;
        if needed > total_extranonce_len as usize {
            return Err(ExtranonceAllocatorError::PrefixExceedsTotalLength);
        }

        let allocation_bitmap = BitVector::new(max_channels as usize);
        let dropped_bitmap = Arc::new(BitVector::new(max_channels as usize));

        Ok(Self {
            upstream_prefix,
            local_prefix_bytes,
            total_extranonce_len,
            allocation_bitmap,
            dropped_bitmap,
            index_keys: (
                u64::from_le_bytes(seed[..8].try_into().expect("8 bytes")),
                u64::from_le_bytes(seed[8..].try_into().expect("8 bytes")),
            ),
            derived_indices: 0,
            random_len,
            prev_hashes: Vec::new(),
            current_prev_hash: 0,
            prev_hash_changes: 0,
        })
    }

    /// Mark a local index as in-use.
    #[inline]
    fn mark_allocated(&mut self, index: usize) {
        self.allocation_bitmap.set(index, true);
    }

    /// Find an available local index: the first free one from an index derived from the seed,
    /// wrapping around.
    fn find_free_index(&mut self) -> Option<usize> {
        let max = self.max_channels() as usize;
        let start = (siphash24::Hash::hash_to_u64_with_keys(
            self.index_keys.0,
            self.index_keys.1,
            &self.derived_indices.to_le_bytes(),
        ) % max as u64) as usize;
        self.derived_indices = self.derived_indices.wrapping_add(1);

        self.allocation_bitmap
            .find_first_zero_in_range(start, max)
            .or_else(|| self.allocation_bitmap.find_first_zero_in_range(0, start))
    }

    /// Build the prefix bytes for an extended channel.
    ///
    /// Layout: `[ upstream_prefix | local_prefix | local_index | random ]`
    fn build_extended_prefix(&self, local_index: usize) -> Vec<u8> {
        let mut prefix = Vec::with_capacity(self.full_prefix_len() as usize);
        prefix.extend_from_slice(&self.upstream_prefix);
        prefix.extend_from_slice(&self.local_prefix_bytes);
        prefix.extend_from_slice(&Self::local_index_to_bytes(
            local_index,
            self.local_index_len() as usize,
        ));
        // `derived_indices` differs for every allocation. With the block number it makes an
        // input of 16 bytes, where the one an index is derived from has 8.
        let mut input = [0; 16];
        input[..8].copy_from_slice(&self.derived_indices.to_le_bytes());
        let random = (0u64..).flat_map(|block| {
            input[8..].copy_from_slice(&block.to_le_bytes());
            siphash24::Hash::hash_to_u64_with_keys(self.index_keys.0, self.index_keys.1, &input)
                .to_le_bytes()
        });
        prefix.extend(random.take(self.random_len as usize));
        prefix
    }

    /// Build the prefix bytes for a standard channel.
    ///
    /// Same as [`build_extended_prefix`](Self::build_extended_prefix), plus
    /// zero-padded `rollable` bytes at the end (standard channels don't roll).
    fn build_standard_prefix(&self, local_index: usize) -> Vec<u8> {
        let mut prefix = self.build_extended_prefix(local_index);
        prefix.resize(self.total_extranonce_len as usize, 0);
        prefix
    }

    /// Encode a `local_index` (usize) into `len` big-endian bytes.
    ///
    /// Example: `local_index_to_bytes(258, 2)` → `[0x01, 0x02]`
    fn local_index_to_bytes(local_index: usize, len: usize) -> Vec<u8> {
        let mut result = vec![0u8; len];
        let be_bytes = local_index.to_be_bytes();
        let copy_len = be_bytes.len().min(len);
        let src_start = be_bytes.len() - copy_len;
        let dst_start = len - copy_len;
        result[dst_start..].copy_from_slice(&be_bytes[src_start..]);
        result
    }
}

/// Errors returned by [`ExtranonceAllocator`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtranonceAllocatorError {
    /// `total_extranonce_len` exceeds [`MAX_EXTRANONCE_LEN`].
    ExceedsMaxLength,
    /// `max_channels` must be greater than zero.
    ZeroMaxChannels,
    /// `upstream_prefix_len + local_prefix_len + local_index_len + random_len` exceeds
    /// `total_extranonce_len`.
    PrefixExceedsTotalLength,
    /// Every index is held by a prefix or reserved by a dropped one — no more capacity.
    CapacityExhausted,
    /// The requested rollable extranonce size exceeds `rollable_extranonce_size`.
    InvalidRollableSize,
}

impl core::fmt::Display for ExtranonceAllocatorError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::ExceedsMaxLength => {
                write!(f, "total_extranonce_len exceeds {MAX_EXTRANONCE_LEN} bytes")
            }
            Self::ZeroMaxChannels => write!(f, "max_channels must be greater than zero"),
            Self::PrefixExceedsTotalLength => {
                write!(
                    f,
                    "upstream_prefix + local_prefix + local_index + random exceeds total_extranonce_len"
                )
            }
            Self::CapacityExhausted => {
                write!(
                    f,
                    "all channels are allocated or reserved — no more capacity"
                )
            }
            Self::InvalidRollableSize => {
                write!(f, "requested rollable size exceeds available space")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extranonce_manager::ExtranoncePrefix;
    use std::collections::HashSet;

    #[test]
    fn pool_basic_allocation() {
        // local_prefix(2) + local_index(2) = 4, rollable = 16
        let mut alloc = ExtranonceAllocator::new(vec![0x00, 0x01], 20, 65_536, 0, [0; 16]).unwrap();

        assert_eq!(alloc.total_extranonce_len(), 20);
        assert_eq!(alloc.upstream_prefix_len(), 0);
        assert_eq!(alloc.local_prefix(), &[0x00, 0x01]);
        assert_eq!(alloc.local_prefix_len(), 2);
        assert_eq!(alloc.local_index_len(), 2);
        assert_eq!(alloc.full_prefix_len(), 4);
        assert_eq!(alloc.rollable_extranonce_size(), 16);
        assert_eq!(alloc.max_channels(), 65_536);
        assert_eq!(alloc.allocated_count(), 0);

        let ext = alloc.allocate_extended(16).unwrap();
        assert_eq!(ext.len(), 4);
        assert_eq!(&ext.as_bytes()[0..2], &[0x00, 0x01]);
        assert_eq!(alloc.allocated_count(), 1);

        let std = alloc.allocate_standard().unwrap();
        assert_eq!(std.len(), 20);
        assert_eq!(&std.as_bytes()[0..2], &[0x00, 0x01]);
        assert_eq!(alloc.allocated_count(), 2);
    }

    #[test]
    fn proxy_no_local_prefix() {
        // upstream(4) + local_prefix(0) + local_index(2) = 6, rollable = 14
        let upstream_prefix = vec![0xAA, 0xBB, 0xCC, 0xDD];
        let mut alloc = ExtranonceAllocator::from_upstream_prefix(
            upstream_prefix.clone(),
            Vec::new(),
            20,
            65_536,
            0,
            [0; 16],
        )
        .unwrap();

        assert_eq!(alloc.upstream_prefix(), &[0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!(alloc.upstream_prefix_len(), 4);
        assert_eq!(alloc.local_prefix(), &[] as &[u8]);
        assert_eq!(alloc.local_prefix_len(), 0);
        assert_eq!(alloc.local_index_len(), 2);
        assert_eq!(alloc.full_prefix_len(), 6);
        assert_eq!(alloc.rollable_extranonce_size(), 14);

        let ext = alloc.allocate_extended(14).unwrap();
        assert_eq!(ext.len(), 6);
        assert_eq!(&ext.as_bytes()[0..4], &[0xAA, 0xBB, 0xCC, 0xDD]);
    }

    #[test]
    fn proxy_with_local_prefix_padding() {
        // Translator-style: upstream grants 16 bytes of rollable, but the
        // downstream miner only wants 4 rollable. Use `local_prefix_bytes`
        // to absorb the slack (12 − local_index bytes) into caller-owned
        // static padding.
        //
        // total=20, upstream=4, local_index=1 (max_channels=256), rollable=4
        // => local_prefix must be 20 − 4 − 1 − 4 = 11
        let upstream_prefix = vec![0xAA, 0xBB, 0xCC, 0xDD];
        let local_prefix_bytes = vec![0x42; 11];
        let mut alloc = ExtranonceAllocator::from_upstream_prefix(
            upstream_prefix.clone(),
            local_prefix_bytes.clone(),
            20,
            256,
            0,
            [0; 16],
        )
        .unwrap();

        assert_eq!(alloc.upstream_prefix_len(), 4);
        assert_eq!(alloc.local_prefix_len(), 11);
        assert_eq!(alloc.local_index_len(), 1);
        assert_eq!(alloc.full_prefix_len(), 16);
        assert_eq!(alloc.rollable_extranonce_size(), 4);

        let ext = alloc.allocate_extended(4).unwrap();
        // Prefix bytes must be [upstream | local_prefix | local_index], with no random bytes.
        assert_eq!(ext.len(), 16);
        assert_eq!(&ext.as_bytes()[0..4], upstream_prefix.as_slice());
        assert_eq!(&ext.as_bytes()[4..15], local_prefix_bytes.as_slice());
    }

    #[test]
    fn uniqueness() {
        // local_prefix(0) + local_index(1) = 1, rollable = 19
        let mut alloc = ExtranonceAllocator::new(Vec::new(), 20, 256, 0, [0; 16]).unwrap();
        let mut seen = HashSet::new();
        // Keep prefixes alive so they don't auto-release via Drop mid-test.
        let mut prefixes = Vec::with_capacity(256);

        for _ in 0..256 {
            let p = alloc.allocate_extended(19).unwrap();
            assert!(seen.insert(p.as_bytes().to_vec()), "duplicate prefix");
            prefixes.push(p);
        }

        assert_eq!(alloc.allocated_count(), 256);
        drop(prefixes);
        assert_eq!(alloc.allocated_count(), 0);
    }

    #[test]
    fn exhaustion_and_reuse() {
        // local_index(1), rollable = 5
        let mut alloc = ExtranonceAllocator::new(Vec::new(), 6, 256, 0, [0; 16]).unwrap();

        let mut prefixes = Vec::new();
        for _ in 0..256 {
            prefixes.push(alloc.allocate_extended(5).unwrap());
        }

        assert!(alloc.allocate_extended(5).is_err());
        assert_eq!(alloc.allocated_count(), 256);

        let freed_bytes = prefixes[42].as_bytes().to_vec();
        // Remove from the Vec and drop the prefix -> slot freed once dropped prefixes are
        // released.
        drop(prefixes.remove(42));
        assert_eq!(alloc.allocated_count(), 255);
        alloc.release_dropped_prefixes();

        let reused = alloc.allocate_extended(5).unwrap();
        assert_eq!(reused.as_bytes(), freed_bytes.as_slice());
        assert_eq!(alloc.allocated_count(), 256);

        drop(prefixes);
        drop(reused);
        assert_eq!(alloc.allocated_count(), 0);
    }

    #[test]
    fn dropped_prefix_is_reusable_only_once_released() {
        // local_index(1), rollable = 5 (max_channels = 4 -> 1 byte)
        let mut alloc = ExtranonceAllocator::new(Vec::new(), 6, 4, 0, [0; 16]).unwrap();

        let p0 = alloc.allocate_extended(5).unwrap();
        let p1 = alloc.allocate_extended(5).unwrap();
        let p2 = alloc.allocate_extended(5).unwrap();
        let p3 = alloc.allocate_extended(5).unwrap();
        assert_eq!(alloc.allocated_count(), 4);
        assert!(alloc.allocate_extended(5).is_err());

        let freed_bytes = p1.as_bytes().to_vec();
        drop(p1);
        assert_eq!(alloc.allocated_count(), 3);
        assert_eq!(
            alloc.allocate_extended(5).unwrap_err(),
            ExtranonceAllocatorError::CapacityExhausted
        );

        alloc.release_dropped_prefixes();
        assert_eq!(alloc.allocated_count(), 3);
        let reused = alloc.allocate_extended(5).unwrap();
        assert_eq!(reused.as_bytes(), freed_bytes.as_slice());

        // a prefix dropped after a release waits for the next one
        drop(reused);
        assert!(alloc.allocate_extended(5).is_err());
        alloc.release_dropped_prefixes();
        let reused = alloc.allocate_extended(5).unwrap();
        assert_eq!(reused.as_bytes(), freed_bytes.as_slice());

        drop(p0);
        drop(p2);
        drop(p3);
        drop(reused);
        assert_eq!(alloc.allocated_count(), 0);
    }

    // one channel on a full allocator: whether its dropped prefix can be allocated again
    fn full_allocator() -> (ExtranonceAllocator, AllocatedExtranoncePrefix) {
        let mut alloc = ExtranonceAllocator::new(Vec::new(), 6, 1, 0, [0; 16]).unwrap();
        let prefix = alloc.allocate_extended(5).unwrap();
        (alloc, prefix)
    }

    fn prev_hash(i: u8) -> U256Owned {
        [i; 32].into()
    }

    #[test]
    fn dropped_prefix_stays_reserved_when_the_prev_hash_comes_back() {
        let (mut alloc, prefix) = full_allocator();
        alloc.set_prev_hash(prev_hash(0));
        drop(prefix);

        // two prev_hashes that keep replacing each other never make room for a third
        for _ in 0..2 * PAST_PREV_HASHES {
            alloc.set_prev_hash(prev_hash(1));
            assert!(alloc.allocate_extended(5).is_err());
            alloc.set_prev_hash(prev_hash(0));
            assert!(alloc.allocate_extended(5).is_err());
        }
        assert_eq!(alloc.allocated_count(), 0);
    }

    #[test]
    fn dropped_prefix_is_released_once_its_prev_hash_is_forgotten() {
        let (mut alloc, prefix) = full_allocator();
        // dropped before the first prev_hash: counts as dropped under it
        drop(prefix);
        alloc.set_prev_hash(prev_hash(0));

        for i in 1..=PAST_PREV_HASHES as u8 {
            alloc.set_prev_hash(prev_hash(i));
            // repeating the current prev_hash changes nothing
            alloc.set_prev_hash(prev_hash(i));
            assert!(alloc.allocate_extended(5).is_err());
        }
        alloc.set_prev_hash(prev_hash(PAST_PREV_HASHES as u8 + 1));
        assert!(alloc.allocate_extended(5).is_ok());
    }

    #[test]
    fn dropped_prefix_outlives_its_prev_hash_while_an_older_one_is_tracked() {
        let (mut alloc, prefix) = full_allocator();
        // the channel worked on 0 and 1, and is dropped under 1
        alloc.set_prev_hash(prev_hash(0));
        alloc.set_prev_hash(prev_hash(1));
        drop(prefix);

        // 0 is left again after 1 was, so 1 is forgotten first
        alloc.set_prev_hash(prev_hash(0));
        let mut next = 2;
        for _ in 0..PAST_PREV_HASHES {
            alloc.set_prev_hash(prev_hash(next));
            next += 1;
            assert!(alloc.allocate_extended(5).is_err());
        }
        assert!(alloc
            .prev_hashes
            .iter()
            .all(|t| t.prev_hash != prev_hash(1)));
        assert!(alloc
            .prev_hashes
            .iter()
            .any(|t| t.prev_hash == prev_hash(0)));

        // forgetting 0 releases the prefix
        alloc.set_prev_hash(prev_hash(next));
        assert!(alloc
            .prev_hashes
            .iter()
            .all(|t| t.prev_hash != prev_hash(0)));
        assert!(alloc.allocate_extended(5).is_ok());
    }

    #[test]
    fn prefixes_dropped_under_different_prev_hashes_are_released_in_turn() {
        // local_index(1), rollable = 5
        let mut alloc = ExtranonceAllocator::new(Vec::new(), 6, 4, 0, [0; 16]).unwrap();
        let mut held: Vec<_> = (0..4)
            .map(|_| alloc.allocate_extended(5).unwrap())
            .collect();

        // one prefix dropped under each of the prev_hashes 0, 1 and 2
        let mut dropped = Vec::new();
        for i in 0..3 {
            alloc.set_prev_hash(prev_hash(i));
            dropped.push(held.pop().unwrap().as_bytes().to_vec());
        }
        assert_eq!(alloc.allocated_count(), 1);
        assert_eq!(alloc.reserved_count(), 3);
        alloc.set_prev_hash(prev_hash(3));
        assert!(alloc.allocate_extended(5).is_err());

        // each new prev_hash makes the allocator forget the oldest one
        for (i, released) in dropped.iter().enumerate() {
            alloc.set_prev_hash(prev_hash(4 + i as u8));
            // repeating the current prev_hash changes nothing
            alloc.set_prev_hash(prev_hash(4 + i as u8));
            held.push(alloc.allocate_extended(5).unwrap());
            assert_eq!(held.last().unwrap().as_bytes(), released.as_slice());
            assert!(alloc.allocate_extended(5).is_err());
            assert_eq!(alloc.allocated_count(), 2 + i as u32);
            assert_eq!(alloc.reserved_count(), 2 - i as u32);
        }
    }

    #[test]
    fn first_free_index_from_the_seeded_start_is_taken() {
        // local_index(1), rollable = 5
        let mut alloc = ExtranonceAllocator::new(Vec::new(), 6, 8, 0, [0; 16]).unwrap();
        let mut held: Vec<_> = (0..8)
            .map(|_| alloc.allocate_extended(5).unwrap())
            .collect();

        for _ in 0..16 {
            // where the next search starts: an empty allocator takes that index as it is
            let mut empty = ExtranonceAllocator::new(Vec::new(), 6, 8, 0, [0; 16]).unwrap();
            empty.derived_indices = alloc.derived_indices;
            let start = empty.find_free_index().unwrap() as u8;

            // free the indices two and five steps after it
            let (near, far) = ((start + 2) % 8, (start + 5) % 8);
            held.retain(|p| p.as_bytes()[0] != near && p.as_bytes()[0] != far);
            alloc.release_dropped_prefixes();

            held.push(alloc.allocate_extended(5).unwrap());
            assert_eq!(held.last().unwrap().as_bytes()[0], near);
            held.push(alloc.allocate_extended(5).unwrap());
            assert_eq!(held.last().unwrap().as_bytes()[0], far);
        }
    }

    #[test]
    fn indices_follow_the_seed_and_not_the_allocation_order() {
        let first_indices = |seed| {
            let mut alloc = ExtranonceAllocator::new(Vec::new(), 8, 16_777_216, 0, seed).unwrap();
            let prefixes: Vec<_> = (0..8)
                .map(|_| alloc.allocate_extended(5).unwrap())
                .collect();
            prefixes
                .iter()
                .map(|p| p.as_bytes().to_vec())
                .collect::<Vec<_>>()
        };

        let indices = first_indices([0; 16]);
        let counting_up: Vec<Vec<u8>> = (0..8u8).map(|i| vec![0, 0, i]).collect();
        assert_ne!(indices, counting_up);
        assert_ne!(indices, first_indices([1; 16]));

        // nor do they count up from a starting point the seed picks
        let index = |bytes: &Vec<u8>| u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]);
        let steps: Vec<u32> = indices
            .windows(2)
            .map(|pair| index(&pair[1]).wrapping_sub(index(&pair[0])))
            .collect();
        assert!(steps.iter().any(|step| *step != steps[0]), "{steps:?}");
    }

    #[test]
    fn random_bytes_follow_the_seed_and_the_allocation() {
        // one slot, so that every allocation gets index 0; 12 random bytes take more than one
        // SipHash output
        let random_of = |seed| {
            let mut alloc =
                ExtranonceAllocator::from_upstream_prefix(vec![0xaa], vec![0xbb], 20, 1, 12, seed)
                    .unwrap();
            assert_eq!(alloc.random_len(), 12);
            assert_eq!(alloc.full_prefix_len(), 15);
            assert_eq!(alloc.rollable_extranonce_size(), 5);

            let first = alloc.allocate_extended(5).unwrap().as_bytes().to_vec();
            alloc.release_dropped_prefixes();
            let second = alloc.allocate_standard().unwrap().as_bytes().to_vec();

            assert_eq!(first[..3], [0xaa, 0xbb, 0]);
            assert_eq!(second[..3], [0xaa, 0xbb, 0]);
            assert_eq!(second[15..], [0; 5]);
            assert_ne!(first[3..], second[3..15]);
            assert_ne!(first[3..7], first[11..15]);

            alloc.set_upstream_prefix(vec![0xcc, 0xdd]).unwrap();
            assert_eq!(alloc.random_len(), 12);
            assert_eq!(alloc.rollable_extranonce_size(), 5);
            first
        };
        assert_ne!(random_of([0; 16]), random_of([1; 16]));

        // the random bytes need room of their own
        assert_eq!(
            ExtranonceAllocator::new(vec![], 4, 256, 4, [0; 16]).unwrap_err(),
            ExtranonceAllocatorError::PrefixExceedsTotalLength
        );
    }

    #[test]
    fn prefix_drop_on_scope_exit_ends_allocation() {
        // Verify that a prefix dropping at end-of-scope (without an explicit
        // `drop` call) still ends its allocation.
        let mut alloc = ExtranonceAllocator::new(Vec::new(), 6, 4, 0, [0; 16]).unwrap();
        {
            let _p = alloc.allocate_extended(5).unwrap();
            assert_eq!(alloc.allocated_count(), 1);
        }
        assert_eq!(alloc.allocated_count(), 0);
    }

    #[test]
    fn prefix_outliving_allocator_is_safe() {
        // If the allocator is dropped first, the prefix's Drop upgrades a
        // dead `Weak` and is a silent no-op. This test exists primarily to
        // demonstrate that the pattern does not panic or UB.
        let alloc = ExtranonceAllocator::new(Vec::new(), 6, 4, 0, [0; 16])
            .unwrap()
            .allocate_extended(5)
            .unwrap();
        // `alloc` here is actually the `AllocatedExtranoncePrefix` — the
        // allocator was a temporary and has been dropped already. Dropping
        // `alloc` (the prefix) should be a no-op.
        drop(alloc);
    }

    #[test]
    fn standard_prefix_includes_rollable_zeros() {
        // local_prefix(1) + local_index(1) = 2, rollable = 18 (zero-padded)
        let mut alloc = ExtranonceAllocator::new(vec![0x01], 20, 256, 0, [0; 16]).unwrap();

        let std = alloc.allocate_standard().unwrap();
        assert_eq!(std.len(), 20);
        assert!(std.as_bytes()[2..].iter().all(|&b| b == 0));
    }

    #[test]
    fn invalid_rollable_size() {
        // local_index(1), rollable = 19
        let mut alloc = ExtranonceAllocator::new(Vec::new(), 20, 256, 0, [0; 16]).unwrap();
        let err = alloc.allocate_extended(20).unwrap_err();
        assert_eq!(err, ExtranonceAllocatorError::InvalidRollableSize);
    }

    #[test]
    fn validation_errors() {
        assert_eq!(
            ExtranonceAllocator::new(Vec::new(), 33, 256, 0, [0; 16]).unwrap_err(),
            ExtranonceAllocatorError::ExceedsMaxLength
        );

        assert_eq!(
            ExtranonceAllocator::new(Vec::new(), 20, 0, 0, [0; 16]).unwrap_err(),
            ExtranonceAllocatorError::ZeroMaxChannels
        );

        // local_prefix(2) + local_index(1) = 3, but total = 2
        assert_eq!(
            ExtranonceAllocator::new(vec![0x01, 0x02], 2, 256, 0, [0; 16]).unwrap_err(),
            ExtranonceAllocatorError::PrefixExceedsTotalLength
        );

        // upstream(20) + local_index(1) = 21 > total(20)
        assert_eq!(
            ExtranonceAllocator::from_upstream_prefix(vec![0; 20], Vec::new(), 20, 256, 0, [0; 16])
                .unwrap_err(),
            ExtranonceAllocatorError::PrefixExceedsTotalLength
        );

        // upstream(4) + local_prefix(16) + local_index(1) = 21 > total(20)
        assert_eq!(
            ExtranonceAllocator::from_upstream_prefix(vec![0; 4], vec![0; 16], 20, 256, 0, [0; 16])
                .unwrap_err(),
            ExtranonceAllocatorError::PrefixExceedsTotalLength
        );
    }

    #[test]
    fn no_overlap_standard_and_extended() {
        // local_index(1), rollable = 7
        let mut alloc = ExtranonceAllocator::new(Vec::new(), 8, 256, 0, [0; 16]).unwrap();

        let ext = alloc.allocate_extended(7).unwrap();
        let std = alloc.allocate_standard().unwrap();

        assert_ne!(&ext.as_bytes()[..1], &std.as_bytes()[..1]);
    }

    #[test]
    fn upstream_prefix_update_preserves_layout_and_allocations() {
        // upstream(1) + local_prefix(1) + local_index(1) + rollable(3) = 6
        let mut alloc =
            ExtranonceAllocator::from_upstream_prefix(vec![0xaa], vec![0xbb], 6, 256, 0, [0; 16])
                .unwrap();
        let mut first: ExtranoncePrefix = alloc.allocate_extended(3).unwrap().into();
        let mut second: ExtranoncePrefix = alloc.allocate_extended(3).unwrap().into();

        let first_index = first.as_bytes()[2];
        let second_index = second.as_bytes()[2];

        alloc.set_upstream_prefix(vec![0xcc, 0xdd]).unwrap();
        first.set_upstream_prefix(alloc.upstream_prefix()).unwrap();
        second.set_upstream_prefix(alloc.upstream_prefix()).unwrap();

        assert_eq!(alloc.upstream_prefix(), &[0xcc, 0xdd]);
        assert_eq!(alloc.local_prefix(), &[0xbb]);
        assert_eq!(alloc.local_index_len(), 1);
        assert_eq!(alloc.rollable_extranonce_size(), 3);
        assert_eq!(alloc.total_extranonce_len(), 7);
        assert_eq!(alloc.allocated_count(), 2);
        assert_eq!(first.as_bytes(), &[0xcc, 0xdd, 0xbb, first_index]);
        assert_eq!(second.as_bytes(), &[0xcc, 0xdd, 0xbb, second_index]);
        assert_eq!(first.upstream_prefix_len(), 2);

        let third = alloc.allocate_extended(3).unwrap();
        assert_eq!(&third.as_bytes()[..3], &[0xcc, 0xdd, 0xbb]);
        assert!(![first_index, second_index].contains(&third.as_bytes()[3]));
        assert_eq!(alloc.allocated_count(), 3);

        drop(first);
        drop(second);
        drop(third);
        assert_eq!(alloc.allocated_count(), 0);
    }

    #[test]
    fn invalid_upstream_prefix_update_leaves_allocator_unchanged() {
        // upstream(1) + local_prefix(1) + local_index(1) + rollable(29) = 32
        let mut alloc =
            ExtranonceAllocator::from_upstream_prefix(vec![0xaa], vec![0xbb], 32, 256, 0, [0; 16])
                .unwrap();

        assert_eq!(
            alloc.set_upstream_prefix(vec![0xcc, 0xdd]),
            Err(ExtranonceAllocatorError::ExceedsMaxLength)
        );
        assert_eq!(alloc.upstream_prefix(), &[0xaa]);
        assert_eq!(alloc.total_extranonce_len(), 32);
        assert_eq!(alloc.rollable_extranonce_size(), 29);
    }

    #[test]
    fn concurrent_prefix_drops_mark_every_slot() {
        let mut alloc = ExtranonceAllocator::new(Vec::new(), 8, 200, 0, [0; 16]).unwrap();
        let prefixes: Vec<_> = (0..200)
            .map(|_| alloc.allocate_extended(7).unwrap())
            .collect();
        assert_eq!(alloc.allocated_count(), 200);
        let mut seen = HashSet::new();
        for prefix in &prefixes {
            assert!(seen.insert(prefix.as_bytes().to_vec()), "duplicate prefix");
        }

        let mut groups = vec![Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for (i, prefix) in prefixes.into_iter().enumerate() {
            groups[i % 4].push(prefix);
        }
        let handles: Vec<_> = groups
            .into_iter()
            .map(|group| std::thread::spawn(move || drop(group)))
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }

        assert_eq!(alloc.allocated_count(), 0);
        assert_eq!(alloc.reserved_count(), 200);
        assert!(alloc.allocate_extended(7).is_err());
        alloc.release_dropped_prefixes();
        assert_eq!(alloc.reserved_count(), 0);
        let reused = alloc.allocate_extended(7).unwrap();
        assert_eq!(alloc.allocated_count(), 1);
        drop(reused);
        assert_eq!(alloc.allocated_count(), 0);
    }
}
