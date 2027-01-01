extern crate alloc;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

/// Number of indexes whose bits one word holds.
const WORD_BITS: usize = usize::BITS as usize;

/// A compact bit vector with one bit per local index.
///
/// Bits are packed into atomic `usize` words — each word holds the bits of
/// [`WORD_BITS`] consecutive indexes. What a set bit means is up to the owner:
/// the allocator keeps one bitmap of the indexes that cannot be allocated, and
/// the others hold the indexes whose prefix was dropped.
///
/// A word is a `usize` because some 32-bit targets, microcontrollers among
/// them, have no wider atomic. The drawing shows a 64-bit target; on a 32-bit
/// one each word holds 32 indexes.
///
/// ```text
///   words[0]               words[1]               words[2]  ...
///  ┌────────────────────┐ ┌────────────────────┐ ┌──────────────
///  │ indexes 0..63      │ │ indexes 64..127    │ │ indexes 128..191
///  │ (64 bits per word) │ │                    │ │
///  └────────────────────┘ └────────────────────┘ └──────────────
/// ```
///
/// `capacity` is the actual number of valid indexes (i.e. `max_channels`).
/// Because the storage is rounded up to a whole number of words, the
/// last word may contain trailing bits beyond `capacity` — these are
/// never set and are excluded from search results.
///
/// # Concurrency
///
/// Every word is an [`AtomicUsize`], so `set` / `get` / `count_ones` /
/// `find_first_zero_in_range` take `&self`. This is what allows the
/// [`super::ExtranoncePrefix`] to be held behind a `Weak<BitVector>` and to
/// set its own bit from inside its `Drop` impl without holding any mutex.
///
/// Concurrent `set` calls on different words are fully parallel. Concurrent
/// `set` calls targeting the same word are serialized at the CPU cache-line
/// level (via `fetch_or` / `fetch_and`) without ever touching the OS
/// scheduler.
///
/// Word-level operations allow bulk checks:
/// - A word equal to `usize::MAX` means all the indexes in that range are taken —
///   the scanner skips the entire word in one comparison.
/// - `trailing_zeros()` on the inverted word finds the first free index within
///   a word, in a single CPU instruction where the target has one
///   (`TZCNT`/`BSF` on x86).
/// - `count_ones()` counts the taken indexes of a word, also in a single
///   instruction where the target has one (`POPCNT` on x86).
pub(crate) struct BitVector {
    /// Packed allocation bits. `words[i]` covers indexes
    /// `i * WORD_BITS .. (i + 1) * WORD_BITS`.
    words: Vec<AtomicUsize>,
    /// Number of valid indexes tracked (= `max_channels`). May be less than
    /// `words.len() * WORD_BITS` when `max_channels` is not a multiple of
    /// [`WORD_BITS`].
    capacity: usize,
}

impl BitVector {
    #[inline]
    pub(crate) fn new(capacity: usize) -> Self {
        let num_words = capacity.div_ceil(WORD_BITS);
        let mut words = Vec::with_capacity(num_words);
        for _ in 0..num_words {
            words.push(AtomicUsize::new(0));
        }
        Self { words, capacity }
    }

    #[inline]
    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    #[cfg(test)]
    pub(crate) fn get(&self, index: usize) -> bool {
        debug_assert!(index < self.capacity);
        let word = index / WORD_BITS;
        let bit = index % WORD_BITS;
        (self.words[word].load(Ordering::Acquire) >> bit) & 1 == 1
    }

    /// Set or clear the bit at `index`.
    ///
    /// Takes `&self` because the underlying storage is atomic — this is what
    /// lets [`super::ExtranoncePrefix::drop`] set its bit through a
    /// `Weak<BitVector>` without `&mut` access.
    pub(crate) fn set(&self, index: usize, value: bool) {
        debug_assert!(index < self.capacity);
        let word = index / WORD_BITS;
        let bit = index % WORD_BITS;
        let mask = 1usize << bit;
        if value {
            self.words[word].fetch_or(mask, Ordering::AcqRel);
        } else {
            self.words[word].fetch_and(!mask, Ordering::AcqRel);
        }
    }

    /// Clear every bit that is set in `other`, and clear `other`.
    ///
    /// A bit set in `other` while this runs is either taken along or left set in `other` for
    /// the next call, never lost.
    pub(crate) fn clear_bits_taken_from(&self, other: &BitVector) {
        debug_assert_eq!(self.capacity, other.capacity);
        for (word, other_word) in self.words.iter().zip(&other.words) {
            let taken = other_word.swap(0, Ordering::AcqRel);
            if taken != 0 {
                word.fetch_and(!taken, Ordering::AcqRel);
            }
        }
    }

    /// Set every bit that is set in `other`, and clear `other`.
    ///
    /// A bit set in `other` while this runs is either taken along or left set in `other` for
    /// the next call, never lost.
    pub(crate) fn set_bits_taken_from(&self, other: &BitVector) {
        debug_assert_eq!(self.capacity, other.capacity);
        for (word, other_word) in self.words.iter().zip(&other.words) {
            let taken = other_word.swap(0, Ordering::AcqRel);
            if taken != 0 {
                word.fetch_or(taken, Ordering::AcqRel);
            }
        }
    }

    /// Number of set bits across the whole bitmap.
    #[inline]
    pub(crate) fn count_ones(&self) -> u32 {
        self.words
            .iter()
            .map(|w| w.load(Ordering::Acquire).count_ones())
            .sum()
    }

    /// Find the first zero bit in `[from, to)`, skipping fully-set words.
    /// Returns `None` if every bit in the range is set.
    pub(crate) fn find_first_zero_in_range(&self, from: usize, to: usize) -> Option<usize> {
        if from >= to {
            return None;
        }

        let mut idx = from;
        while idx < to {
            let word_idx = idx / WORD_BITS;
            let word = self.words[word_idx].load(Ordering::Acquire);

            if word == usize::MAX {
                idx = next_word_start(word_idx)?;
                continue;
            }

            let bit_offset = idx % WORD_BITS;
            let mask = usize::MAX << bit_offset;
            let zeros_masked = !word & mask;

            if zeros_masked != 0 {
                let first_zero = word_idx * WORD_BITS + zeros_masked.trailing_zeros() as usize;
                if first_zero < to && first_zero < self.capacity {
                    return Some(first_zero);
                }
            }

            idx = next_word_start(word_idx)?;
        }

        None
    }
}

/// Index of the first bit of the word after `word_idx`, or `None` when no
/// `usize` can hold it, which makes `word_idx` the last word there can be.
fn next_word_start(word_idx: usize) -> Option<usize> {
    word_idx.checked_add(1)?.checked_mul(WORD_BITS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitvector_basic() {
        let bv = BitVector::new(128);
        assert_eq!(bv.capacity(), 128);
        assert!(!bv.get(0));

        bv.set(0, true);
        assert!(bv.get(0));

        bv.set(0, false);
        assert!(!bv.get(0));
    }

    #[test]
    fn bitvector_count_ones() {
        let bv = BitVector::new(256);
        assert_eq!(bv.count_ones(), 0);

        for i in (0..256).step_by(2) {
            bv.set(i, true);
        }
        assert_eq!(bv.count_ones(), 128);
    }

    #[test]
    fn bitvector_find_zero_skips_full_words() {
        let bv = BitVector::new(192);
        for i in 0..128 {
            bv.set(i, true);
        }
        let found = bv.find_first_zero_in_range(0, 192);
        assert_eq!(found, Some(128));
    }

    #[test]
    fn bitvector_find_zero_partial_range() {
        let bv = BitVector::new(64);
        bv.set(3, true);
        bv.set(4, true);

        assert_eq!(bv.find_first_zero_in_range(3, 10), Some(5));
        assert_eq!(bv.find_first_zero_in_range(0, 3), Some(0));
    }

    #[test]
    fn bitvector_find_zero_all_set() {
        let bv = BitVector::new(64);
        for i in 0..64 {
            bv.set(i, true);
        }
        assert_eq!(bv.find_first_zero_in_range(0, 64), None);
    }

    #[test]
    fn bitvector_non_multiple_of_64() {
        let bv = BitVector::new(100);
        assert_eq!(bv.capacity(), 100);

        for i in 0..100 {
            bv.set(i, true);
        }
        assert_eq!(bv.count_ones(), 100);
        assert_eq!(bv.find_first_zero_in_range(0, 100), None);

        bv.set(99, false);
        assert_eq!(bv.find_first_zero_in_range(0, 100), Some(99));
    }

    #[test]
    fn bitvector_next_word_start_stops_at_last_word() {
        let last_word = usize::MAX / WORD_BITS;
        assert_eq!(next_word_start(0), Some(WORD_BITS));
        assert_eq!(next_word_start(last_word - 1), Some(last_word * WORD_BITS));
        assert_eq!(next_word_start(last_word), None);
        assert_eq!(next_word_start(usize::MAX), None);
    }

    #[test]
    fn bitvector_bits_taken_from_another() {
        let set_bits = |bv: &BitVector| (0..70).filter(|i| bv.get(*i)).collect::<Vec<_>>();
        let with_bits = |bits: &[usize]| {
            // more than one word, the last one partial
            let bv = BitVector::new(70);
            bits.iter().for_each(|i| bv.set(*i, true));
            bv
        };

        let bv = with_bits(&[0, 5, 63, 64, 69]);
        let other = with_bits(&[5, 64, 68]);
        bv.clear_bits_taken_from(&other);
        assert_eq!(set_bits(&bv), [0, 63, 69]);
        assert_eq!(other.count_ones(), 0);

        let other = with_bits(&[1, 63, 68]);
        bv.set_bits_taken_from(&other);
        assert_eq!(set_bits(&bv), [0, 1, 63, 68, 69]);
        assert_eq!(other.count_ones(), 0);
    }
}
