//! # Stratum V2 Channels
//!
//! `channels_sv2` provides primitives and abstractions for Stratum V2 (Sv2) Channels.
//!
//! This crate implements the core channel management functionality for both mining clients and
//! servers, including standard, extended, and group channels, and share accounting mechanisms.
//!
//! ## Features
//!
//! - Channel primitives for SV2 mining protocol
//! - Channel management for mining servers and clients
//! - Standard, extended, and group channel support
//! - Share accounting
//! - Server-side job lifecycle management
//! - [`client`] module is `no_std` compatible. To enable it build the crate with `no_std` feature.
#![cfg_attr(feature = "no_std", no_std)]

pub mod extranonce_manager;
pub use extranonce_manager::MAX_EXTRANONCE_LEN;

/// Version rolling mask as per [BIP323](https://github.com/bitcoin/bips/blob/master/bip-0323.mediawiki):
/// only these general-purpose bits may differ between a job's advertised version and a share's
/// version. All other bits of a share's version must match the job's version exactly.
pub const VERSION_ROLLING_MASK: u32 = 0x1fffffe0;

/// Mirrors Bitcoin Core's `MAX_FUTURE_BLOCK_TIME` (`src/chain.h`): a block timestamp more than
/// 2 hours in the future is consensus-invalid.
///
/// Share validation has separate bounds by side: client channels use the referenced job's
/// `ntime_start + MAX_FUTURE_BLOCK_TIME` because they have no wall clock, while server channels
/// enforce `share.ntime <= current_unix_time + MAX_FUTURE_BLOCK_TIME`. Server channels fall back
/// to the referenced job's `ntime_start` only if the process clock is unavailable. The lower bound
/// remains the referenced job's `ntime_start` on both sides. The Sv2 spec imposes no protocol-level
/// upper bound on `ntime`; consensus and local server policy determine the validation tolerance.
pub const MAX_FUTURE_BLOCK_TIME: u32 = 2 * 60 * 60;

/// Returns the server's current Unix timestamp, or `None` if the clock is unavailable.
#[cfg(not(feature = "no_std"))]
pub(crate) fn server_unix_time() -> Option<u32> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| u32::try_from(duration.as_secs()).ok())
}

/// Upper bound for a server share's `ntime`.
///
/// Server channels use the current wall-clock time when it is available. They retain the
/// job-start anchor only as a fallback when the process clock cannot provide a Unix timestamp.
#[cfg(not(feature = "no_std"))]
pub(crate) fn server_ntime_upper_bound(job_ntime_start: u32, now: Option<u32>) -> u32 {
    now.unwrap_or(job_ntime_start)
        .saturating_add(MAX_FUTURE_BLOCK_TIME)
}

/// Maximum size, in bytes, of a coinbase transaction `scriptSig`, as mandated by Bitcoin
/// consensus rules.
///
/// It also keeps the `scriptSig` length prefix at one byte: CompactSize only switches from a
/// 1-byte to a 3-byte encoding at 253, so the coinbase prefix/suffix split indexes can count the
/// length prefix as a single byte.
pub const MAX_SCRIPT_SIG_SIZE: usize = 100;

/// Worst-case chain-tip lifetime, in minutes, assumed when bounding the accepted-share dedup
/// cache (`seen_shares`).
///
/// `seen_shares` only needs to hold shares for the lifetime of one chain tip (it is flushed
/// whenever the tip's `prev_hash` changes), and 10 hours is far beyond any realistic block
/// interval, so the resulting cap is unreachable by a well-behaved channel.
pub const WORST_CASE_TIP_MINUTES: u64 = 600;

/// Safety margin applied on top of the expected share rate when bounding the accepted-share
/// dedup cache (`seen_shares`).
///
/// Poisson variance over thousands of expected shares is ~√N, so a 2× factor is already
/// generous; its real job is covering the window before vardiff converges.
pub const SEEN_SHARES_MARGIN: u64 = 2;

/// Lower clamp applied to the seen-shares budget derived by [`seen_shares_budget`].
///
/// Keeps duplicate detection meaningful when the configured expected rate is absurdly low:
/// 4 096 hashes ≈ 0.3 MB measured (the backing `HashSet` rounds up to 8 192 slots). Without
/// it, a tiny derived budget would close a legitimate server channel after a handful of
/// accepted shares.
pub const MIN_SEEN_SHARES_CAP: usize = 4_096;

/// Upper clamp on the seen-shares budget derived by [`seen_shares_budget`], in hashes.
///
/// Backstops absurd expected-rate configuration, so that no single server channel's dedup cache
/// can be sized past a few tens of MB. Client channels do not use this: they bound their cache
/// at the far smaller [`client::MAX_SEEN_SHARES`], see there for why.
pub const MAX_SEEN_SHARES_CAP: usize = 1 << 20;

/// Returns the maximum number of accepted-share hashes retained for duplicate detection, given
/// the channel's expected share rate:
///
/// ```text
/// budget = clamp(expected_shares_per_minute × WORST_CASE_TIP_MINUTES × SEEN_SHARES_MARGIN,
///                MIN_SEEN_SHARES_CAP, MAX_SEEN_SHARES_CAP)
/// ```
///
/// Sustaining more than [`SEEN_SHARES_MARGIN`]× the expected rate for
/// [`WORST_CASE_TIP_MINUTES`] straight means the share rate has far outrun the channel's
/// configured expectation with no tip transition in between — not a state to accommodate.
/// This assumes mainnet-like block cadence: on networks where a tip can stay pinned past ~20
/// hours (regtest, an idle CI chain), an honest channel can walk into the budget, so such
/// setups should raise the configured rate or treat the resulting channel closure as expected.
///
/// Worst-case per-channel memory (measured, not payload-only: the backing `HashSet` rounds its
/// capacity to a power of two at ~7/8 load and transiently doubles while rehashing): at the
/// default-ish 6 shares/min the budget is 7 200 hashes ≈ 0.5 MB per channel; at 100 shares/min,
/// 120 000 hashes ≈ 9 MB steady and ~15 MB peak through the last rehash. The result is clamped
/// into [[`MIN_SEEN_SHARES_CAP`], [`MAX_SEEN_SHARES_CAP`]] so that a degenerate expected rate
/// can neither disable dedup nor unbound memory.
///
/// Only server channels derive a budget: they have a pool-configured expected rate, and the
/// budget is load-bearing there (validation fails once it is hit, signalling the embedding
/// application to close the channel), so it must be unreachable for any honest rate. Client
/// channels bound `seen_shares` at the flat [`client::MAX_SEEN_SHARES`] and evict oldest-first;
/// see [`client::share_accounting::ShareAccounting`] for why they need no derivation.
pub fn seen_shares_budget(expected_shares_per_minute: f64) -> usize {
    // `as usize` saturates on overflow/NaN, and the margin factor makes truncation irrelevant
    ((expected_shares_per_minute * (WORST_CASE_TIP_MINUTES * SEEN_SHARES_MARGIN) as f64) as usize)
        .clamp(MIN_SEEN_SHARES_CAP, MAX_SEEN_SHARES_CAP)
}

#[cfg(not(feature = "no_std"))]
pub mod server;

#[cfg(not(feature = "no_std"))]
pub mod outputs;

pub mod bip141;
pub mod chain_tip;
pub mod client;
pub mod merkle_root;
pub mod target;

#[cfg(not(feature = "no_std"))]
pub mod vardiff;

#[cfg(not(feature = "no_std"))]
pub use vardiff::{classic::VardiffState, Vardiff};

#[cfg(all(test, not(feature = "no_std")))]
mod test {
    use super::*;

    #[test]
    fn server_ntime_bound_uses_clock_instead_of_job_start() {
        let now = 1_800_000_000;

        // A job-start ahead of the clock must not expand the server upper bound.
        let ahead = now + 2 * 60 * 60;
        assert_eq!(
            server_ntime_upper_bound(ahead, Some(now)),
            now + MAX_FUTURE_BLOCK_TIME
        );

        // A job-start behind the clock must not lower the server upper bound.
        let behind = now - 3 * 60 * 60;
        assert_eq!(
            server_ntime_upper_bound(behind, Some(now)),
            now + MAX_FUTURE_BLOCK_TIME
        );
    }

    #[test]
    fn server_ntime_bound_falls_back_without_clock() {
        let job_ntime_start = 1_800_000_000;
        assert_eq!(
            server_ntime_upper_bound(job_ntime_start, None),
            job_ntime_start + MAX_FUTURE_BLOCK_TIME
        );
    }
}
