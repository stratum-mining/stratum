//! Worker-Specific Hashrate Tracking (extension_type=0x0002)
//!
//! This extension enables tracking of individual worker hashrates within aggregated extended channels
//! by appending TLV-encoded worker identity fields to SubmitSharesExtended messages.

use alloc::fmt;
use binary_sv2::Str0255Owned;

/// Maximum length for user identity in bytes as per the spec.
pub const MAX_USER_IDENTITY_LENGTH: usize = 32;

/// Extension type for Worker-Specific Hashrate Tracking
pub const EXTENSION_TYPE: u16 = 0x0002;

/// TLV field type for user identity within this extension
pub const FIELD_TYPE_USER_IDENTITY: u8 = 0x01;

/// UserIdentity for Worker-Specific Hashrate Tracking.
///
/// This structure represents a UserIdentity that can be appended to
/// `SubmitSharesExtended` messages via TLV encoding when the Worker-Specific Hashrate Tracking
/// extension (0x0002) is negotiated.
///
/// The UserIdentity is stored as printable ASCII bytes (`0x20..=0x7E`, max 32 bytes) to
/// match the TLV specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserIdentity {
    /// Validated printable ASCII bytes (max 32 bytes).
    ///
    /// The TLV Value field contains these raw bytes directly.
    pub(crate) user_identity: Str0255Owned,
}

impl UserIdentity {
    /// Creates a new UserIdentity from a string.
    pub fn new(user_identity: &str) -> Result<Self, &'static str> {
        Self::from_bytes(user_identity.as_bytes())
    }

    /// Creates a UserIdentity directly from raw bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() > MAX_USER_IDENTITY_LENGTH {
            return Err("UserIdentity exceeds 32 bytes");
        }
        let user_identity = Str0255Owned::try_from(bytes).map_err(|_| {
            "UserIdentity must contain only printable ASCII characters (0x20..=0x7E)"
        })?;
        Ok(Self { user_identity })
    }

    /// Returns the UserIdentity as a string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        self.user_identity.as_str()
    }

    /// Returns the raw bytes of the UserIdentity.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        self.user_identity.as_bytes()
    }

    /// Returns the length of the UserIdentity in bytes.
    #[inline]
    pub fn len(&self) -> usize {
        self.user_identity.len()
    }

    /// Returns true if the UserIdentity is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.user_identity.is_empty()
    }
}

impl fmt::Display for UserIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UserIdentity({})", self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_user_identity() {
        let msg = UserIdentity::new("Worker_001").unwrap();
        assert_eq!(msg.as_str(), "Worker_001");
        assert_eq!(msg.len(), 10);
    }

    #[test]
    fn test_user_identity_max_length() {
        let worker_name = "Worker_1234567890123456789012345";
        assert_eq!(worker_name.len(), MAX_USER_IDENTITY_LENGTH);

        let msg = UserIdentity::new(worker_name).unwrap();
        assert_eq!(msg.as_str(), worker_name);
        assert_eq!(msg.len(), 32);
    }

    #[test]
    fn test_user_identity_short() {
        let msg = UserIdentity::new("W1").unwrap();
        assert_eq!(msg.as_str(), "W1");
        assert_eq!(msg.len(), 2);
        assert!(!msg.is_empty());
    }

    #[test]
    fn test_user_identity_empty() {
        let msg = UserIdentity::new("").unwrap();
        assert!(msg.is_empty());
        assert_eq!(msg.len(), 0);
        assert_eq!(msg.as_str(), "");
    }

    #[test]
    fn test_user_identity_too_long() {
        let too_long = "x".repeat(33);
        let result = UserIdentity::new(&too_long);
        assert!(result.is_err());
    }

    #[test]
    fn test_user_identity_rejects_non_printable_ascii() {
        assert!(UserIdentity::new("Worker\n1").is_err());
        assert!(UserIdentity::new("Worker\t1").is_err());
        assert!(UserIdentity::new("Worker\r1").is_err());
        assert!(UserIdentity::new("Worker\x7f").is_err());
        assert!(UserIdentity::new("Worker_ü").is_err());
        assert!(UserIdentity::from_bytes(&[0x00]).is_err());
        assert!(UserIdentity::from_bytes(&[0x1F]).is_err());
        assert!(UserIdentity::from_bytes(&[0x7F]).is_err());
        assert!(UserIdentity::from_bytes(&[0x80]).is_err());
        assert!(UserIdentity::from_bytes(&[0xFF, 0xFE]).is_err());
        assert!(UserIdentity::from_bytes(&[0x20, 0x7E]).is_ok());
    }

    #[test]
    fn test_from_bytes() {
        let bytes = b"Worker_123";
        let identity = UserIdentity::from_bytes(bytes).unwrap();
        assert_eq!(identity.as_bytes(), bytes);
        assert_eq!(identity.len(), 10);
    }

    #[test]
    fn test_from_bytes_too_long() {
        let bytes = [b'x'; MAX_USER_IDENTITY_LENGTH + 1];
        let result = UserIdentity::from_bytes(&bytes);
        assert!(result.is_err());
    }

    #[test]
    fn test_display() {
        let identity = UserIdentity::new("TestWorker").unwrap();
        let display = alloc::format!("{}", identity);
        assert!(display.contains("TestWorker"));
    }
}
