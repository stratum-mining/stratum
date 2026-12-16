//! `Debug` summaries for values that hold a coinbase.
//!
//! A coinbase copied out of a `B064K` is up to 64 KiB. These helpers print its length and a
//! short prefix so `Debug` output stays bounded while a short byte string is still shown in full.

use bitcoin::transaction::TxOut;
use std::fmt;

/// Longest prefix, in bytes, that [`ByteSummary`] hex-encodes.
///
/// A shorter slice is hex-encoded in full.
pub(super) const MAX_DEBUG_BYTES: usize = 255;

/// Length and hex prefix of a byte string.
pub(super) struct ByteSummary<'a>(pub(super) &'a [u8]);

impl fmt::Debug for ByteSummary<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = self.0.len().min(MAX_DEBUG_BYTES);
        f.debug_struct("Bytes")
            .field("len", &self.0.len())
            .field("prefix", &HexPrefix(&self.0[..shown]))
            .field("truncated", &(self.0.len() - shown))
            .finish()
    }
}

/// Number of coinbase outputs and the sum of their values, without the scripts.
pub(super) struct CoinbaseOutputsSummary<'a>(pub(super) &'a [TxOut]);

impl fmt::Debug for CoinbaseOutputsSummary<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value_sum = self
            .0
            .iter()
            .map(|output| output.value.to_sat())
            .fold(0u64, u64::saturating_add);
        f.debug_struct("CoinbaseOutputs")
            .field("len", &self.0.len())
            .field("value_sum", &value_sum)
            .finish()
    }
}

/// How many entries a map contributes to `Debug`.
pub(super) struct EntryCount(pub(super) usize);

impl fmt::Debug for EntryCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.0;
        write!(f, "{count} entries")
    }
}

struct HexPrefix<'a>(&'a [u8]);

impl fmt::Debug for HexPrefix<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("\"")?;
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        f.write_str("\"")
    }
}
