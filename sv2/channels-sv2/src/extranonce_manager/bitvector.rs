extern crate alloc;

use alloc::vec::Vec;
use core::sync::atomic::Ordering;

// Some 32-bit targets, including the bare metal ones this crate builds for,
// have no 64-bit atomics.
#[cfg(target_has_atomic = "64")]
mod atomic_word {
    pub(super) use core::sync::atomic::AtomicU64 as AtomicWord;
    pub(super) type Word = u64;
    pub(super) const BITS: usize = 64;
    pub(super) const SHIFT: u32 = 6;
    pub(super) const MASK: usize = 63;
}

#[cfg(not(target_has_atomic = "64"))]
mod atomic_word {
    pub(super) use core::sync::atomic::AtomicU32 as AtomicWord;
    pub(super) type Word = u32;
    pub(super) const BITS: usize = 32;
    pub(super) const SHIFT: u32 = 5;
    pub(super) const MASK: usize = 31;
}

use atomic_word::{AtomicWord, Word, BITS as WORD_BITS, MASK as WORD_MASK, SHIFT as WORD_SHIFT};

/// A compact bit vector with one bit per local index.
///
/// Bits are packed into atomic words — each word holds 64 consecutive indexes
/// on targets with 64-bit atomics, or 32 otherwise. What a set bit means is up
/// to the owner: the allocator keeps one bitmap of the indexes that cannot be
/// allocated, and the others hold the indexes whose prefix was dropped.
///
/// ```text
///   words[0]               words[1]               words[2]  ...
///  ┌────────────────────┐ ┌────────────────────┐ ┌──────────────
///  │ consecutive indexes│ │                    │ │
///  │ (one atomic word)  │ │                    │ │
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
/// Every word is atomic, so `set` / `get` / `count_ones` /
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
/// - A word with every bit set means all indexes in that range are taken —
///   the scanner skips the entire word in one comparison.
/// - `trailing_zeros()` on the inverted word finds the first free index within
///   a word using a single CPU instruction (`TZCNT`/`BSF` on x86).
/// - `count_ones()` compiles to the hardware `POPCNT` instruction.
pub(crate) struct BitVector {
    /// Packed allocation bits. `words[i]` covers one word of consecutive indexes.
    words: Vec<AtomicWord>,
    /// Number of valid indexes tracked (= `max_channels`). May be less than
    /// `words.len() * WORD_BITS` when `max_channels` is not a multiple of the word size.
    capacity: usize,
}

impl BitVector {
    #[inline]
    pub(crate) fn new(capacity: usize) -> Self {
        let num_words = capacity.div_ceil(WORD_BITS);
        let mut words = Vec::with_capacity(num_words);
        for _ in 0..num_words {
            words.push(AtomicWord::new(0));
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
        let word = index >> WORD_SHIFT;
        let bit = index & WORD_MASK;
        (self.words[word].load(Ordering::Acquire) >> bit) & 1 == 1
    }

    /// Set or clear the bit at `index`.
    ///
    /// Takes `&self` because the underlying storage is atomic — this is what
    /// lets [`super::ExtranoncePrefix::drop`] set its bit through a
    /// `Weak<BitVector>` without `&mut` access.
    pub(crate) fn set(&self, index: usize, value: bool) {
        debug_assert!(index < self.capacity);
        let word = index >> WORD_SHIFT;
        let bit = index & WORD_MASK;
        let mask = (1 as Word) << bit;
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
            let word_idx = idx >> WORD_SHIFT;
            let word = self.words[word_idx].load(Ordering::Acquire);

            if word == Word::MAX {
                idx = (word_idx + 1) << WORD_SHIFT;
                continue;
            }

            let bit_offset = idx & WORD_MASK;
            let mask = Word::MAX << bit_offset;
            let zeros_masked = !word & mask;

            if zeros_masked != 0 {
                let first_zero = (word_idx << WORD_SHIFT) + zeros_masked.trailing_zeros() as usize;
                if first_zero < to && first_zero < self.capacity {
                    return Some(first_zero);
                }
            }

            idx = (word_idx + 1) << WORD_SHIFT;
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::sync::Arc;
    use std::thread;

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
    fn bitvector_bits_taken_from_another() {
        // two words, the second one partial
        let set_bits = |bv: &BitVector| (0..70).filter(|i| bv.get(*i)).collect::<Vec<_>>();
        let with_bits = |bits: &[usize]| {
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

    #[test]
    fn bitvector_capacity_boundaries() {
        for capacity in [0, 1, 31, 32, 33, 63, 64, 65, 127, 128, 129] {
            let bv = BitVector::new(capacity);
            assert_eq!(bv.capacity(), capacity);
            assert_eq!(bv.count_ones(), 0);

            if capacity == 0 {
                assert_eq!(bv.find_first_zero_in_range(0, 0), None);
                continue;
            }

            assert_eq!(bv.find_first_zero_in_range(0, capacity), Some(0));
            bv.set(0, true);
            bv.set(capacity - 1, true);
            assert!(bv.get(0));
            assert!(bv.get(capacity - 1));
            assert_eq!(bv.count_ones(), if capacity == 1 { 1 } else { 2 });

            if capacity > 1 {
                assert_eq!(bv.find_first_zero_in_range(0, capacity), Some(1));
            } else {
                assert_eq!(bv.find_first_zero_in_range(0, capacity), None);
            }

            for i in 0..capacity {
                bv.set(i, true);
            }
            assert_eq!(bv.count_ones(), capacity as u32);
            assert_eq!(bv.find_first_zero_in_range(0, capacity), None);

            bv.set(capacity - 1, false);
            assert_eq!(bv.find_first_zero_in_range(0, capacity), Some(capacity - 1));
        }
    }

    #[test]
    fn bitvector_empty_and_reversed_ranges() {
        let bv = BitVector::new(40);
        assert_eq!(bv.find_first_zero_in_range(5, 5), None);
        assert_eq!(bv.find_first_zero_in_range(10, 3), None);
        assert_eq!(bv.find_first_zero_in_range(0, 0), None);

        let bv = BitVector::new(WORD_BITS + 8);
        bv.set(WORD_BITS - 1, true);
        assert_eq!(
            bv.find_first_zero_in_range(WORD_BITS - 1, WORD_BITS + 8),
            Some(WORD_BITS)
        );
    }

    #[test]
    fn bitvector_concurrent_set_of_distinct_bits() {
        let bv = Arc::new(BitVector::new(128));
        let mut handles = Vec::new();
        for thread_id in 0..4 {
            let bv = Arc::clone(&bv);
            handles.push(thread::spawn(move || {
                for i in (thread_id..128).step_by(4) {
                    bv.set(i, true);
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(bv.count_ones(), 128);
        for i in 0..128 {
            assert!(bv.get(i));
        }
        assert_eq!(bv.find_first_zero_in_range(0, 128), None);
    }
}
