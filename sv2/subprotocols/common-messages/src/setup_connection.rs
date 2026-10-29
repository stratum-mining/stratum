use crate::{
    SV2_JOB_DECLARATION_PROTOCOL_DISCRIMINANT, SV2_MINING_PROTOCOL_DISCRIMINANT,
    SV2_TEMPLATE_DISTRIBUTION_PROTOCOL_DISCRIMINANT,
};
use alloc::{fmt, vec::Vec};
use binary_sv2::{
    self,
    decodable::{DecodableField, FieldMarker},
    Deserialize, GetSize, Serialize, Str0255,
};
use core::convert::TryInto;

/// Used by downstream to initiate a Stratum V2 connection with an upstream role.
///
/// This is usually the first message sent by a downstream role on a newly opened connection,
/// after completing the handshake process.
///
/// Downstreams that do not wish to provide telemetry data to the upstream role **should** set
/// [`SetupConnection::device_id`] to an empty string. However, they **must** set
/// [`SetupConnection::vendor`] to a string describing the manufacturer/developer and firmware
/// version and **should** set [`SetupConnection::hardware_version`] to a string describing, at
/// least, the particular hardware/software package in use.
///
/// A valid response to this message from the upstream role can either be [`SetupConnectionSuccess`]
/// or [`SetupConnectionError`] message.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct SetupConnection<'decoder> {
    /// Protocol to be used for the connection.
    pub protocol: Protocol,
    /// The minimum protocol version supported.
    ///
    /// Currently must be set to 2.
    pub min_version: u16,
    /// The maximum protocol version supported.
    ///
    /// Currently must be set to 2.
    pub max_version: u16,
    /// Flags indicating optional protocol features supported by the downstream.
    ///
    /// Each [`SetupConnection::protocol`] value has it's own flags.
    pub flags: u32,
    /// ASCII representation of the connection hostname or IP address.
    pub endpoint_host: Str0255<'decoder>,
    /// Connection port value.
    pub endpoint_port: u16,
    /// Device vendor name.
    pub vendor: Str0255<'decoder>,
    /// Device hardware version.
    pub hardware_version: Str0255<'decoder>,
    /// Device firmware version.
    pub firmware: Str0255<'decoder>,
    /// Device identifier.
    pub device_id: Str0255<'decoder>,
}

impl fmt::Display for SetupConnection<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SetupConnection(protocol: {}, min_version: {}, max_version: {}, flags: 0x{:08x}, endpoint_host: {}, endpoint_port: {}, vendor: {}, hardware_version: {}, firmware: {}, device_id: {})",
            u8::from(self.protocol),
            self.min_version,
            self.max_version,
            self.flags,
            self.endpoint_host.as_str(),
            self.endpoint_port,
            self.vendor.as_str(),
            self.hardware_version.as_str(),
            self.firmware.as_str(),
            self.device_id.as_str()
        )
    }
}

impl fmt::Display for SetupConnectionOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SetupConnection(protocol: {}, min_version: {}, max_version: {}, flags: 0x{:08x}, endpoint_host: {}, endpoint_port: {}, vendor: {}, hardware_version: {}, firmware: {}, device_id: {})",
            u8::from(self.protocol),
            self.min_version,
            self.max_version,
            self.flags,
            self.endpoint_host.as_str(),
            self.endpoint_port,
            self.vendor.as_str(),
            self.hardware_version.as_str(),
            self.firmware.as_str(),
            self.device_id.as_str()
        )
    }
}

impl SetupConnection<'_> {
    /// Set the flag to indicate that the downstream requires a standard job
    pub fn set_requires_standard_job(&mut self) {
        self.flags |= 0b_0000_0000_0000_0000_0000_0000_0000_0001;
    }

    /// Set a flag to indicate that the JDC allows [`Full Template`] mode.
    ///
    /// [`Full Template`]: https://github.com/stratum-mining/sv2-spec/blob/main/06-Job-Declaration-Protocol.md#632-full-template-mode
    pub fn allow_full_template_mode(&mut self) {
        self.flags |= 0b_0000_0000_0000_0000_0000_0000_0000_0001;
    }

    /// Check if passed flags support self flag.
    ///
    /// Always `false` for a protocol that defines no flags, and for [`Protocol::Unknown`].
    pub fn check_flags(protocol: Protocol, available_flags: u32, required_flags: u32) -> bool {
        match protocol {
            // [0] [0] -> true
            // [0] [1] -> false
            // [1] [1] -> true
            // [0] [1] -> false
            Protocol::MiningProtocol => {
                // Evaluates protocol requirements based on flag bits.
                //
                // Checks whether `required_flags` satisfies the work selection and version
                // rolling requirements set in `available_flags`. Each requirement is read from
                // its own bit (`REQUIRES_WORK_SELECTION` is bit 1, `REQUIRES_VERSION_ROLLING`
                // is bit 2), so other bits such as `REQUIRES_STANDARD_JOBS` do not affect the
                // result.
                //
                // Returns `true` if:
                // - The work selection requirement is satisfied or not needed.
                // - The version rolling requirement is satisfied or not needed.
                //
                // Otherwise, returns `false`.
                let requires_work_selection_passed = has_work_selection(required_flags);
                let requires_version_rolling_passed = has_version_rolling(required_flags);

                let requires_work_selection_self = has_work_selection(available_flags);
                let requires_version_rolling_self = has_version_rolling(available_flags);

                let work_selection =
                    !requires_work_selection_self || requires_work_selection_passed;
                let version_rolling =
                    !requires_version_rolling_self || requires_version_rolling_passed;

                work_selection && version_rolling
            }
            Protocol::JobDeclarationProtocol => {
                // Determines if asynchronous job mining is required based on flag bits.
                //
                // Reverses the bits of `available_flags` and `required_flags`, extracts the 31st
                // bit from each, and evaluates if the condition is met using these
                // bits. Returns `true` or `false` based on:
                // - False if `full_template_mode_required_self` is true and
                //   `allow_full_teamplate_mode_passed` is false.
                // - True otherwise.
                //
                // TODO: Simplify this code by removing the `reverse_bits` function and
                // using bitwise operations directly. i.e., try to use `&` and `|` to
                // combine the bits instead of reversing them.
                let available = available_flags.reverse_bits();
                let required = required_flags.reverse_bits();

                let allow_full_teamplate_mode_passed = (required >> 31) & 1 > 0;
                let full_template_mode_required_self = (available >> 31) & 1 > 0;

                match (
                    full_template_mode_required_self,
                    allow_full_teamplate_mode_passed,
                ) {
                    (true, true) => true,
                    (true, false) => false,
                    (false, true) => true,
                    (false, false) => true,
                }
            }
            Protocol::TemplateDistributionProtocol | Protocol::Unknown(_) => {
                // Template Distribution defines no flags, and the flags of an unknown protocol
                // cannot be interpreted.
                false
            }
        }
    }

    /// Check whether received versions are supported.
    ///
    /// If the versions are not supported, return `None` otherwise return the biggest version
    /// available
    pub fn get_version(&self, min_version: u16, max_version: u16) -> Option<u16> {
        if self.min_version > max_version || min_version > self.max_version {
            None
        } else {
            Some(self.max_version.min(max_version))
        }
    }

    /// Checks whether passed flags indicate that the downstream requires standard job.
    pub fn requires_standard_job(&self) -> bool {
        has_requires_std_job(self.flags)
    }
}

impl SetupConnectionOwned {
    /// Set the flag to indicate that the downstream requires a standard job.
    pub fn set_requires_standard_job(&mut self) {
        self.flags |= 0b_0000_0000_0000_0000_0000_0000_0000_0001;
    }

    /// Set a flag to indicate that the JDC allows [`Full Template`] mode.
    ///
    /// [`Full Template`]: https://github.com/stratum-mining/sv2-spec/blob/main/06-Job-Declaration-Protocol.md#632-full-template-mode
    pub fn allow_full_template_mode(&mut self) {
        self.flags |= 0b_0000_0000_0000_0000_0000_0000_0000_0001;
    }

    /// Check if passed flags support self flag.
    ///
    /// Always `false` for a protocol that defines no flags, and for [`Protocol::Unknown`].
    pub fn check_flags(protocol: Protocol, available_flags: u32, required_flags: u32) -> bool {
        SetupConnection::check_flags(protocol, available_flags, required_flags)
    }

    /// Check whether received versions are supported.
    ///
    /// If the versions are not supported, return `None` otherwise return the biggest version
    /// available
    pub fn get_version(&self, min_version: u16, max_version: u16) -> Option<u16> {
        if self.min_version > max_version || min_version > self.max_version {
            None
        } else {
            Some(self.max_version.min(max_version))
        }
    }

    /// Checks whether passed flags indicate that the downstream requires standard job.
    pub fn requires_standard_job(&self) -> bool {
        has_requires_std_job(self.flags)
    }
}

/// Helper function to check if `REQUIRES_STANDARD_JOBS` bit flag present.
pub fn has_requires_std_job(flags: u32) -> bool {
    let flags = flags.reverse_bits();
    let flag = flags >> 31;
    flag != 0
}

/// Helper function to check if `REQUIRES_VERSION_ROLLING` bit flag present.
pub fn has_version_rolling(flags: u32) -> bool {
    let flags = flags.reverse_bits();
    let flags = flags << 2;
    let flag = flags >> 31;
    flag != 0
}

/// Helper function to check if `REQUIRES_WORK_SELECTION` bit flag present.
pub fn has_work_selection(flags: u32) -> bool {
    let flags = flags.reverse_bits();
    let flags = flags << 1;
    let flag = flags >> 31;
    flag != 0
}

/// Helper function to check if `DECLARE_TX_DATA` bit flag present.
pub fn has_declare_tx_data(flags: u32) -> bool {
    flags & 0b1 != 0
}

/// Message used by an upstream role to accept a connection setup request from a downstream role.
///
/// This message is sent in response to a [`SetupConnection`] message.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Copy)]

pub struct SetupConnectionSuccess {
    /// Selected version based on the [`SetupConnection::min_version`] and
    /// [`SetupConnection::max_version`] sent by the downstream role.
    ///
    /// This version will be used on the connection for the rest of its life.
    pub used_version: u16,
    /// Flags indicating optional protocol features supported by the upstream.
    ///
    /// The downstream is required to verify this set of flags and act accordingly.
    ///
    /// Each [`SetupConnection::protocol`] field has its own values/flags.
    pub flags: u32,
}

impl SetupConnectionSuccess {
    pub fn into_owned(self) -> SetupConnectionSuccessOwned {
        SetupConnectionSuccessOwned {
            used_version: self.used_version,
            flags: self.flags,
        }
    }

    pub fn as_owned(&self) -> SetupConnectionSuccessOwned {
        (*self).into_owned()
    }
}

/// Owned alias for [`SetupConnectionSuccess`] because the message has no borrowed fields.
pub type SetupConnectionSuccessOwned = SetupConnectionSuccess;

impl fmt::Display for SetupConnectionSuccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SetupConnectionSuccess(used_version: {}, flags: 0x{:08x})",
            self.used_version, self.flags
        )
    }
}

/// Message used by an upstream role to reject a connection setup request from a downstream role.
///
/// This message is sent in response to a [`SetupConnection`] message.
///
/// The connection setup process could fail because of protocol version negotiation. In order to
/// allow a downstream to determine the set of available features for a given upstream (e.g. for
/// proxies which dynamically switch between different pools and need to be aware of supported
/// options), downstream should send a [`SetupConnection`] message with all flags set and examine
/// the (potentially) resulting [`SetupConnectionError`] message’s flags field.
///
/// The upstream must provide the full set of flags which it does not support in each
/// [`SetupConnectionError`] message and must consistently support the same set of flags across all
/// servers on the same hostname and port number.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct SetupConnectionError<'decoder> {
    /// Unsupported feature flags.
    ///
    /// In case `error_code` is `unsupported-feature-flags`, this field is used to indicate which
    /// flag is causing an error, otherwise it will be set to 0.
    pub flags: u32,
    /// Reason for setup connection error.
    ///
    /// Possible error codes:
    /// - unsupported-feature-flags
    /// - unsupported-protocol
    /// - missing-declare-tx-data-flag
    pub error_code: Str0255<'decoder>,
}

impl fmt::Display for SetupConnectionError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SetupConnectionError(flags: 0x{:08x}, error_code: {})",
            self.flags,
            self.error_code.as_str()
        )
    }
}

impl fmt::Display for SetupConnectionErrorOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SetupConnectionError(flags: 0x{:08x}, error_code: {})",
            self.flags,
            self.error_code.as_str()
        )
    }
}

/// This enum has a list of the different Stratum V2 subprotocols.
///
/// Every `u8` converts to a `Protocol`: a value with no subprotocol assigned becomes
/// [`Protocol::Unknown`]. To tell whether a value is assigned, match on that variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// Mining protocol.
    MiningProtocol,
    /// Job declaration protocol.
    JobDeclarationProtocol,
    /// Template distribution protocol.
    TemplateDistributionProtocol,
    /// A value this crate assigns no subprotocol to, kept as received.
    ///
    /// Decoding and [`From<u8>`] never put the value of one of the other variants here. Build
    /// it with [`Protocol::from`]: `Unknown(0)` built by hand is not equal to
    /// [`Protocol::MiningProtocol`], yet encodes to the same byte.
    Unknown(u8),
}

impl From<u8> for Protocol {
    fn from(value: u8) -> Self {
        match value {
            SV2_MINING_PROTOCOL_DISCRIMINANT => Protocol::MiningProtocol,
            SV2_JOB_DECLARATION_PROTOCOL_DISCRIMINANT => Protocol::JobDeclarationProtocol,
            SV2_TEMPLATE_DISTRIBUTION_PROTOCOL_DISCRIMINANT => {
                Protocol::TemplateDistributionProtocol
            }
            value => Protocol::Unknown(value),
        }
    }
}

impl From<Protocol> for u8 {
    fn from(protocol: Protocol) -> Self {
        match protocol {
            Protocol::MiningProtocol => SV2_MINING_PROTOCOL_DISCRIMINANT,
            Protocol::JobDeclarationProtocol => SV2_JOB_DECLARATION_PROTOCOL_DISCRIMINANT,
            Protocol::TemplateDistributionProtocol => {
                SV2_TEMPLATE_DISTRIBUTION_PROTOCOL_DISCRIMINANT
            }
            Protocol::Unknown(value) => value,
        }
    }
}

impl From<Protocol> for binary_sv2::encodable::EncodableField<'_> {
    fn from(v: Protocol) -> Self {
        u8::from(v).into()
    }
}

impl<'decoder> binary_sv2::Decodable<'decoder> for Protocol {
    fn get_structure(
        _: &[u8],
    ) -> core::result::Result<alloc::vec::Vec<FieldMarker>, binary_sv2::Error> {
        let field: FieldMarker = (0_u8).into();
        Ok(alloc::vec![field])
    }
    fn from_decoded_fields(
        mut v: alloc::vec::Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        let val = v.pop().ok_or(binary_sv2::Error::NoDecodableFieldPassed)?;
        let val: u8 = val.try_into()?;
        Ok(val.into())
    }
}

impl GetSize for Protocol {
    fn get_size(&self) -> usize {
        1
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use alloc::vec;
    use core::convert::TryInto;

    #[test]
    fn test_parsing_an_empty_bytes_vec() {
        let mut data = vec![];
        let result = SetupConnection::from_bytes(&mut data);

        assert!(result.is_err());

        match result {
            Err(binary_sv2::Error::ReadError(0, 1)) => (),
            Err(e) => panic!("Expected ReadError(0, 1), got {:?}", e),
            Ok(_) => panic!("Expected error, got Ok"),
        }
    }

    #[test]
    fn test_protocol_u8_round_trip() {
        assert_eq!(Protocol::from(0), Protocol::MiningProtocol);
        assert_eq!(Protocol::from(1), Protocol::JobDeclarationProtocol);
        assert_eq!(Protocol::from(2), Protocol::TemplateDistributionProtocol);
        for value in 3..=u8::MAX {
            assert_eq!(Protocol::from(value), Protocol::Unknown(value));
        }
        for value in 0..=u8::MAX {
            assert_eq!(u8::from(Protocol::from(value)), value);
        }
    }

    #[test]
    fn test_unknown_protocol_decodes_and_encodes_back() {
        let mut bytes = vec![3, 2, 0, 2, 0, 1, 0, 0, 0];
        bytes.extend([4, b'p', b'o', b'o', b'l']);
        bytes.extend(3333u16.to_le_bytes());
        bytes.extend([1, b'v', 1, b'h', 1, b'f', 0]);
        let expected = bytes.clone();

        let msg = SetupConnection::from_bytes(&mut bytes).unwrap();
        assert_eq!(msg.protocol, Protocol::Unknown(3));
        assert_eq!((msg.min_version, msg.max_version, msg.flags), (2, 2, 1));
        assert_eq!(msg.endpoint_port, 3333);

        assert_eq!(binary_sv2::to_bytes(msg).unwrap(), expected);
    }

    #[test]
    fn test_check_flags_unknown_protocol() {
        assert!(!SetupConnection::check_flags(Protocol::Unknown(3), 0, 0));
    }

    #[test]
    fn test_check_flag() {
        let protocol = crate::Protocol::MiningProtocol;
        let flag_available = 0b_0000_0000_0000_0000_0000_0000_0000_0000;
        let flag_required = 0b_0000_0000_0000_0000_0000_0000_0000_0001;
        assert!(SetupConnection::check_flags(
            protocol,
            flag_available,
            flag_required
        ));

        let protocol = crate::Protocol::JobDeclarationProtocol;

        let available_flags = 0b_1000_0000_0000_0000_0000_0000_0000_0000;
        let required_flags = 0b_1000_0000_0000_0000_0000_0000_0000_0000;
        assert!(SetupConnection::check_flags(
            protocol,
            available_flags,
            required_flags
        ));
    }

    #[test]
    fn test_check_flags_mining_reads_single_bits() {
        let protocol = crate::Protocol::MiningProtocol;
        let standard_job = 0b_0000_0000_0000_0000_0000_0000_0000_0001;
        let work_selection = 0b_0000_0000_0000_0000_0000_0000_0000_0010;
        let version_rolling = 0b_0000_0000_0000_0000_0000_0000_0000_0100;

        // REQUIRES_STANDARD_JOBS alone sets no work selection or version rolling requirement.
        assert!(SetupConnection::check_flags(protocol, standard_job, 0));
        assert!(SetupConnection::check_flags(protocol, 0, standard_job));

        // Work selection required but not offered.
        assert!(!SetupConnection::check_flags(protocol, work_selection, 0));
        assert!(!SetupConnection::check_flags(
            protocol,
            work_selection,
            standard_job
        ));
        assert!(!SetupConnection::check_flags(
            protocol,
            work_selection,
            version_rolling
        ));

        // Version rolling required but not offered.
        assert!(!SetupConnection::check_flags(protocol, version_rolling, 0));
        assert!(!SetupConnection::check_flags(
            protocol,
            version_rolling,
            work_selection
        ));

        // Both required and both offered.
        assert!(SetupConnection::check_flags(
            protocol,
            work_selection | version_rolling,
            work_selection | version_rolling
        ));
    }

    #[test]
    fn test_has_requires_std_job() {
        let flags = 0b_0000_0000_0000_0000_0000_0000_0000_0001;
        assert!(has_requires_std_job(flags));
        let flags = 0b_0000_0000_0000_0000_0000_0000_0000_0010;
        assert!(!has_requires_std_job(flags));
    }

    #[test]
    fn test_has_version_rolling() {
        let flags = 0b_0000_0000_0000_0000_0000_0000_0000_0100;
        assert!(has_version_rolling(flags));
        let flags = 0b_0000_0000_0000_0000_0000_0000_0000_0001;
        assert!(!has_version_rolling(flags));
    }

    #[test]
    fn test_has_work_selection() {
        let flags = 0b_0000_0000_0000_0000_0000_0000_0000_0010;
        assert!(has_work_selection(flags));
        let flags = 0b_0000_0000_0000_0000_0000_0000_0000_0001;
        assert!(!has_work_selection(flags));
    }

    #[test]
    fn test_has_declare_tx_data() {
        let flags = 0b_0000_0000_0000_0000_0000_0000_0000_0001;
        assert!(has_declare_tx_data(flags));

        let flags = 0b_0000_0000_0000_0000_0000_0000_0010;
        assert!(!has_declare_tx_data(flags));

        let flags = 0b_0000_0000_0000_0000_0000_0000_0000_1111;
        assert!(has_declare_tx_data(flags));

        let flags = 0b_0000_0000_0000_0000_0000_0000_0000_0000;
        assert!(!has_declare_tx_data(flags));
    }

    fn create_setup_connection() -> SetupConnection<'static> {
        SetupConnection {
            protocol: Protocol::MiningProtocol,
            min_version: 1,
            max_version: 4,
            flags: 0,
            endpoint_host: "0.0.0.0".try_into().unwrap(),
            endpoint_port: 0,
            vendor: "vendor".try_into().unwrap(),
            hardware_version: "hw_version".try_into().unwrap(),
            firmware: "firmware".try_into().unwrap(),
            device_id: "device_id".try_into().unwrap(),
        }
    }

    #[test]
    fn test_get_version() {
        let setup_conn = create_setup_connection();
        assert_eq!(setup_conn.get_version(1, 5).unwrap(), 4);
        assert_eq!(setup_conn.get_version(6, 6), None);
    }

    // Test SetupConnection::set_requires_std_job
    #[test]
    fn test_set_requires_std_job() {
        let mut setup_conn = create_setup_connection();
        assert!(!setup_conn.requires_standard_job());
        setup_conn.set_requires_standard_job();
        assert!(setup_conn.requires_standard_job());
    }
}
