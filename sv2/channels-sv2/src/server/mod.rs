//! Sv2 channels - Mining Servers Abstraction.

pub mod error;
pub mod extended;
pub mod group;
pub mod jobs;
pub mod share_accounting;
pub mod standard;

use crate::target::bytes_to_hex;
use bitcoin::transaction::TxOut;
use core::fmt;

/// Longest prefix of a byte field, in bytes, that `Debug` hex-encodes.
const MAX_DISPLAY_BYTES: usize = 255;

/// Most items that `Debug` lists of a collection.
pub(crate) const MAX_DEBUG_ITEMS: usize = 16;

/// Most items that `Debug` lists of a collection with one entry per job: the active job and the
/// past jobs a channel keeps by default, which all go stale together.
pub(crate) const MAX_DEBUG_JOBS: usize = jobs::job_store::MAX_PAST_JOBS + 1;

/// Hex-encodes at most [`MAX_DISPLAY_BYTES`] bytes, followed by how many hex characters were left
/// out.
pub(crate) struct HexPrefix<'a>(pub(crate) &'a [u8]);

impl fmt::Debug for HexPrefix<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = self.0.len().min(MAX_DISPLAY_BYTES);
        f.write_str(&bytes_to_hex(&self.0[..shown]))?;
        let truncated = (self.0.len() - shown) * 2;
        if truncated > 0 {
            write!(f, "…<truncated {truncated} chars>")?;
        }
        Ok(())
    }
}

/// Lists at most as many items as its second field says, followed by how many items were left
/// out.
pub(crate) struct FirstItems<I>(pub(crate) I, pub(crate) usize);

impl<I> fmt::Debug for FirstItems<I>
where
    I: ExactSizeIterator + Clone,
    I::Item: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut list = f.debug_list();
        list.entries(self.0.clone().take(self.1));
        let truncated = self.0.len().saturating_sub(self.1);
        if truncated > 0 {
            list.entry(&format_args!("…<truncated {truncated} items>"));
        }
        list.finish()
    }
}

/// Formats a coinbase output with its script as a [`HexPrefix`].
pub(crate) struct DebugTxOut<'a>(pub(crate) &'a TxOut);

impl fmt::Debug for DebugTxOut<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TxOut")
            .field("value", &self.0.value)
            .field("script_pubkey", &HexPrefix(self.0.script_pubkey.as_bytes()))
            .finish()
    }
}
