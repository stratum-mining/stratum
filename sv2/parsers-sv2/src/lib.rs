#![no_std]

//! # Parsing, Serializing, and Message Type Identification
//!
//! Provides logic to convert raw Stratum V2 (Sv2) message data into Rust types, as well as logic
//! to handle conversions among Sv2 rust types. The crate is `no_std` compatible by default.
//!
//! Most of the logic on this module is tightly coupled with the [`binary_sv2`] crate.
//!
//! ## Responsibilities
//! - **Parsing**: Converts raw Sv2 message bytes into Rust enums ([`CommonMessages`], [`Mining`],
//!   etc.).
//! - **Serialization**: Converts Rust enums back into binary format for transmission.
//! - **Protocol Abstraction**: Separates logic for different Sv2 subprotocols, ensuring modular and
//!   extensible design.
//! - **Message Metadata**: Identifies message types and channel bits for routing and processing.
//!
//! ## Supported Subprotocols
//! - **Common Messages**: Shared across all Sv2 roles.
//! - **Template Distribution**: Handles block templates updates and transaction data.
//! - **Job Declaration**: Manages custom mining job declarations, transactions, and solutions.
//! - **Mining Protocol**: Manages standard mining communication (e.g., job dispatch, shares
//!   submission).

pub mod error;
mod tlv;
mod tlv_extensions;

pub use tlv::{Tlv, TlvError, TlvField, TlvList, TLV_HEADER_SIZE};
pub use tlv_extensions::{ExtensionError, UserIdentityError};

extern crate alloc;
use alloc::vec::Vec;
use binary_sv2::{
    self,
    decodable::{DecodableField, FieldMarker},
    encodable::EncodableField,
    from_bytes, Deserialize, GetSize,
};
use common_messages_sv2::*;
use core::{
    convert::{TryFrom, TryInto},
    fmt,
};
pub use error::ParserError;
use extensions_sv2::*;
use framing_sv2::{framing::MessageFrame, header::Header};
use job_declaration_sv2::*;
use mining_sv2::*;
use template_distribution_sv2::*;

use common_messages_sv2::{
    ChannelEndpointChanged, ChannelEndpointChangedOwned, Reconnect, SetupConnection,
    SetupConnectionError, SetupConnectionSuccess, SetupConnectionSuccessOwned,
};
use extensions_sv2::{RequestExtensions, RequestExtensionsError, RequestExtensionsSuccess};
use job_declaration_sv2::{
    AllocateMiningJobToken, AllocateMiningJobTokenSuccess, DeclareMiningJob, DeclareMiningJobError,
    DeclareMiningJobSuccess, ProvideMissingTransactions, ProvideMissingTransactionsSuccess,
    PushSolution,
};
use mining_sv2::{
    CloseChannel, NewExtendedMiningJob, NewMiningJob, OpenExtendedMiningChannel,
    OpenExtendedMiningChannelSuccess, OpenMiningChannelError, OpenStandardMiningChannel,
    OpenStandardMiningChannelSuccess, SetCustomMiningJob, SetCustomMiningJobError,
    SetCustomMiningJobSuccess, SetCustomMiningJobSuccessOwned, SetExtranoncePrefix,
    SetGroupChannel, SetNewPrevHash as MiningSetNewPrevHash,
    SetNewPrevHashOwned as MiningSetNewPrevHashOwned, SetTarget, SubmitSharesError,
    SubmitSharesExtended, SubmitSharesStandard, SubmitSharesStandardOwned, SubmitSharesSuccess,
    SubmitSharesSuccessOwned, UpdateChannel, UpdateChannelError,
};
use template_distribution_sv2::{
    CoinbaseOutputConstraints, CoinbaseOutputConstraintsOwned, NewTemplate, RequestTransactionData,
    RequestTransactionDataError, RequestTransactionDataOwned, RequestTransactionDataSuccess,
    SetNewPrevHash, SetNewPrevHashOwned as TemplateSetNewPrevHashOwned, SubmitSolution,
};

/// Converts a message type number to a human-readable name
pub fn message_type_to_name(msg_type: u8) -> &'static str {
    match msg_type {
        // Common messages (0x00-0x0F)
        0x00 => "SetupConnection",
        0x01 => "SetupConnectionSuccess",
        0x02 => "SetupConnectionError",
        0x03 => "ChannelEndpointChanged",
        0x04 => "Reconnect",

        // Mining messages (0x10-0x2F)
        0x10 => "OpenStandardMiningChannel",
        0x11 => "OpenStandardMiningChannelSuccess",
        0x12 => "OpenMiningChannelError",
        0x13 => "OpenExtendedMiningChannel",
        0x14 => "OpenExtendedMiningChannelSuccess",
        0x15 => "NewMiningJob",
        0x16 => "UpdateChannel",
        0x17 => "UpdateChannelError",
        0x18 => "CloseChannel",
        0x19 => "SetExtranoncePrefix",
        0x1a => "SubmitSharesStandard",
        0x1b => "SubmitSharesExtended",
        0x1c => "SubmitSharesSuccess",
        0x1d => "SubmitSharesError",
        0x1f => "NewExtendedMiningJob",
        0x20 => "SetNewPrevHashMiningProtocol",
        0x21 => "SetTarget",
        0x22 => "SetCustomMiningJob",
        0x23 => "SetCustomMiningJobSuccess",
        0x24 => "SetCustomMiningJobError",
        0x25 => "SetGroupChannel",

        // Job Declaration messages (0x50-0x6F)
        0x50 => "AllocateMiningJobToken",
        0x51 => "AllocateMiningJobTokenSuccess",
        0x55 => "ProvideMissingTransactions",
        0x56 => "ProvideMissingTransactionsSuccess",
        0x57 => "DeclareMiningJob",
        0x58 => "DeclareMiningJobSuccess",
        0x59 => "DeclareMiningJobError",
        0x60 => "PushSolution",

        // Template Distribution messages (0x70-0x7F)
        0x70 => "CoinbaseOutputConstraints",
        0x71 => "NewTemplate",
        0x72 => "SetNewPrevHashTemplateDistributionProtocol",
        0x73 => "RequestTransactionData",
        0x74 => "RequestTransactionDataSuccess",
        0x75 => "RequestTransactionDataError",
        0x76 => "SubmitSolution",

        // Unknown message type
        _ => "Unknown Message",
    }
}

/// Common Sv2 protocol messages used across all subprotocols.
///
/// These messages are essential
/// for initializing connections and managing endpoints.
/// A parser of messages that are common to all Sv2 subprotocols, to be used for parsing raw
/// messages
#[derive(Clone, Debug, PartialEq)]
pub enum CommonMessages<'a> {
    /// Notifies about changes in channel endpoint configuration.
    ChannelEndpointChanged(ChannelEndpointChanged),
    /// Reconnects a client to a new server
    Reconnect(Reconnect<'a>),
    /// Initiates a connection between a client and server.
    SetupConnection(SetupConnection<'a>),
    /// Indicates an error during connection setup.
    SetupConnectionError(SetupConnectionError<'a>),
    /// Acknowledges successful connection setup.
    SetupConnectionSuccess(SetupConnectionSuccess),
}

#[derive(Clone, Debug, PartialEq)]
pub enum CommonMessagesOwned {
    ChannelEndpointChanged(ChannelEndpointChangedOwned),
    Reconnect(ReconnectOwned),
    SetupConnection(SetupConnectionOwned),
    SetupConnectionError(SetupConnectionErrorOwned),
    SetupConnectionSuccess(SetupConnectionSuccessOwned),
}

impl fmt::Display for CommonMessages<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommonMessages::ChannelEndpointChanged(m) => write!(f, "{m}"),
            CommonMessages::Reconnect(m) => write!(f, "{m}"),
            CommonMessages::SetupConnection(m) => write!(f, "{m}"),
            CommonMessages::SetupConnectionError(m) => write!(f, "{m}"),
            CommonMessages::SetupConnectionSuccess(m) => write!(f, "{m}"),
        }
    }
}

impl fmt::Display for CommonMessagesOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommonMessagesOwned::ChannelEndpointChanged(m) => write!(f, "{m}"),
            CommonMessagesOwned::Reconnect(m) => write!(f, "{m}"),
            CommonMessagesOwned::SetupConnection(m) => write!(f, "{m}"),
            CommonMessagesOwned::SetupConnectionError(m) => write!(f, "{m}"),
            CommonMessagesOwned::SetupConnectionSuccess(m) => write!(f, "{m}"),
        }
    }
}

/// A parser of messages of Template Distribution subprotocol, to be used for parsing raw messages
#[derive(Clone, Debug)]
pub enum TemplateDistribution<'a> {
    CoinbaseOutputConstraints(CoinbaseOutputConstraints),
    NewTemplate(NewTemplate<'a>),
    RequestTransactionData(RequestTransactionData),
    RequestTransactionDataError(RequestTransactionDataError<'a>),
    RequestTransactionDataSuccess(RequestTransactionDataSuccess<'a>),
    SetNewPrevHash(SetNewPrevHash<'a>),
    SubmitSolution(SubmitSolution<'a>),
}

#[derive(Clone, Debug)]
pub enum TemplateDistributionOwned {
    CoinbaseOutputConstraints(CoinbaseOutputConstraintsOwned),
    NewTemplate(NewTemplateOwned),
    RequestTransactionData(RequestTransactionDataOwned),
    RequestTransactionDataError(RequestTransactionDataErrorOwned),
    RequestTransactionDataSuccess(RequestTransactionDataSuccessOwned),
    SetNewPrevHash(TemplateSetNewPrevHashOwned),
    SubmitSolution(SubmitSolutionOwned),
}

impl fmt::Display for TemplateDistribution<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TemplateDistribution::CoinbaseOutputConstraints(m) => {
                write!(f, "CoinbaseOutputConstraints: {m}")
            }
            TemplateDistribution::NewTemplate(m) => write!(f, "{m}"),
            TemplateDistribution::RequestTransactionData(m) => {
                write!(f, "{m}")
            }
            TemplateDistribution::RequestTransactionDataError(m) => {
                write!(f, "{m}")
            }
            TemplateDistribution::RequestTransactionDataSuccess(m) => {
                write!(f, "{m}")
            }
            TemplateDistribution::SetNewPrevHash(m) => write!(f, "{m}"),
            TemplateDistribution::SubmitSolution(m) => write!(f, "{m}"),
        }
    }
}

impl fmt::Display for TemplateDistributionOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TemplateDistributionOwned::CoinbaseOutputConstraints(m) => {
                write!(f, "CoinbaseOutputConstraints: {m}")
            }
            TemplateDistributionOwned::NewTemplate(m) => write!(f, "{m}"),
            TemplateDistributionOwned::RequestTransactionData(m) => write!(f, "{m}"),
            TemplateDistributionOwned::RequestTransactionDataError(m) => write!(f, "{m}"),
            TemplateDistributionOwned::RequestTransactionDataSuccess(m) => write!(f, "{m}"),
            TemplateDistributionOwned::SetNewPrevHash(m) => write!(f, "{m}"),
            TemplateDistributionOwned::SubmitSolution(m) => write!(f, "{m}"),
        }
    }
}

/// A parser of messages of Job Declaration subprotocol, to be used for parsing raw messages
#[derive(Clone, Debug)]
pub enum JobDeclaration<'a> {
    AllocateMiningJobToken(AllocateMiningJobToken<'a>),
    AllocateMiningJobTokenSuccess(AllocateMiningJobTokenSuccess<'a>),
    DeclareMiningJob(DeclareMiningJob<'a>),
    DeclareMiningJobError(DeclareMiningJobError<'a>),
    DeclareMiningJobSuccess(DeclareMiningJobSuccess<'a>),
    ProvideMissingTransactions(ProvideMissingTransactions<'a>),
    ProvideMissingTransactionsSuccess(ProvideMissingTransactionsSuccess<'a>),
    PushSolution(PushSolution<'a>),
}

#[derive(Clone, Debug)]
pub enum JobDeclarationOwned {
    AllocateMiningJobToken(AllocateMiningJobTokenOwned),
    AllocateMiningJobTokenSuccess(AllocateMiningJobTokenSuccessOwned),
    DeclareMiningJob(DeclareMiningJobOwned),
    DeclareMiningJobError(DeclareMiningJobErrorOwned),
    DeclareMiningJobSuccess(DeclareMiningJobSuccessOwned),
    ProvideMissingTransactions(ProvideMissingTransactionsOwned),
    ProvideMissingTransactionsSuccess(ProvideMissingTransactionsSuccessOwned),
    PushSolution(PushSolutionOwned),
}

impl fmt::Display for JobDeclaration<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JobDeclaration::AllocateMiningJobToken(m) => write!(f, "AllocateMiningJobToken: {m}"),
            JobDeclaration::AllocateMiningJobTokenSuccess(m) => {
                write!(f, "AllocateMiningJobTokenSuccess: {m}")
            }
            JobDeclaration::DeclareMiningJob(m) => write!(f, "DeclareMiningJob: {m}"),
            JobDeclaration::DeclareMiningJobError(m) => write!(f, "DeclareMiningJobError: {m}"),
            JobDeclaration::DeclareMiningJobSuccess(m) => {
                write!(f, "DeclareMiningJobSuccess: {m}")
            }
            JobDeclaration::ProvideMissingTransactions(m) => {
                write!(f, "ProvideMissingTransactions: {m}")
            }
            JobDeclaration::ProvideMissingTransactionsSuccess(m) => {
                write!(f, "ProvideMissingTransactionsSuccess: {m}")
            }
            JobDeclaration::PushSolution(m) => write!(f, "PushSolution: {m}"),
        }
    }
}

impl fmt::Display for JobDeclarationOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JobDeclarationOwned::AllocateMiningJobToken(m) => {
                write!(f, "AllocateMiningJobToken: {m}")
            }
            JobDeclarationOwned::AllocateMiningJobTokenSuccess(m) => {
                write!(f, "AllocateMiningJobTokenSuccess: {m}")
            }
            JobDeclarationOwned::DeclareMiningJob(m) => write!(f, "DeclareMiningJob: {m}"),
            JobDeclarationOwned::DeclareMiningJobError(m) => {
                write!(f, "DeclareMiningJobError: {m}")
            }
            JobDeclarationOwned::DeclareMiningJobSuccess(m) => {
                write!(f, "DeclareMiningJobSuccess: {m}")
            }
            JobDeclarationOwned::ProvideMissingTransactions(m) => {
                write!(f, "ProvideMissingTransactions: {m}")
            }
            JobDeclarationOwned::ProvideMissingTransactionsSuccess(m) => {
                write!(f, "ProvideMissingTransactionsSuccess: {m}")
            }
            JobDeclarationOwned::PushSolution(m) => write!(f, "PushSolution: {m}"),
        }
    }
}

/// Mining subprotocol messages: categorization, encapsulation, and parsing.
///
/// Encapsulates mining-related Sv2 protocol messages, providing both a structured representation
/// of parsed messages and an abstraction for communication between mining-related roles. These
/// messages are essential for managing mining channels, distributing jobs, and processing shares.
///
/// ## Purpose
/// - **Parsing Raw Messages**:
///   - Converts raw binary Sv2 mining subprotocol messages into strongly-typed Rust
///     representations.
///   - Simplifies deserialization by mapping raw data directly to the appropriate enum variant.
///   - Once parsed, the [`Mining`] enum provides a structured interface that can be passed through
///     routing and processing layers in roles like proxies or pools.
/// - **Encapsulation**:
///   - Groups mining-related messages into a unified type, abstracting away low-level subprotocol
///     details and making it easier to interact with Sv2 protocol messages.
/// - **Facilitating Modular Handling**:
///   - Categorizes mining messages under a single enum, enabling roles (e.g., proxies or pools) to
///     route and process messages more efficiently using pattern matching and centralized logic.
/// - **Bridging Parsed Messages and Role Logic**:
///   - Acts as a bridge between parsed subprotocol messages and role-specific logic, providing a
///     unified interface for handling mining-related communication. This reduces complexity and
///     ensures consistency across roles.
#[derive(Clone, Debug)]
pub enum Mining<'a> {
    CloseChannel(CloseChannel<'a>),
    NewExtendedMiningJob(NewExtendedMiningJob<'a>),
    NewMiningJob(NewMiningJob<'a>),
    OpenExtendedMiningChannel(OpenExtendedMiningChannel<'a>),
    OpenExtendedMiningChannelSuccess(OpenExtendedMiningChannelSuccess<'a>),
    OpenMiningChannelError(OpenMiningChannelError<'a>),
    OpenStandardMiningChannel(OpenStandardMiningChannel<'a>),
    OpenStandardMiningChannelSuccess(OpenStandardMiningChannelSuccess<'a>),
    SetCustomMiningJob(SetCustomMiningJob<'a>),
    SetCustomMiningJobError(SetCustomMiningJobError<'a>),
    SetCustomMiningJobSuccess(SetCustomMiningJobSuccess),
    SetExtranoncePrefix(SetExtranoncePrefix<'a>),
    SetGroupChannel(SetGroupChannel<'a>),
    SetNewPrevHash(MiningSetNewPrevHash<'a>),
    SetTarget(SetTarget<'a>),
    SubmitSharesError(SubmitSharesError<'a>),
    SubmitSharesExtended(SubmitSharesExtended<'a>),
    SubmitSharesStandard(SubmitSharesStandard),
    SubmitSharesSuccess(SubmitSharesSuccess),
    UpdateChannel(UpdateChannel<'a>),
    UpdateChannelError(UpdateChannelError<'a>),
}

#[derive(Clone, Debug)]
pub enum MiningOwned {
    CloseChannel(CloseChannelOwned),
    NewExtendedMiningJob(NewExtendedMiningJobOwned),
    NewMiningJob(NewMiningJobOwned),
    OpenExtendedMiningChannel(OpenExtendedMiningChannelOwned),
    OpenExtendedMiningChannelSuccess(OpenExtendedMiningChannelSuccessOwned),
    OpenMiningChannelError(OpenMiningChannelErrorOwned),
    OpenStandardMiningChannel(OpenStandardMiningChannelOwned),
    OpenStandardMiningChannelSuccess(OpenStandardMiningChannelSuccessOwned),
    SetCustomMiningJob(SetCustomMiningJobOwned),
    SetCustomMiningJobError(SetCustomMiningJobErrorOwned),
    SetCustomMiningJobSuccess(SetCustomMiningJobSuccessOwned),
    SetExtranoncePrefix(SetExtranoncePrefixOwned),
    SetGroupChannel(SetGroupChannelOwned),
    SetNewPrevHash(MiningSetNewPrevHashOwned),
    SetTarget(SetTargetOwned),
    SubmitSharesError(SubmitSharesErrorOwned),
    SubmitSharesExtended(SubmitSharesExtendedOwned),
    SubmitSharesStandard(SubmitSharesStandardOwned),
    SubmitSharesSuccess(SubmitSharesSuccessOwned),
    UpdateChannel(UpdateChannelOwned),
    UpdateChannelError(UpdateChannelErrorOwned),
}

impl fmt::Display for Mining<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mining::CloseChannel(m) => write!(f, "{m}"),
            Mining::NewExtendedMiningJob(m) => write!(f, "{m}"),
            Mining::NewMiningJob(m) => write!(f, "{m}"),
            Mining::OpenExtendedMiningChannel(m) => write!(f, "{m}"),
            Mining::OpenExtendedMiningChannelSuccess(m) => write!(f, "{m}"),
            Mining::OpenMiningChannelError(m) => write!(f, "{m}"),
            Mining::OpenStandardMiningChannel(m) => write!(f, "{m}"),
            Mining::OpenStandardMiningChannelSuccess(m) => write!(f, "{m}"),
            Mining::SetCustomMiningJob(m) => write!(f, "{m}"),
            Mining::SetCustomMiningJobError(m) => write!(f, "{m}"),
            Mining::SetCustomMiningJobSuccess(m) => write!(f, "{m}"),
            Mining::SetExtranoncePrefix(m) => write!(f, "{m}"),
            Mining::SetGroupChannel(m) => write!(f, "{m}"),
            Mining::SetNewPrevHash(m) => write!(f, "{m}"),
            Mining::SetTarget(m) => write!(f, "{m}"),
            Mining::SubmitSharesError(m) => write!(f, "{m}"),
            Mining::SubmitSharesExtended(m) => write!(f, "{m}"),
            Mining::SubmitSharesStandard(m) => write!(f, "{m}"),
            Mining::SubmitSharesSuccess(m) => write!(f, "{m}"),
            Mining::UpdateChannel(m) => write!(f, "{m}"),
            Mining::UpdateChannelError(m) => write!(f, "{m}"),
        }
    }
}

impl fmt::Display for MiningOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MiningOwned::CloseChannel(m) => write!(f, "{m}"),
            MiningOwned::NewExtendedMiningJob(m) => write!(f, "{m}"),
            MiningOwned::NewMiningJob(m) => write!(f, "{m}"),
            MiningOwned::OpenExtendedMiningChannel(m) => write!(f, "{m}"),
            MiningOwned::OpenExtendedMiningChannelSuccess(m) => write!(f, "{m}"),
            MiningOwned::OpenMiningChannelError(m) => write!(f, "{m}"),
            MiningOwned::OpenStandardMiningChannel(m) => write!(f, "{m}"),
            MiningOwned::OpenStandardMiningChannelSuccess(m) => write!(f, "{m}"),
            MiningOwned::SetCustomMiningJob(m) => write!(f, "{m}"),
            MiningOwned::SetCustomMiningJobError(m) => write!(f, "{m}"),
            MiningOwned::SetCustomMiningJobSuccess(m) => write!(f, "{m}"),
            MiningOwned::SetExtranoncePrefix(m) => write!(f, "{m}"),
            MiningOwned::SetGroupChannel(m) => write!(f, "{m}"),
            MiningOwned::SetNewPrevHash(m) => write!(f, "{m}"),
            MiningOwned::SetTarget(m) => write!(f, "{m}"),
            MiningOwned::SubmitSharesError(m) => write!(f, "{m}"),
            MiningOwned::SubmitSharesExtended(m) => write!(f, "{m}"),
            MiningOwned::SubmitSharesStandard(m) => write!(f, "{m}"),
            MiningOwned::SubmitSharesSuccess(m) => write!(f, "{m}"),
            MiningOwned::UpdateChannel(m) => write!(f, "{m}"),
            MiningOwned::UpdateChannelError(m) => write!(f, "{m}"),
        }
    }
}

impl Mining<'_> {
    /// Converts this borrowed parser message into its owned counterpart.
    pub fn into_owned(self) -> MiningOwned {
        match self {
            Mining::CloseChannel(m) => MiningOwned::CloseChannel(m.into_owned()),
            Mining::NewExtendedMiningJob(m) => MiningOwned::NewExtendedMiningJob(m.into_owned()),
            Mining::NewMiningJob(m) => MiningOwned::NewMiningJob(m.into_owned()),
            Mining::OpenExtendedMiningChannel(m) => {
                MiningOwned::OpenExtendedMiningChannel(m.into_owned())
            }
            Mining::OpenExtendedMiningChannelSuccess(m) => {
                MiningOwned::OpenExtendedMiningChannelSuccess(m.into_owned())
            }
            Mining::OpenMiningChannelError(m) => {
                MiningOwned::OpenMiningChannelError(m.into_owned())
            }
            Mining::OpenStandardMiningChannel(m) => {
                MiningOwned::OpenStandardMiningChannel(m.into_owned())
            }
            Mining::OpenStandardMiningChannelSuccess(m) => {
                MiningOwned::OpenStandardMiningChannelSuccess(m.into_owned())
            }
            Mining::SetCustomMiningJob(m) => MiningOwned::SetCustomMiningJob(m.into_owned()),
            Mining::SetCustomMiningJobError(m) => {
                MiningOwned::SetCustomMiningJobError(m.into_owned())
            }
            Mining::SetCustomMiningJobSuccess(m) => {
                MiningOwned::SetCustomMiningJobSuccess(m.into_owned())
            }
            Mining::SetExtranoncePrefix(m) => MiningOwned::SetExtranoncePrefix(m.into_owned()),
            Mining::SetGroupChannel(m) => MiningOwned::SetGroupChannel(m.into_owned()),
            Mining::SetNewPrevHash(m) => MiningOwned::SetNewPrevHash(m.into_owned()),
            Mining::SetTarget(m) => MiningOwned::SetTarget(m.into_owned()),
            Mining::SubmitSharesError(m) => MiningOwned::SubmitSharesError(m.into_owned()),
            Mining::SubmitSharesExtended(m) => MiningOwned::SubmitSharesExtended(m.into_owned()),
            Mining::SubmitSharesStandard(m) => MiningOwned::SubmitSharesStandard(m.into_owned()),
            Mining::SubmitSharesSuccess(m) => MiningOwned::SubmitSharesSuccess(m.into_owned()),
            Mining::UpdateChannel(m) => MiningOwned::UpdateChannel(m.into_owned()),
            Mining::UpdateChannelError(m) => MiningOwned::UpdateChannelError(m.into_owned()),
        }
    }
}

impl CommonMessages<'_> {
    /// Converts this borrowed parser message into its owned counterpart.
    pub fn into_owned(self) -> CommonMessagesOwned {
        match self {
            CommonMessages::ChannelEndpointChanged(m) => {
                CommonMessagesOwned::ChannelEndpointChanged(m.into_owned())
            }
            CommonMessages::Reconnect(m) => CommonMessagesOwned::Reconnect(m.into_owned()),
            CommonMessages::SetupConnection(m) => {
                CommonMessagesOwned::SetupConnection(m.into_owned())
            }
            CommonMessages::SetupConnectionError(m) => {
                CommonMessagesOwned::SetupConnectionError(m.into_owned())
            }
            CommonMessages::SetupConnectionSuccess(m) => {
                CommonMessagesOwned::SetupConnectionSuccess(m.into_owned())
            }
        }
    }
}

impl TemplateDistribution<'_> {
    /// Converts this borrowed parser message into its owned counterpart.
    pub fn into_owned(self) -> TemplateDistributionOwned {
        match self {
            TemplateDistribution::CoinbaseOutputConstraints(m) => {
                TemplateDistributionOwned::CoinbaseOutputConstraints(m.into_owned())
            }
            TemplateDistribution::NewTemplate(m) => {
                TemplateDistributionOwned::NewTemplate(m.into_owned())
            }
            TemplateDistribution::RequestTransactionData(m) => {
                TemplateDistributionOwned::RequestTransactionData(m.into_owned())
            }
            TemplateDistribution::RequestTransactionDataError(m) => {
                TemplateDistributionOwned::RequestTransactionDataError(m.into_owned())
            }
            TemplateDistribution::RequestTransactionDataSuccess(m) => {
                TemplateDistributionOwned::RequestTransactionDataSuccess(m.into_owned())
            }
            TemplateDistribution::SetNewPrevHash(m) => {
                TemplateDistributionOwned::SetNewPrevHash(m.into_owned())
            }
            TemplateDistribution::SubmitSolution(m) => {
                TemplateDistributionOwned::SubmitSolution(m.into_owned())
            }
        }
    }
}

impl JobDeclaration<'_> {
    /// Converts this borrowed parser message into its owned counterpart.
    pub fn into_owned(self) -> JobDeclarationOwned {
        match self {
            JobDeclaration::AllocateMiningJobToken(m) => {
                JobDeclarationOwned::AllocateMiningJobToken(m.into_owned())
            }
            JobDeclaration::AllocateMiningJobTokenSuccess(m) => {
                JobDeclarationOwned::AllocateMiningJobTokenSuccess(m.into_owned())
            }
            JobDeclaration::DeclareMiningJob(m) => {
                JobDeclarationOwned::DeclareMiningJob(m.into_owned())
            }
            JobDeclaration::DeclareMiningJobError(m) => {
                JobDeclarationOwned::DeclareMiningJobError(m.into_owned())
            }
            JobDeclaration::DeclareMiningJobSuccess(m) => {
                JobDeclarationOwned::DeclareMiningJobSuccess(m.into_owned())
            }
            JobDeclaration::ProvideMissingTransactions(m) => {
                JobDeclarationOwned::ProvideMissingTransactions(m.into_owned())
            }
            JobDeclaration::ProvideMissingTransactionsSuccess(m) => {
                JobDeclarationOwned::ProvideMissingTransactionsSuccess(m.into_owned())
            }
            JobDeclaration::PushSolution(m) => JobDeclarationOwned::PushSolution(m.into_owned()),
        }
    }
}

/// Extensions Negotiation protocol messages (extension_type=0x0001).
///
/// These messages allow endpoints to negotiate which optional extensions are supported
/// during connection setup.
#[derive(Clone, Debug)]
pub enum ExtensionsNegotiation<'a> {
    RequestExtensions(RequestExtensions<'a>),
    RequestExtensionsSuccess(RequestExtensionsSuccess<'a>),
    RequestExtensionsError(RequestExtensionsError<'a>),
}

#[derive(Clone, Debug)]
pub enum ExtensionsNegotiationOwned {
    RequestExtensions(RequestExtensionsOwned),
    RequestExtensionsSuccess(RequestExtensionsSuccessOwned),
    RequestExtensionsError(RequestExtensionsErrorOwned),
}

impl fmt::Display for ExtensionsNegotiation<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtensionsNegotiation::RequestExtensions(m) => write!(f, "{m}"),
            ExtensionsNegotiation::RequestExtensionsSuccess(m) => write!(f, "{m}"),
            ExtensionsNegotiation::RequestExtensionsError(m) => write!(f, "{m}"),
        }
    }
}

impl fmt::Display for ExtensionsNegotiationOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtensionsNegotiationOwned::RequestExtensions(m) => write!(f, "{m}"),
            ExtensionsNegotiationOwned::RequestExtensionsSuccess(m) => write!(f, "{m}"),
            ExtensionsNegotiationOwned::RequestExtensionsError(m) => write!(f, "{m}"),
        }
    }
}

impl ExtensionsNegotiation<'_> {
    /// Converts this borrowed parser message into its owned counterpart.
    pub fn into_owned(self) -> ExtensionsNegotiationOwned {
        match self {
            ExtensionsNegotiation::RequestExtensions(m) => {
                ExtensionsNegotiationOwned::RequestExtensions(m.into_owned())
            }
            ExtensionsNegotiation::RequestExtensionsSuccess(m) => {
                ExtensionsNegotiationOwned::RequestExtensionsSuccess(m.into_owned())
            }
            ExtensionsNegotiation::RequestExtensionsError(m) => {
                ExtensionsNegotiationOwned::RequestExtensionsError(m.into_owned())
            }
        }
    }
}

/// Extensions protocol messages for negotiating optional protocol features.
///
/// This enum represents messages from the SV2 Extensions protocol (channel_msg=0x04),
/// which provides a framework for extending the Stratum V2 protocol with optional features
/// that can be negotiated between endpoints to enable additional functionality.
///
/// Each variant corresponds to a specific extension type, identified by its `extension_type` value.
///
/// ## Supported Extension Types
/// - **Extensions Negotiation (0x0001)**: Basic extension negotiation protocol
///
/// Future extension types will be added as new variants (e.g., Worker Hashrate Tracking).
#[derive(Clone, Debug)]
pub enum Extensions<'a> {
    /// Extensions Negotiation messages (extension_type=0x0001)
    ExtensionsNegotiation(ExtensionsNegotiation<'a>),
}

#[derive(Clone, Debug)]
pub enum ExtensionsOwned {
    ExtensionsNegotiation(ExtensionsNegotiationOwned),
}

impl fmt::Display for Extensions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Extensions::ExtensionsNegotiation(m) => write!(f, "{m}"),
        }
    }
}

impl fmt::Display for ExtensionsOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtensionsOwned::ExtensionsNegotiation(m) => write!(f, "{m}"),
        }
    }
}

impl Extensions<'_> {
    /// Converts this borrowed parser message into its owned counterpart.
    pub fn into_owned(self) -> ExtensionsOwned {
        match self {
            Extensions::ExtensionsNegotiation(m) => {
                ExtensionsOwned::ExtensionsNegotiation(m.into_owned())
            }
        }
    }
}

impl AnyMessage<'_> {
    /// Converts this borrowed parser message into its owned counterpart.
    pub fn into_owned(self) -> AnyMessageOwned {
        match self {
            AnyMessage::Common(m) => AnyMessageOwned::Common(m.into_owned()),
            AnyMessage::Mining(m) => AnyMessageOwned::Mining(m.into_owned()),
            AnyMessage::JobDeclaration(m) => AnyMessageOwned::JobDeclaration(m.into_owned()),
            AnyMessage::TemplateDistribution(m) => {
                AnyMessageOwned::TemplateDistribution(m.into_owned())
            }
            AnyMessage::Extensions(m) => AnyMessageOwned::Extensions(m.into_owned()),
        }
    }
}

/// Single entry point for parsing any SV2 protocol message frame with TLV support.
///
/// The bytes following the message are read as TLV fields. Fields of extensions listed in
/// `negotiated_extensions` are returned, fields of other extensions are skipped. The TLV suffix
/// is only read when `negotiated_extensions` is not empty.
///
/// # Errors
///
/// Returns [`ParserError::TlvError`] if the bytes following the message are not a sequence of
/// complete TLV fields, whether or not their extensions are negotiated, and if the frame carries
/// more than 256 fields of one negotiated extension, the number of field types an extension can
/// define. With an empty `negotiated_extensions` no TLV field is checked.
///
/// Returns [`ParserError::PayloadLengthMismatch`] if the payload is not exactly as long as the
/// header declares, and [`ParserError::ChannelBitMismatch`] if the header's channel_msg bit
/// differs from the one the decoded message type defines.
pub fn parse_message_frame_with_tlvs<'a>(
    header: Header,
    payload: &'a mut [u8],
    negotiated_extensions: &[u16],
) -> Result<(AnyMessage<'a>, Option<Vec<Tlv>>), ParserError> {
    if negotiated_extensions.is_empty() {
        return Ok(((header, payload).try_into()?, None));
    }
    let raw_payload = payload.to_vec();
    let message: AnyMessage<'a> = (header, payload).try_into()?;
    let message_size = message.get_size();
    let tlvs = extract_tlv_fields(&raw_payload, message_size, negotiated_extensions)?;
    Ok((message, tlvs))
}

/// Internal helper to extract TLV fields from the remaining payload bytes.
fn extract_tlv_fields(
    raw_payload: &[u8],
    message_size: usize,
    negotiated_extensions: &[u16],
) -> Result<Option<Vec<Tlv>>, ParserError> {
    let Some(remainder) = raw_payload.get(message_size..) else {
        return Ok(None);
    };

    let tlvs = TlvList::from_bytes(remainder).for_extensions(negotiated_extensions)?;
    Ok((!tlvs.is_empty()).then_some(tlvs))
}

/// A trait that every Sv2 message parser must implement.
/// It helps parsing from Rust types to raw messages.
pub trait IsSv2Message {
    /// get message type
    fn message_type(&self) -> u8;
    /// get channel bit
    fn channel_bit(&self) -> bool;
    /// get extension type, not including the channel_msg bit (0 for non-extension messages)
    fn extension_type(&self) -> u16;
}

impl IsSv2Message for CommonMessages<'_> {
    fn message_type(&self) -> u8 {
        match self {
            Self::ChannelEndpointChanged(_) => MESSAGE_TYPE_CHANNEL_ENDPOINT_CHANGED,
            Self::Reconnect(_) => MESSAGE_TYPE_RECONNECT,
            Self::SetupConnection(_) => MESSAGE_TYPE_SETUP_CONNECTION,
            Self::SetupConnectionError(_) => MESSAGE_TYPE_SETUP_CONNECTION_ERROR,
            Self::SetupConnectionSuccess(_) => MESSAGE_TYPE_SETUP_CONNECTION_SUCCESS,
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            Self::ChannelEndpointChanged(_) => CHANNEL_BIT_CHANNEL_ENDPOINT_CHANGED,
            Self::Reconnect(_) => CHANNEL_BIT_RECONNECT,
            Self::SetupConnection(_) => CHANNEL_BIT_SETUP_CONNECTION,
            Self::SetupConnectionError(_) => CHANNEL_BIT_SETUP_CONNECTION_ERROR,
            Self::SetupConnectionSuccess(_) => CHANNEL_BIT_SETUP_CONNECTION_SUCCESS,
        }
    }

    fn extension_type(&self) -> u16 {
        0 // Common messages are not extensions
    }
}

impl IsSv2Message for CommonMessagesOwned {
    fn message_type(&self) -> u8 {
        match self {
            Self::ChannelEndpointChanged(_) => MESSAGE_TYPE_CHANNEL_ENDPOINT_CHANGED,
            Self::Reconnect(_) => MESSAGE_TYPE_RECONNECT,
            Self::SetupConnection(_) => MESSAGE_TYPE_SETUP_CONNECTION,
            Self::SetupConnectionError(_) => MESSAGE_TYPE_SETUP_CONNECTION_ERROR,
            Self::SetupConnectionSuccess(_) => MESSAGE_TYPE_SETUP_CONNECTION_SUCCESS,
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            Self::ChannelEndpointChanged(_) => CHANNEL_BIT_CHANNEL_ENDPOINT_CHANGED,
            Self::Reconnect(_) => CHANNEL_BIT_RECONNECT,
            Self::SetupConnection(_) => CHANNEL_BIT_SETUP_CONNECTION,
            Self::SetupConnectionError(_) => CHANNEL_BIT_SETUP_CONNECTION_ERROR,
            Self::SetupConnectionSuccess(_) => CHANNEL_BIT_SETUP_CONNECTION_SUCCESS,
        }
    }

    fn extension_type(&self) -> u16 {
        0
    }
}

impl IsSv2Message for TemplateDistribution<'_> {
    fn message_type(&self) -> u8 {
        match self {
            Self::CoinbaseOutputConstraints(_) => MESSAGE_TYPE_COINBASE_OUTPUT_CONSTRAINTS,
            Self::NewTemplate(_) => MESSAGE_TYPE_NEW_TEMPLATE,
            Self::RequestTransactionData(_) => MESSAGE_TYPE_REQUEST_TRANSACTION_DATA,
            Self::RequestTransactionDataError(_) => MESSAGE_TYPE_REQUEST_TRANSACTION_DATA_ERROR,
            Self::RequestTransactionDataSuccess(_) => MESSAGE_TYPE_REQUEST_TRANSACTION_DATA_SUCCESS,
            Self::SetNewPrevHash(_) => MESSAGE_TYPE_SET_NEW_PREV_HASH,
            Self::SubmitSolution(_) => MESSAGE_TYPE_SUBMIT_SOLUTION,
        }
    }
    fn channel_bit(&self) -> bool {
        match self {
            Self::CoinbaseOutputConstraints(_) => CHANNEL_BIT_COINBASE_OUTPUT_CONSTRAINTS,
            Self::NewTemplate(_) => CHANNEL_BIT_NEW_TEMPLATE,
            Self::RequestTransactionData(_) => CHANNEL_BIT_REQUEST_TRANSACTION_DATA,
            Self::RequestTransactionDataError(_) => CHANNEL_BIT_REQUEST_TRANSACTION_DATA_ERROR,
            Self::RequestTransactionDataSuccess(_) => CHANNEL_BIT_REQUEST_TRANSACTION_DATA_SUCCESS,
            Self::SetNewPrevHash(_) => CHANNEL_BIT_SET_NEW_PREV_HASH,
            Self::SubmitSolution(_) => CHANNEL_BIT_SUBMIT_SOLUTION,
        }
    }

    fn extension_type(&self) -> u16 {
        0 // Template Distribution messages are not extensions
    }
}

impl IsSv2Message for TemplateDistributionOwned {
    fn message_type(&self) -> u8 {
        match self {
            Self::CoinbaseOutputConstraints(_) => MESSAGE_TYPE_COINBASE_OUTPUT_CONSTRAINTS,
            Self::NewTemplate(_) => MESSAGE_TYPE_NEW_TEMPLATE,
            Self::RequestTransactionData(_) => MESSAGE_TYPE_REQUEST_TRANSACTION_DATA,
            Self::RequestTransactionDataError(_) => MESSAGE_TYPE_REQUEST_TRANSACTION_DATA_ERROR,
            Self::RequestTransactionDataSuccess(_) => MESSAGE_TYPE_REQUEST_TRANSACTION_DATA_SUCCESS,
            Self::SetNewPrevHash(_) => MESSAGE_TYPE_SET_NEW_PREV_HASH,
            Self::SubmitSolution(_) => MESSAGE_TYPE_SUBMIT_SOLUTION,
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            Self::CoinbaseOutputConstraints(_) => CHANNEL_BIT_COINBASE_OUTPUT_CONSTRAINTS,
            Self::NewTemplate(_) => CHANNEL_BIT_NEW_TEMPLATE,
            Self::RequestTransactionData(_) => CHANNEL_BIT_REQUEST_TRANSACTION_DATA,
            Self::RequestTransactionDataError(_) => CHANNEL_BIT_REQUEST_TRANSACTION_DATA_ERROR,
            Self::RequestTransactionDataSuccess(_) => CHANNEL_BIT_REQUEST_TRANSACTION_DATA_SUCCESS,
            Self::SetNewPrevHash(_) => CHANNEL_BIT_SET_NEW_PREV_HASH,
            Self::SubmitSolution(_) => CHANNEL_BIT_SUBMIT_SOLUTION,
        }
    }

    fn extension_type(&self) -> u16 {
        0
    }
}

impl IsSv2Message for JobDeclaration<'_> {
    fn message_type(&self) -> u8 {
        match self {
            Self::AllocateMiningJobToken(_) => MESSAGE_TYPE_ALLOCATE_MINING_JOB_TOKEN,
            Self::AllocateMiningJobTokenSuccess(_) => {
                MESSAGE_TYPE_ALLOCATE_MINING_JOB_TOKEN_SUCCESS
            }
            Self::DeclareMiningJob(_) => MESSAGE_TYPE_DECLARE_MINING_JOB,
            Self::DeclareMiningJobSuccess(_) => MESSAGE_TYPE_DECLARE_MINING_JOB_SUCCESS,
            Self::DeclareMiningJobError(_) => MESSAGE_TYPE_DECLARE_MINING_JOB_ERROR,
            Self::ProvideMissingTransactions(_) => MESSAGE_TYPE_PROVIDE_MISSING_TRANSACTIONS,
            Self::ProvideMissingTransactionsSuccess(_) => {
                MESSAGE_TYPE_PROVIDE_MISSING_TRANSACTIONS_SUCCESS
            }
            Self::PushSolution(_) => MESSAGE_TYPE_PUSH_SOLUTION,
        }
    }
    fn channel_bit(&self) -> bool {
        match self {
            Self::AllocateMiningJobToken(_) => CHANNEL_BIT_ALLOCATE_MINING_JOB_TOKEN,
            Self::AllocateMiningJobTokenSuccess(_) => CHANNEL_BIT_ALLOCATE_MINING_JOB_TOKEN_SUCCESS,
            Self::DeclareMiningJob(_) => CHANNEL_BIT_DECLARE_MINING_JOB,
            Self::DeclareMiningJobSuccess(_) => CHANNEL_BIT_DECLARE_MINING_JOB_SUCCESS,
            Self::DeclareMiningJobError(_) => CHANNEL_BIT_DECLARE_MINING_JOB_ERROR,
            Self::ProvideMissingTransactions(_) => CHANNEL_BIT_PROVIDE_MISSING_TRANSACTIONS,
            Self::ProvideMissingTransactionsSuccess(_) => {
                CHANNEL_BIT_PROVIDE_MISSING_TRANSACTIONS_SUCCESS
            }
            Self::PushSolution(_) => CHANNEL_BIT_PUSH_SOLUTION,
        }
    }

    fn extension_type(&self) -> u16 {
        0 // Job Declaration messages are not extensions
    }
}

impl IsSv2Message for JobDeclarationOwned {
    fn message_type(&self) -> u8 {
        match self {
            Self::AllocateMiningJobToken(_) => MESSAGE_TYPE_ALLOCATE_MINING_JOB_TOKEN,
            Self::AllocateMiningJobTokenSuccess(_) => {
                MESSAGE_TYPE_ALLOCATE_MINING_JOB_TOKEN_SUCCESS
            }
            Self::DeclareMiningJob(_) => MESSAGE_TYPE_DECLARE_MINING_JOB,
            Self::DeclareMiningJobSuccess(_) => MESSAGE_TYPE_DECLARE_MINING_JOB_SUCCESS,
            Self::DeclareMiningJobError(_) => MESSAGE_TYPE_DECLARE_MINING_JOB_ERROR,
            Self::ProvideMissingTransactions(_) => MESSAGE_TYPE_PROVIDE_MISSING_TRANSACTIONS,
            Self::ProvideMissingTransactionsSuccess(_) => {
                MESSAGE_TYPE_PROVIDE_MISSING_TRANSACTIONS_SUCCESS
            }
            Self::PushSolution(_) => MESSAGE_TYPE_PUSH_SOLUTION,
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            Self::AllocateMiningJobToken(_) => CHANNEL_BIT_ALLOCATE_MINING_JOB_TOKEN,
            Self::AllocateMiningJobTokenSuccess(_) => CHANNEL_BIT_ALLOCATE_MINING_JOB_TOKEN_SUCCESS,
            Self::DeclareMiningJob(_) => CHANNEL_BIT_DECLARE_MINING_JOB,
            Self::DeclareMiningJobSuccess(_) => CHANNEL_BIT_DECLARE_MINING_JOB_SUCCESS,
            Self::DeclareMiningJobError(_) => CHANNEL_BIT_DECLARE_MINING_JOB_ERROR,
            Self::ProvideMissingTransactions(_) => CHANNEL_BIT_PROVIDE_MISSING_TRANSACTIONS,
            Self::ProvideMissingTransactionsSuccess(_) => {
                CHANNEL_BIT_PROVIDE_MISSING_TRANSACTIONS_SUCCESS
            }
            Self::PushSolution(_) => CHANNEL_BIT_PUSH_SOLUTION,
        }
    }

    fn extension_type(&self) -> u16 {
        0
    }
}

impl IsSv2Message for Mining<'_> {
    fn message_type(&self) -> u8 {
        match self {
            Self::CloseChannel(_) => MESSAGE_TYPE_CLOSE_CHANNEL,
            Self::NewExtendedMiningJob(_) => MESSAGE_TYPE_NEW_EXTENDED_MINING_JOB,
            Self::NewMiningJob(_) => MESSAGE_TYPE_NEW_MINING_JOB,
            Self::OpenExtendedMiningChannel(_) => MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL,
            Self::OpenExtendedMiningChannelSuccess(_) => {
                MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL_SUCCESS
            }
            Self::OpenMiningChannelError(_) => MESSAGE_TYPE_OPEN_MINING_CHANNEL_ERROR,
            Self::OpenStandardMiningChannel(_) => MESSAGE_TYPE_OPEN_STANDARD_MINING_CHANNEL,
            Self::OpenStandardMiningChannelSuccess(_) => {
                MESSAGE_TYPE_OPEN_STANDARD_MINING_CHANNEL_SUCCESS
            }
            Self::SetCustomMiningJob(_) => MESSAGE_TYPE_SET_CUSTOM_MINING_JOB,
            Self::SetCustomMiningJobError(_) => MESSAGE_TYPE_SET_CUSTOM_MINING_JOB_ERROR,
            Self::SetCustomMiningJobSuccess(_) => MESSAGE_TYPE_SET_CUSTOM_MINING_JOB_SUCCESS,
            Self::SetExtranoncePrefix(_) => MESSAGE_TYPE_SET_EXTRANONCE_PREFIX,
            Self::SetGroupChannel(_) => MESSAGE_TYPE_SET_GROUP_CHANNEL,
            Self::SetNewPrevHash(_) => MESSAGE_TYPE_MINING_SET_NEW_PREV_HASH,
            Self::SetTarget(_) => MESSAGE_TYPE_SET_TARGET,
            Self::SubmitSharesError(_) => MESSAGE_TYPE_SUBMIT_SHARES_ERROR,
            Self::SubmitSharesExtended(_) => MESSAGE_TYPE_SUBMIT_SHARES_EXTENDED,
            Self::SubmitSharesStandard(_) => MESSAGE_TYPE_SUBMIT_SHARES_STANDARD,
            Self::SubmitSharesSuccess(_) => MESSAGE_TYPE_SUBMIT_SHARES_SUCCESS,
            Self::UpdateChannel(_) => MESSAGE_TYPE_UPDATE_CHANNEL,
            Self::UpdateChannelError(_) => MESSAGE_TYPE_UPDATE_CHANNEL_ERROR,
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            Self::CloseChannel(_) => CHANNEL_BIT_CLOSE_CHANNEL,
            Self::NewExtendedMiningJob(_) => CHANNEL_BIT_NEW_EXTENDED_MINING_JOB,
            Self::NewMiningJob(_) => CHANNEL_BIT_NEW_MINING_JOB,
            Self::OpenExtendedMiningChannel(_) => CHANNEL_BIT_OPEN_EXTENDED_MINING_CHANNEL,
            Self::OpenExtendedMiningChannelSuccess(_) => {
                CHANNEL_BIT_OPEN_EXTENDED_MINING_CHANNEL_SUCCESS
            }
            Self::OpenMiningChannelError(_) => CHANNEL_BIT_OPEN_MINING_CHANNEL_ERROR,
            Self::OpenStandardMiningChannel(_) => CHANNEL_BIT_OPEN_STANDARD_MINING_CHANNEL,
            Self::OpenStandardMiningChannelSuccess(_) => {
                CHANNEL_BIT_OPEN_STANDARD_MINING_CHANNEL_SUCCESS
            }
            Self::SetCustomMiningJob(_) => CHANNEL_BIT_SET_CUSTOM_MINING_JOB,
            Self::SetCustomMiningJobError(_) => CHANNEL_BIT_SET_CUSTOM_MINING_JOB_ERROR,
            Self::SetCustomMiningJobSuccess(_) => CHANNEL_BIT_SET_CUSTOM_MINING_JOB_SUCCESS,
            Self::SetExtranoncePrefix(_) => CHANNEL_BIT_SET_EXTRANONCE_PREFIX,
            Self::SetGroupChannel(_) => CHANNEL_BIT_SET_GROUP_CHANNEL,
            Self::SetNewPrevHash(_) => CHANNEL_BIT_MINING_SET_NEW_PREV_HASH,
            Self::SetTarget(_) => CHANNEL_BIT_SET_TARGET,
            Self::SubmitSharesError(_) => CHANNEL_BIT_SUBMIT_SHARES_ERROR,
            Self::SubmitSharesExtended(_) => CHANNEL_BIT_SUBMIT_SHARES_EXTENDED,
            Self::SubmitSharesStandard(_) => CHANNEL_BIT_SUBMIT_SHARES_STANDARD,
            Self::SubmitSharesSuccess(_) => CHANNEL_BIT_SUBMIT_SHARES_SUCCESS,
            Self::UpdateChannel(_) => CHANNEL_BIT_UPDATE_CHANNEL,
            Self::UpdateChannelError(_) => CHANNEL_BIT_UPDATE_CHANNEL_ERROR,
        }
    }

    fn extension_type(&self) -> u16 {
        0 // Mining messages are not extensions
    }
}

impl IsSv2Message for MiningOwned {
    fn message_type(&self) -> u8 {
        match self {
            Self::CloseChannel(_) => MESSAGE_TYPE_CLOSE_CHANNEL,
            Self::NewExtendedMiningJob(_) => MESSAGE_TYPE_NEW_EXTENDED_MINING_JOB,
            Self::NewMiningJob(_) => MESSAGE_TYPE_NEW_MINING_JOB,
            Self::OpenExtendedMiningChannel(_) => MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL,
            Self::OpenExtendedMiningChannelSuccess(_) => {
                MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL_SUCCESS
            }
            Self::OpenMiningChannelError(_) => MESSAGE_TYPE_OPEN_MINING_CHANNEL_ERROR,
            Self::OpenStandardMiningChannel(_) => MESSAGE_TYPE_OPEN_STANDARD_MINING_CHANNEL,
            Self::OpenStandardMiningChannelSuccess(_) => {
                MESSAGE_TYPE_OPEN_STANDARD_MINING_CHANNEL_SUCCESS
            }
            Self::SetCustomMiningJob(_) => MESSAGE_TYPE_SET_CUSTOM_MINING_JOB,
            Self::SetCustomMiningJobError(_) => MESSAGE_TYPE_SET_CUSTOM_MINING_JOB_ERROR,
            Self::SetCustomMiningJobSuccess(_) => MESSAGE_TYPE_SET_CUSTOM_MINING_JOB_SUCCESS,
            Self::SetExtranoncePrefix(_) => MESSAGE_TYPE_SET_EXTRANONCE_PREFIX,
            Self::SetGroupChannel(_) => MESSAGE_TYPE_SET_GROUP_CHANNEL,
            Self::SetNewPrevHash(_) => MESSAGE_TYPE_MINING_SET_NEW_PREV_HASH,
            Self::SetTarget(_) => MESSAGE_TYPE_SET_TARGET,
            Self::SubmitSharesError(_) => MESSAGE_TYPE_SUBMIT_SHARES_ERROR,
            Self::SubmitSharesExtended(_) => MESSAGE_TYPE_SUBMIT_SHARES_EXTENDED,
            Self::SubmitSharesStandard(_) => MESSAGE_TYPE_SUBMIT_SHARES_STANDARD,
            Self::SubmitSharesSuccess(_) => MESSAGE_TYPE_SUBMIT_SHARES_SUCCESS,
            Self::UpdateChannel(_) => MESSAGE_TYPE_UPDATE_CHANNEL,
            Self::UpdateChannelError(_) => MESSAGE_TYPE_UPDATE_CHANNEL_ERROR,
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            Self::CloseChannel(_) => CHANNEL_BIT_CLOSE_CHANNEL,
            Self::NewExtendedMiningJob(_) => CHANNEL_BIT_NEW_EXTENDED_MINING_JOB,
            Self::NewMiningJob(_) => CHANNEL_BIT_NEW_MINING_JOB,
            Self::OpenExtendedMiningChannel(_) => CHANNEL_BIT_OPEN_EXTENDED_MINING_CHANNEL,
            Self::OpenExtendedMiningChannelSuccess(_) => {
                CHANNEL_BIT_OPEN_EXTENDED_MINING_CHANNEL_SUCCESS
            }
            Self::OpenMiningChannelError(_) => CHANNEL_BIT_OPEN_MINING_CHANNEL_ERROR,
            Self::OpenStandardMiningChannel(_) => CHANNEL_BIT_OPEN_STANDARD_MINING_CHANNEL,
            Self::OpenStandardMiningChannelSuccess(_) => {
                CHANNEL_BIT_OPEN_STANDARD_MINING_CHANNEL_SUCCESS
            }
            Self::SetCustomMiningJob(_) => CHANNEL_BIT_SET_CUSTOM_MINING_JOB,
            Self::SetCustomMiningJobError(_) => CHANNEL_BIT_SET_CUSTOM_MINING_JOB_ERROR,
            Self::SetCustomMiningJobSuccess(_) => CHANNEL_BIT_SET_CUSTOM_MINING_JOB_SUCCESS,
            Self::SetExtranoncePrefix(_) => CHANNEL_BIT_SET_EXTRANONCE_PREFIX,
            Self::SetGroupChannel(_) => CHANNEL_BIT_SET_GROUP_CHANNEL,
            Self::SetNewPrevHash(_) => CHANNEL_BIT_MINING_SET_NEW_PREV_HASH,
            Self::SetTarget(_) => CHANNEL_BIT_SET_TARGET,
            Self::SubmitSharesError(_) => CHANNEL_BIT_SUBMIT_SHARES_ERROR,
            Self::SubmitSharesExtended(_) => CHANNEL_BIT_SUBMIT_SHARES_EXTENDED,
            Self::SubmitSharesStandard(_) => CHANNEL_BIT_SUBMIT_SHARES_STANDARD,
            Self::SubmitSharesSuccess(_) => CHANNEL_BIT_SUBMIT_SHARES_SUCCESS,
            Self::UpdateChannel(_) => CHANNEL_BIT_UPDATE_CHANNEL,
            Self::UpdateChannelError(_) => CHANNEL_BIT_UPDATE_CHANNEL_ERROR,
        }
    }

    fn extension_type(&self) -> u16 {
        0
    }
}

impl IsSv2Message for Extensions<'_> {
    fn message_type(&self) -> u8 {
        match self {
            Self::ExtensionsNegotiation(m) => match m {
                ExtensionsNegotiation::RequestExtensions(_) => MESSAGE_TYPE_REQUEST_EXTENSIONS,
                ExtensionsNegotiation::RequestExtensionsSuccess(_) => {
                    MESSAGE_TYPE_REQUEST_EXTENSIONS_SUCCESS
                }
                ExtensionsNegotiation::RequestExtensionsError(_) => {
                    MESSAGE_TYPE_REQUEST_EXTENSIONS_ERROR
                }
            },
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            Self::ExtensionsNegotiation(m) => match m {
                ExtensionsNegotiation::RequestExtensions(_) => CHANNEL_BIT_REQUEST_EXTENSIONS,
                ExtensionsNegotiation::RequestExtensionsSuccess(_) => {
                    CHANNEL_BIT_REQUEST_EXTENSIONS_SUCCESS
                }
                ExtensionsNegotiation::RequestExtensionsError(_) => {
                    CHANNEL_BIT_REQUEST_EXTENSIONS_ERROR
                }
            },
        }
    }

    fn extension_type(&self) -> u16 {
        match self {
            Self::ExtensionsNegotiation(_) => EXTENSION_TYPE_EXTENSIONS_NEGOTIATION,
        }
    }
}

impl IsSv2Message for ExtensionsOwned {
    fn message_type(&self) -> u8 {
        match self {
            Self::ExtensionsNegotiation(m) => match m {
                ExtensionsNegotiationOwned::RequestExtensions(_) => MESSAGE_TYPE_REQUEST_EXTENSIONS,
                ExtensionsNegotiationOwned::RequestExtensionsSuccess(_) => {
                    MESSAGE_TYPE_REQUEST_EXTENSIONS_SUCCESS
                }
                ExtensionsNegotiationOwned::RequestExtensionsError(_) => {
                    MESSAGE_TYPE_REQUEST_EXTENSIONS_ERROR
                }
            },
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            Self::ExtensionsNegotiation(m) => match m {
                ExtensionsNegotiationOwned::RequestExtensions(_) => CHANNEL_BIT_REQUEST_EXTENSIONS,
                ExtensionsNegotiationOwned::RequestExtensionsSuccess(_) => {
                    CHANNEL_BIT_REQUEST_EXTENSIONS_SUCCESS
                }
                ExtensionsNegotiationOwned::RequestExtensionsError(_) => {
                    CHANNEL_BIT_REQUEST_EXTENSIONS_ERROR
                }
            },
        }
    }

    fn extension_type(&self) -> u16 {
        match self {
            Self::ExtensionsNegotiation(_) => EXTENSION_TYPE_EXTENSIONS_NEGOTIATION,
        }
    }
}

impl<'decoder> From<CommonMessages<'decoder>> for EncodableField<'decoder> {
    fn from(m: CommonMessages<'decoder>) -> Self {
        match m {
            CommonMessages::ChannelEndpointChanged(a) => a.into(),
            CommonMessages::Reconnect(a) => a.into(),
            CommonMessages::SetupConnection(a) => a.into(),
            CommonMessages::SetupConnectionError(a) => a.into(),
            CommonMessages::SetupConnectionSuccess(a) => a.into(),
        }
    }
}

impl<'decoder> From<CommonMessagesOwned> for EncodableField<'decoder> {
    fn from(m: CommonMessagesOwned) -> Self {
        match m {
            CommonMessagesOwned::ChannelEndpointChanged(a) => a.into(),
            CommonMessagesOwned::Reconnect(a) => a.into(),
            CommonMessagesOwned::SetupConnection(a) => a.into(),
            CommonMessagesOwned::SetupConnectionError(a) => a.into(),
            CommonMessagesOwned::SetupConnectionSuccess(a) => a.into(),
        }
    }
}

impl<'decoder> From<TemplateDistribution<'decoder>> for EncodableField<'decoder> {
    fn from(m: TemplateDistribution<'decoder>) -> Self {
        match m {
            TemplateDistribution::CoinbaseOutputConstraints(a) => a.into(),
            TemplateDistribution::NewTemplate(a) => a.into(),
            TemplateDistribution::RequestTransactionData(a) => a.into(),
            TemplateDistribution::RequestTransactionDataError(a) => a.into(),
            TemplateDistribution::RequestTransactionDataSuccess(a) => a.into(),
            TemplateDistribution::SetNewPrevHash(a) => a.into(),
            TemplateDistribution::SubmitSolution(a) => a.into(),
        }
    }
}

impl<'decoder> From<TemplateDistributionOwned> for EncodableField<'decoder> {
    fn from(m: TemplateDistributionOwned) -> Self {
        match m {
            TemplateDistributionOwned::CoinbaseOutputConstraints(a) => a.into(),
            TemplateDistributionOwned::NewTemplate(a) => a.into(),
            TemplateDistributionOwned::RequestTransactionData(a) => a.into(),
            TemplateDistributionOwned::RequestTransactionDataError(a) => a.into(),
            TemplateDistributionOwned::RequestTransactionDataSuccess(a) => a.into(),
            TemplateDistributionOwned::SetNewPrevHash(a) => a.into(),
            TemplateDistributionOwned::SubmitSolution(a) => a.into(),
        }
    }
}

impl<'decoder> From<JobDeclaration<'decoder>> for EncodableField<'decoder> {
    fn from(m: JobDeclaration<'decoder>) -> Self {
        match m {
            JobDeclaration::AllocateMiningJobToken(a) => a.into(),
            JobDeclaration::AllocateMiningJobTokenSuccess(a) => a.into(),
            JobDeclaration::DeclareMiningJob(a) => a.into(),
            JobDeclaration::DeclareMiningJobSuccess(a) => a.into(),
            JobDeclaration::DeclareMiningJobError(a) => a.into(),
            JobDeclaration::ProvideMissingTransactions(a) => a.into(),
            JobDeclaration::ProvideMissingTransactionsSuccess(a) => a.into(),
            JobDeclaration::PushSolution(a) => a.into(),
        }
    }
}

impl<'decoder> From<JobDeclarationOwned> for EncodableField<'decoder> {
    fn from(m: JobDeclarationOwned) -> Self {
        match m {
            JobDeclarationOwned::AllocateMiningJobToken(a) => a.into(),
            JobDeclarationOwned::AllocateMiningJobTokenSuccess(a) => a.into(),
            JobDeclarationOwned::DeclareMiningJob(a) => a.into(),
            JobDeclarationOwned::DeclareMiningJobSuccess(a) => a.into(),
            JobDeclarationOwned::DeclareMiningJobError(a) => a.into(),
            JobDeclarationOwned::ProvideMissingTransactions(a) => a.into(),
            JobDeclarationOwned::ProvideMissingTransactionsSuccess(a) => a.into(),
            JobDeclarationOwned::PushSolution(a) => a.into(),
        }
    }
}

impl<'decoder> From<Mining<'decoder>> for EncodableField<'decoder> {
    fn from(m: Mining<'decoder>) -> Self {
        match m {
            Mining::CloseChannel(a) => a.into(),
            Mining::NewExtendedMiningJob(a) => a.into(),
            Mining::NewMiningJob(a) => a.into(),
            Mining::OpenExtendedMiningChannel(a) => a.into(),
            Mining::OpenExtendedMiningChannelSuccess(a) => a.into(),
            Mining::OpenMiningChannelError(a) => a.into(),
            Mining::OpenStandardMiningChannel(a) => a.into(),
            Mining::OpenStandardMiningChannelSuccess(a) => a.into(),
            Mining::SetCustomMiningJob(a) => a.into(),
            Mining::SetCustomMiningJobError(a) => a.into(),
            Mining::SetCustomMiningJobSuccess(a) => a.into(),
            Mining::SetExtranoncePrefix(a) => a.into(),
            Mining::SetGroupChannel(a) => a.into(),
            Mining::SetNewPrevHash(a) => a.into(),
            Mining::SetTarget(a) => a.into(),
            Mining::SubmitSharesError(a) => a.into(),
            Mining::SubmitSharesExtended(a) => a.into(),
            Mining::SubmitSharesStandard(a) => a.into(),
            Mining::SubmitSharesSuccess(a) => a.into(),
            Mining::UpdateChannel(a) => a.into(),
            Mining::UpdateChannelError(a) => a.into(),
        }
    }
}

impl<'decoder> From<MiningOwned> for EncodableField<'decoder> {
    fn from(m: MiningOwned) -> Self {
        match m {
            MiningOwned::CloseChannel(a) => a.into(),
            MiningOwned::NewExtendedMiningJob(a) => a.into(),
            MiningOwned::NewMiningJob(a) => a.into(),
            MiningOwned::OpenExtendedMiningChannel(a) => a.into(),
            MiningOwned::OpenExtendedMiningChannelSuccess(a) => a.into(),
            MiningOwned::OpenMiningChannelError(a) => a.into(),
            MiningOwned::OpenStandardMiningChannel(a) => a.into(),
            MiningOwned::OpenStandardMiningChannelSuccess(a) => a.into(),
            MiningOwned::SetCustomMiningJob(a) => a.into(),
            MiningOwned::SetCustomMiningJobError(a) => a.into(),
            MiningOwned::SetCustomMiningJobSuccess(a) => a.into(),
            MiningOwned::SetExtranoncePrefix(a) => a.into(),
            MiningOwned::SetGroupChannel(a) => a.into(),
            MiningOwned::SetNewPrevHash(a) => a.into(),
            MiningOwned::SetTarget(a) => a.into(),
            MiningOwned::SubmitSharesError(a) => a.into(),
            MiningOwned::SubmitSharesExtended(a) => a.into(),
            MiningOwned::SubmitSharesStandard(a) => a.into(),
            MiningOwned::SubmitSharesSuccess(a) => a.into(),
            MiningOwned::UpdateChannel(a) => a.into(),
            MiningOwned::UpdateChannelError(a) => a.into(),
        }
    }
}

impl GetSize for CommonMessages<'_> {
    fn get_size(&self) -> usize {
        match self {
            CommonMessages::ChannelEndpointChanged(a) => a.get_size(),
            CommonMessages::Reconnect(a) => a.get_size(),
            CommonMessages::SetupConnection(a) => a.get_size(),
            CommonMessages::SetupConnectionError(a) => a.get_size(),
            CommonMessages::SetupConnectionSuccess(a) => a.get_size(),
        }
    }
}

impl GetSize for CommonMessagesOwned {
    fn get_size(&self) -> usize {
        match self {
            CommonMessagesOwned::ChannelEndpointChanged(a) => a.get_size(),
            CommonMessagesOwned::Reconnect(a) => a.get_size(),
            CommonMessagesOwned::SetupConnection(a) => a.get_size(),
            CommonMessagesOwned::SetupConnectionError(a) => a.get_size(),
            CommonMessagesOwned::SetupConnectionSuccess(a) => a.get_size(),
        }
    }
}

impl GetSize for TemplateDistribution<'_> {
    fn get_size(&self) -> usize {
        match self {
            TemplateDistribution::CoinbaseOutputConstraints(a) => a.get_size(),
            TemplateDistribution::NewTemplate(a) => a.get_size(),
            TemplateDistribution::RequestTransactionData(a) => a.get_size(),
            TemplateDistribution::RequestTransactionDataError(a) => a.get_size(),
            TemplateDistribution::RequestTransactionDataSuccess(a) => a.get_size(),
            TemplateDistribution::SetNewPrevHash(a) => a.get_size(),
            TemplateDistribution::SubmitSolution(a) => a.get_size(),
        }
    }
}

impl GetSize for TemplateDistributionOwned {
    fn get_size(&self) -> usize {
        match self {
            TemplateDistributionOwned::CoinbaseOutputConstraints(a) => a.get_size(),
            TemplateDistributionOwned::NewTemplate(a) => a.get_size(),
            TemplateDistributionOwned::RequestTransactionData(a) => a.get_size(),
            TemplateDistributionOwned::RequestTransactionDataError(a) => a.get_size(),
            TemplateDistributionOwned::RequestTransactionDataSuccess(a) => a.get_size(),
            TemplateDistributionOwned::SetNewPrevHash(a) => a.get_size(),
            TemplateDistributionOwned::SubmitSolution(a) => a.get_size(),
        }
    }
}

impl GetSize for JobDeclaration<'_> {
    fn get_size(&self) -> usize {
        match self {
            JobDeclaration::AllocateMiningJobToken(a) => a.get_size(),
            JobDeclaration::AllocateMiningJobTokenSuccess(a) => a.get_size(),
            JobDeclaration::DeclareMiningJob(a) => a.get_size(),
            JobDeclaration::DeclareMiningJobSuccess(a) => a.get_size(),
            JobDeclaration::DeclareMiningJobError(a) => a.get_size(),
            JobDeclaration::ProvideMissingTransactions(a) => a.get_size(),
            JobDeclaration::ProvideMissingTransactionsSuccess(a) => a.get_size(),
            JobDeclaration::PushSolution(a) => a.get_size(),
        }
    }
}

impl GetSize for JobDeclarationOwned {
    fn get_size(&self) -> usize {
        match self {
            JobDeclarationOwned::AllocateMiningJobToken(a) => a.get_size(),
            JobDeclarationOwned::AllocateMiningJobTokenSuccess(a) => a.get_size(),
            JobDeclarationOwned::DeclareMiningJob(a) => a.get_size(),
            JobDeclarationOwned::DeclareMiningJobSuccess(a) => a.get_size(),
            JobDeclarationOwned::DeclareMiningJobError(a) => a.get_size(),
            JobDeclarationOwned::ProvideMissingTransactions(a) => a.get_size(),
            JobDeclarationOwned::ProvideMissingTransactionsSuccess(a) => a.get_size(),
            JobDeclarationOwned::PushSolution(a) => a.get_size(),
        }
    }
}

impl GetSize for Mining<'_> {
    fn get_size(&self) -> usize {
        match self {
            Mining::CloseChannel(a) => a.get_size(),
            Mining::NewExtendedMiningJob(a) => a.get_size(),
            Mining::NewMiningJob(a) => a.get_size(),
            Mining::OpenExtendedMiningChannel(a) => a.get_size(),
            Mining::OpenExtendedMiningChannelSuccess(a) => a.get_size(),
            Mining::OpenMiningChannelError(a) => a.get_size(),
            Mining::OpenStandardMiningChannel(a) => a.get_size(),
            Mining::OpenStandardMiningChannelSuccess(a) => a.get_size(),
            Mining::SetCustomMiningJob(a) => a.get_size(),
            Mining::SetCustomMiningJobError(a) => a.get_size(),
            Mining::SetCustomMiningJobSuccess(a) => a.get_size(),
            Mining::SetExtranoncePrefix(a) => a.get_size(),
            Mining::SetGroupChannel(a) => a.get_size(),
            Mining::SetNewPrevHash(a) => a.get_size(),
            Mining::SetTarget(a) => a.get_size(),
            Mining::SubmitSharesError(a) => a.get_size(),
            Mining::SubmitSharesExtended(a) => a.get_size(),
            Mining::SubmitSharesStandard(a) => a.get_size(),
            Mining::SubmitSharesSuccess(a) => a.get_size(),
            Mining::UpdateChannel(a) => a.get_size(),
            Mining::UpdateChannelError(a) => a.get_size(),
        }
    }
}

impl GetSize for MiningOwned {
    fn get_size(&self) -> usize {
        match self {
            MiningOwned::CloseChannel(a) => a.get_size(),
            MiningOwned::NewExtendedMiningJob(a) => a.get_size(),
            MiningOwned::NewMiningJob(a) => a.get_size(),
            MiningOwned::OpenExtendedMiningChannel(a) => a.get_size(),
            MiningOwned::OpenExtendedMiningChannelSuccess(a) => a.get_size(),
            MiningOwned::OpenMiningChannelError(a) => a.get_size(),
            MiningOwned::OpenStandardMiningChannel(a) => a.get_size(),
            MiningOwned::OpenStandardMiningChannelSuccess(a) => a.get_size(),
            MiningOwned::SetCustomMiningJob(a) => a.get_size(),
            MiningOwned::SetCustomMiningJobError(a) => a.get_size(),
            MiningOwned::SetCustomMiningJobSuccess(a) => a.get_size(),
            MiningOwned::SetExtranoncePrefix(a) => a.get_size(),
            MiningOwned::SetGroupChannel(a) => a.get_size(),
            MiningOwned::SetNewPrevHash(a) => a.get_size(),
            MiningOwned::SetTarget(a) => a.get_size(),
            MiningOwned::SubmitSharesError(a) => a.get_size(),
            MiningOwned::SubmitSharesExtended(a) => a.get_size(),
            MiningOwned::SubmitSharesStandard(a) => a.get_size(),
            MiningOwned::SubmitSharesSuccess(a) => a.get_size(),
            MiningOwned::UpdateChannel(a) => a.get_size(),
            MiningOwned::UpdateChannelError(a) => a.get_size(),
        }
    }
}

impl<'decoder> From<Extensions<'decoder>> for EncodableField<'decoder> {
    fn from(m: Extensions<'decoder>) -> Self {
        match m {
            Extensions::ExtensionsNegotiation(ext) => match ext {
                ExtensionsNegotiation::RequestExtensions(a) => a.into(),
                ExtensionsNegotiation::RequestExtensionsSuccess(a) => a.into(),
                ExtensionsNegotiation::RequestExtensionsError(a) => a.into(),
            },
        }
    }
}

impl<'decoder> From<ExtensionsOwned> for EncodableField<'decoder> {
    fn from(m: ExtensionsOwned) -> Self {
        match m {
            ExtensionsOwned::ExtensionsNegotiation(ext) => match ext {
                ExtensionsNegotiationOwned::RequestExtensions(a) => a.into(),
                ExtensionsNegotiationOwned::RequestExtensionsSuccess(a) => a.into(),
                ExtensionsNegotiationOwned::RequestExtensionsError(a) => a.into(),
            },
        }
    }
}

impl GetSize for Extensions<'_> {
    fn get_size(&self) -> usize {
        match self {
            Extensions::ExtensionsNegotiation(m) => match m {
                ExtensionsNegotiation::RequestExtensions(a) => a.get_size(),
                ExtensionsNegotiation::RequestExtensionsSuccess(a) => a.get_size(),
                ExtensionsNegotiation::RequestExtensionsError(a) => a.get_size(),
            },
        }
    }
}

impl GetSize for ExtensionsOwned {
    fn get_size(&self) -> usize {
        match self {
            ExtensionsOwned::ExtensionsNegotiation(m) => match m {
                ExtensionsNegotiationOwned::RequestExtensions(a) => a.get_size(),
                ExtensionsNegotiationOwned::RequestExtensionsSuccess(a) => a.get_size(),
                ExtensionsNegotiationOwned::RequestExtensionsError(a) => a.get_size(),
            },
        }
    }
}

impl<'decoder> Deserialize<'decoder> for CommonMessages<'decoder> {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }
    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}
impl<'decoder> Deserialize<'decoder> for TemplateDistribution<'decoder> {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }
    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}
impl<'decoder> Deserialize<'decoder> for JobDeclaration<'decoder> {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }
    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}
impl<'decoder> Deserialize<'decoder> for Mining<'decoder> {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }
    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}

impl<'decoder> Deserialize<'decoder> for Extensions<'decoder> {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }
    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}

impl<'decoder> Deserialize<'decoder> for AnyMessage<'decoder> {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }
    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}

impl<'decoder> Deserialize<'decoder> for MiningDeviceMessages<'decoder> {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }
    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}

/// A list of 8-bit message type variants that are common to all Sv2 subprotocols
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
#[allow(clippy::enum_variant_names)]
pub enum CommonMessageTypes {
    SetupConnection = MESSAGE_TYPE_SETUP_CONNECTION,
    SetupConnectionSuccess = MESSAGE_TYPE_SETUP_CONNECTION_SUCCESS,
    SetupConnectionError = MESSAGE_TYPE_SETUP_CONNECTION_ERROR,
    ChannelEndpointChanged = MESSAGE_TYPE_CHANNEL_ENDPOINT_CHANGED,
    Reconnect = MESSAGE_TYPE_RECONNECT,
}

impl TryFrom<u8> for CommonMessageTypes {
    type Error = ParserError;

    fn try_from(v: u8) -> Result<CommonMessageTypes, ParserError> {
        match v {
            MESSAGE_TYPE_SETUP_CONNECTION => Ok(CommonMessageTypes::SetupConnection),
            MESSAGE_TYPE_SETUP_CONNECTION_SUCCESS => Ok(CommonMessageTypes::SetupConnectionSuccess),
            MESSAGE_TYPE_SETUP_CONNECTION_ERROR => Ok(CommonMessageTypes::SetupConnectionError),
            MESSAGE_TYPE_CHANNEL_ENDPOINT_CHANGED => Ok(CommonMessageTypes::ChannelEndpointChanged),
            MESSAGE_TYPE_RECONNECT => Ok(CommonMessageTypes::Reconnect),
            _ => Err(ParserError::UnexpectedMessage(v)),
        }
    }
}

impl<'a> TryFrom<(u8, &'a mut [u8])> for CommonMessages<'a> {
    type Error = ParserError;

    fn try_from(v: (u8, &'a mut [u8])) -> Result<Self, Self::Error> {
        let msg_type: CommonMessageTypes = v.0.try_into()?;
        match msg_type {
            CommonMessageTypes::SetupConnection => {
                let message: SetupConnection<'a> = from_bytes(v.1)?;
                Ok(CommonMessages::SetupConnection(message))
            }
            CommonMessageTypes::SetupConnectionSuccess => {
                let message: SetupConnectionSuccess = from_bytes(v.1)?;
                Ok(CommonMessages::SetupConnectionSuccess(message))
            }
            CommonMessageTypes::SetupConnectionError => {
                let message: SetupConnectionError<'a> = from_bytes(v.1)?;
                Ok(CommonMessages::SetupConnectionError(message))
            }
            CommonMessageTypes::ChannelEndpointChanged => {
                let message: ChannelEndpointChanged = from_bytes(v.1)?;
                Ok(CommonMessages::ChannelEndpointChanged(message))
            }
            CommonMessageTypes::Reconnect => {
                let message: Reconnect = from_bytes(v.1)?;
                Ok(CommonMessages::Reconnect(message))
            }
        }
    }
}

/// A list of 8-bit message type variants under Template Distribution subprotocol
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
#[allow(clippy::enum_variant_names)]
pub enum TemplateDistributionTypes {
    CoinbaseOutputConstraints = MESSAGE_TYPE_COINBASE_OUTPUT_CONSTRAINTS,
    NewTemplate = MESSAGE_TYPE_NEW_TEMPLATE,
    SetNewPrevHash = MESSAGE_TYPE_SET_NEW_PREV_HASH,
    RequestTransactionData = MESSAGE_TYPE_REQUEST_TRANSACTION_DATA,
    RequestTransactionDataSuccess = MESSAGE_TYPE_REQUEST_TRANSACTION_DATA_SUCCESS,
    RequestTransactionDataError = MESSAGE_TYPE_REQUEST_TRANSACTION_DATA_ERROR,
    SubmitSolution = MESSAGE_TYPE_SUBMIT_SOLUTION,
}

impl TryFrom<u8> for TemplateDistributionTypes {
    type Error = ParserError;

    fn try_from(v: u8) -> Result<TemplateDistributionTypes, ParserError> {
        match v {
            MESSAGE_TYPE_COINBASE_OUTPUT_CONSTRAINTS => {
                Ok(TemplateDistributionTypes::CoinbaseOutputConstraints)
            }
            MESSAGE_TYPE_NEW_TEMPLATE => Ok(TemplateDistributionTypes::NewTemplate),
            MESSAGE_TYPE_SET_NEW_PREV_HASH => Ok(TemplateDistributionTypes::SetNewPrevHash),
            MESSAGE_TYPE_REQUEST_TRANSACTION_DATA => {
                Ok(TemplateDistributionTypes::RequestTransactionData)
            }
            MESSAGE_TYPE_REQUEST_TRANSACTION_DATA_SUCCESS => {
                Ok(TemplateDistributionTypes::RequestTransactionDataSuccess)
            }
            MESSAGE_TYPE_REQUEST_TRANSACTION_DATA_ERROR => {
                Ok(TemplateDistributionTypes::RequestTransactionDataError)
            }
            MESSAGE_TYPE_SUBMIT_SOLUTION => Ok(TemplateDistributionTypes::SubmitSolution),
            _ => Err(ParserError::UnexpectedMessage(v)),
        }
    }
}

impl<'a> TryFrom<(u8, &'a mut [u8])> for TemplateDistribution<'a> {
    type Error = ParserError;

    fn try_from(v: (u8, &'a mut [u8])) -> Result<Self, Self::Error> {
        let msg_type: TemplateDistributionTypes = v.0.try_into()?;
        match msg_type {
            TemplateDistributionTypes::CoinbaseOutputConstraints => {
                let message: CoinbaseOutputConstraints = from_bytes(v.1)?;
                Ok(TemplateDistribution::CoinbaseOutputConstraints(message))
            }
            TemplateDistributionTypes::NewTemplate => {
                let message: NewTemplate<'a> = from_bytes(v.1)?;
                Ok(TemplateDistribution::NewTemplate(message))
            }
            TemplateDistributionTypes::SetNewPrevHash => {
                let message: SetNewPrevHash<'a> = from_bytes(v.1)?;
                Ok(TemplateDistribution::SetNewPrevHash(message))
            }
            TemplateDistributionTypes::RequestTransactionData => {
                let message: RequestTransactionData = from_bytes(v.1)?;
                Ok(TemplateDistribution::RequestTransactionData(message))
            }
            TemplateDistributionTypes::RequestTransactionDataSuccess => {
                let message: RequestTransactionDataSuccess = from_bytes(v.1)?;
                Ok(TemplateDistribution::RequestTransactionDataSuccess(message))
            }
            TemplateDistributionTypes::RequestTransactionDataError => {
                let message: RequestTransactionDataError = from_bytes(v.1)?;
                Ok(TemplateDistribution::RequestTransactionDataError(message))
            }
            TemplateDistributionTypes::SubmitSolution => {
                let message: SubmitSolution = from_bytes(v.1)?;
                Ok(TemplateDistribution::SubmitSolution(message))
            }
        }
    }
}

/// A list of 8-bit message type variants under Job Declaration subprotocol
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
#[allow(clippy::enum_variant_names)]
pub enum JobDeclarationTypes {
    AllocateMiningJobToken = MESSAGE_TYPE_ALLOCATE_MINING_JOB_TOKEN,
    AllocateMiningJobTokenSuccess = MESSAGE_TYPE_ALLOCATE_MINING_JOB_TOKEN_SUCCESS,
    DeclareMiningJob = MESSAGE_TYPE_DECLARE_MINING_JOB,
    DeclareMiningJobSuccess = MESSAGE_TYPE_DECLARE_MINING_JOB_SUCCESS,
    DeclareMiningJobError = MESSAGE_TYPE_DECLARE_MINING_JOB_ERROR,
    ProvideMissingTransactions = MESSAGE_TYPE_PROVIDE_MISSING_TRANSACTIONS,
    ProvideMissingTransactionsSuccess = MESSAGE_TYPE_PROVIDE_MISSING_TRANSACTIONS_SUCCESS,
    PushSolution = MESSAGE_TYPE_PUSH_SOLUTION,
}

impl TryFrom<u8> for JobDeclarationTypes {
    type Error = ParserError;

    fn try_from(v: u8) -> Result<JobDeclarationTypes, ParserError> {
        match v {
            MESSAGE_TYPE_ALLOCATE_MINING_JOB_TOKEN => {
                Ok(JobDeclarationTypes::AllocateMiningJobToken)
            }
            MESSAGE_TYPE_ALLOCATE_MINING_JOB_TOKEN_SUCCESS => {
                Ok(JobDeclarationTypes::AllocateMiningJobTokenSuccess)
            }
            MESSAGE_TYPE_DECLARE_MINING_JOB => Ok(JobDeclarationTypes::DeclareMiningJob),
            MESSAGE_TYPE_DECLARE_MINING_JOB_SUCCESS => {
                Ok(JobDeclarationTypes::DeclareMiningJobSuccess)
            }
            MESSAGE_TYPE_DECLARE_MINING_JOB_ERROR => Ok(JobDeclarationTypes::DeclareMiningJobError),
            MESSAGE_TYPE_PROVIDE_MISSING_TRANSACTIONS => {
                Ok(JobDeclarationTypes::ProvideMissingTransactions)
            }
            MESSAGE_TYPE_PROVIDE_MISSING_TRANSACTIONS_SUCCESS => {
                Ok(JobDeclarationTypes::ProvideMissingTransactionsSuccess)
            }
            MESSAGE_TYPE_PUSH_SOLUTION => Ok(JobDeclarationTypes::PushSolution),
            _ => Err(ParserError::UnexpectedMessage(v)),
        }
    }
}

impl<'a> TryFrom<(u8, &'a mut [u8])> for JobDeclaration<'a> {
    type Error = ParserError;

    fn try_from(v: (u8, &'a mut [u8])) -> Result<Self, Self::Error> {
        let msg_type: JobDeclarationTypes = v.0.try_into()?;
        match msg_type {
            JobDeclarationTypes::AllocateMiningJobToken => {
                let message: AllocateMiningJobToken = from_bytes(v.1)?;
                Ok(JobDeclaration::AllocateMiningJobToken(message))
            }
            JobDeclarationTypes::AllocateMiningJobTokenSuccess => {
                let message: AllocateMiningJobTokenSuccess = from_bytes(v.1)?;
                Ok(JobDeclaration::AllocateMiningJobTokenSuccess(message))
            }
            JobDeclarationTypes::DeclareMiningJob => {
                let message: DeclareMiningJob = from_bytes(v.1)?;
                Ok(JobDeclaration::DeclareMiningJob(message))
            }
            JobDeclarationTypes::DeclareMiningJobSuccess => {
                let message: DeclareMiningJobSuccess = from_bytes(v.1)?;
                Ok(JobDeclaration::DeclareMiningJobSuccess(message))
            }
            JobDeclarationTypes::DeclareMiningJobError => {
                let message: DeclareMiningJobError = from_bytes(v.1)?;
                Ok(JobDeclaration::DeclareMiningJobError(message))
            }
            JobDeclarationTypes::ProvideMissingTransactions => {
                let message: ProvideMissingTransactions = from_bytes(v.1)?;
                Ok(JobDeclaration::ProvideMissingTransactions(message))
            }
            JobDeclarationTypes::ProvideMissingTransactionsSuccess => {
                let message: ProvideMissingTransactionsSuccess = from_bytes(v.1)?;
                Ok(JobDeclaration::ProvideMissingTransactionsSuccess(message))
            }
            JobDeclarationTypes::PushSolution => {
                let message: PushSolution = from_bytes(v.1)?;
                Ok(JobDeclaration::PushSolution(message))
            }
        }
    }
}

/// A list of 8-bit message type variants under Mining subprotocol
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
#[allow(clippy::enum_variant_names)]
pub enum MiningTypes {
    CloseChannel = MESSAGE_TYPE_CLOSE_CHANNEL,
    NewExtendedMiningJob = MESSAGE_TYPE_NEW_EXTENDED_MINING_JOB,
    NewMiningJob = MESSAGE_TYPE_NEW_MINING_JOB,
    OpenExtendedMiningChannel = MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL,
    OpenExtendedMiningChannelSuccess = MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL_SUCCESS,
    OpenMiningChannelError = MESSAGE_TYPE_OPEN_MINING_CHANNEL_ERROR,
    OpenStandardMiningChannel = MESSAGE_TYPE_OPEN_STANDARD_MINING_CHANNEL,
    OpenStandardMiningChannelSuccess = MESSAGE_TYPE_OPEN_STANDARD_MINING_CHANNEL_SUCCESS,
    SetCustomMiningJob = MESSAGE_TYPE_SET_CUSTOM_MINING_JOB,
    SetCustomMiningJobError = MESSAGE_TYPE_SET_CUSTOM_MINING_JOB_ERROR,
    SetCustomMiningJobSuccess = MESSAGE_TYPE_SET_CUSTOM_MINING_JOB_SUCCESS,
    SetExtranoncePrefix = MESSAGE_TYPE_SET_EXTRANONCE_PREFIX,
    SetGroupChannel = MESSAGE_TYPE_SET_GROUP_CHANNEL,
    SetNewPrevHash = MESSAGE_TYPE_MINING_SET_NEW_PREV_HASH,
    SetTarget = MESSAGE_TYPE_SET_TARGET,
    SubmitSharesError = MESSAGE_TYPE_SUBMIT_SHARES_ERROR,
    SubmitSharesExtended = MESSAGE_TYPE_SUBMIT_SHARES_EXTENDED,
    SubmitSharesStandard = MESSAGE_TYPE_SUBMIT_SHARES_STANDARD,
    SubmitSharesSuccess = MESSAGE_TYPE_SUBMIT_SHARES_SUCCESS,
    UpdateChannel = MESSAGE_TYPE_UPDATE_CHANNEL,
    UpdateChannelError = MESSAGE_TYPE_UPDATE_CHANNEL_ERROR,
}

impl TryFrom<u8> for MiningTypes {
    type Error = ParserError;

    fn try_from(v: u8) -> Result<MiningTypes, ParserError> {
        match v {
            MESSAGE_TYPE_CLOSE_CHANNEL => Ok(MiningTypes::CloseChannel),
            MESSAGE_TYPE_NEW_EXTENDED_MINING_JOB => Ok(MiningTypes::NewExtendedMiningJob),
            MESSAGE_TYPE_NEW_MINING_JOB => Ok(MiningTypes::NewMiningJob),
            MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL => Ok(MiningTypes::OpenExtendedMiningChannel),
            MESSAGE_TYPE_OPEN_EXTENDED_MINING_CHANNEL_SUCCESS => {
                Ok(MiningTypes::OpenExtendedMiningChannelSuccess)
            }
            MESSAGE_TYPE_OPEN_MINING_CHANNEL_ERROR => Ok(MiningTypes::OpenMiningChannelError),
            MESSAGE_TYPE_OPEN_STANDARD_MINING_CHANNEL => Ok(MiningTypes::OpenStandardMiningChannel),
            MESSAGE_TYPE_OPEN_STANDARD_MINING_CHANNEL_SUCCESS => {
                Ok(MiningTypes::OpenStandardMiningChannelSuccess)
            }
            MESSAGE_TYPE_SET_CUSTOM_MINING_JOB => Ok(MiningTypes::SetCustomMiningJob),
            MESSAGE_TYPE_SET_CUSTOM_MINING_JOB_ERROR => Ok(MiningTypes::SetCustomMiningJobError),
            MESSAGE_TYPE_SET_CUSTOM_MINING_JOB_SUCCESS => {
                Ok(MiningTypes::SetCustomMiningJobSuccess)
            }
            MESSAGE_TYPE_SET_EXTRANONCE_PREFIX => Ok(MiningTypes::SetExtranoncePrefix),
            MESSAGE_TYPE_SET_GROUP_CHANNEL => Ok(MiningTypes::SetGroupChannel),
            MESSAGE_TYPE_MINING_SET_NEW_PREV_HASH => Ok(MiningTypes::SetNewPrevHash),
            MESSAGE_TYPE_SET_TARGET => Ok(MiningTypes::SetTarget),
            MESSAGE_TYPE_SUBMIT_SHARES_ERROR => Ok(MiningTypes::SubmitSharesError),
            MESSAGE_TYPE_SUBMIT_SHARES_EXTENDED => Ok(MiningTypes::SubmitSharesExtended),
            MESSAGE_TYPE_SUBMIT_SHARES_STANDARD => Ok(MiningTypes::SubmitSharesStandard),
            MESSAGE_TYPE_SUBMIT_SHARES_SUCCESS => Ok(MiningTypes::SubmitSharesSuccess),
            MESSAGE_TYPE_UPDATE_CHANNEL => Ok(MiningTypes::UpdateChannel),
            MESSAGE_TYPE_UPDATE_CHANNEL_ERROR => Ok(MiningTypes::UpdateChannelError),
            MESSAGE_TYPE_SETUP_CONNECTION => Err(ParserError::UnexpectedMessage(v)),
            _ => Err(ParserError::UnexpectedMessage(v)),
        }
    }
}

impl<'a> TryFrom<(u8, &'a mut [u8])> for Mining<'a> {
    type Error = ParserError;

    fn try_from(v: (u8, &'a mut [u8])) -> Result<Self, Self::Error> {
        let msg_type: MiningTypes = v.0.try_into()?;
        match msg_type {
            MiningTypes::CloseChannel => {
                let message: CloseChannel = from_bytes(v.1)?;
                Ok(Mining::CloseChannel(message))
            }
            MiningTypes::NewExtendedMiningJob => {
                let message: NewExtendedMiningJob = from_bytes(v.1)?;
                Ok(Mining::NewExtendedMiningJob(message))
            }
            MiningTypes::NewMiningJob => {
                let message: NewMiningJob = from_bytes(v.1)?;
                Ok(Mining::NewMiningJob(message))
            }
            MiningTypes::OpenExtendedMiningChannel => {
                let message: OpenExtendedMiningChannel = from_bytes(v.1)?;
                Ok(Mining::OpenExtendedMiningChannel(message))
            }
            MiningTypes::OpenExtendedMiningChannelSuccess => {
                let message: OpenExtendedMiningChannelSuccess = from_bytes(v.1)?;
                Ok(Mining::OpenExtendedMiningChannelSuccess(message))
            }
            MiningTypes::OpenMiningChannelError => {
                let message: OpenMiningChannelError = from_bytes(v.1)?;
                Ok(Mining::OpenMiningChannelError(message))
            }
            MiningTypes::OpenStandardMiningChannel => {
                let message: OpenStandardMiningChannel = from_bytes(v.1)?;
                Ok(Mining::OpenStandardMiningChannel(message))
            }
            MiningTypes::OpenStandardMiningChannelSuccess => {
                let message: OpenStandardMiningChannelSuccess = from_bytes(v.1)?;
                Ok(Mining::OpenStandardMiningChannelSuccess(message))
            }
            MiningTypes::SetCustomMiningJob => {
                let message: SetCustomMiningJob = from_bytes(v.1)?;
                Ok(Mining::SetCustomMiningJob(message))
            }
            MiningTypes::SetCustomMiningJobError => {
                let message: SetCustomMiningJobError = from_bytes(v.1)?;
                Ok(Mining::SetCustomMiningJobError(message))
            }
            MiningTypes::SetCustomMiningJobSuccess => {
                let message: SetCustomMiningJobSuccess = from_bytes(v.1)?;
                Ok(Mining::SetCustomMiningJobSuccess(message))
            }
            MiningTypes::SetExtranoncePrefix => {
                let message: SetExtranoncePrefix = from_bytes(v.1)?;
                Ok(Mining::SetExtranoncePrefix(message))
            }
            MiningTypes::SetGroupChannel => {
                let message: SetGroupChannel = from_bytes(v.1)?;
                Ok(Mining::SetGroupChannel(message))
            }
            MiningTypes::SetNewPrevHash => {
                let message: MiningSetNewPrevHash = from_bytes(v.1)?;
                Ok(Mining::SetNewPrevHash(message))
            }
            MiningTypes::SetTarget => {
                let message: SetTarget = from_bytes(v.1)?;
                Ok(Mining::SetTarget(message))
            }
            MiningTypes::SubmitSharesError => {
                let message: SubmitSharesError = from_bytes(v.1)?;
                Ok(Mining::SubmitSharesError(message))
            }
            MiningTypes::SubmitSharesExtended => {
                let message: SubmitSharesExtended = from_bytes(v.1)?;
                Ok(Mining::SubmitSharesExtended(message))
            }
            MiningTypes::SubmitSharesStandard => {
                let message: SubmitSharesStandard = from_bytes(v.1)?;
                Ok(Mining::SubmitSharesStandard(message))
            }
            MiningTypes::SubmitSharesSuccess => {
                let message: SubmitSharesSuccess = from_bytes(v.1)?;
                Ok(Mining::SubmitSharesSuccess(message))
            }
            MiningTypes::UpdateChannel => {
                let message: UpdateChannel = from_bytes(v.1)?;
                Ok(Mining::UpdateChannel(message))
            }
            MiningTypes::UpdateChannelError => {
                let message: UpdateChannelError = from_bytes(v.1)?;
                Ok(Mining::UpdateChannelError(message))
            }
        }
    }
}

/// Extension message types enum for Extensions Negotiation (extension_type=0x0001)
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
pub enum ExtensionsNegotiationTypes {
    RequestExtensions = MESSAGE_TYPE_REQUEST_EXTENSIONS,
    RequestExtensionsSuccess = MESSAGE_TYPE_REQUEST_EXTENSIONS_SUCCESS,
    RequestExtensionsError = MESSAGE_TYPE_REQUEST_EXTENSIONS_ERROR,
}

impl TryFrom<u8> for ExtensionsNegotiationTypes {
    type Error = ParserError;

    fn try_from(v: u8) -> Result<ExtensionsNegotiationTypes, ParserError> {
        match v {
            MESSAGE_TYPE_REQUEST_EXTENSIONS => Ok(ExtensionsNegotiationTypes::RequestExtensions),
            MESSAGE_TYPE_REQUEST_EXTENSIONS_SUCCESS => {
                Ok(ExtensionsNegotiationTypes::RequestExtensionsSuccess)
            }
            MESSAGE_TYPE_REQUEST_EXTENSIONS_ERROR => {
                Ok(ExtensionsNegotiationTypes::RequestExtensionsError)
            }
            _ => Err(ParserError::UnexpectedMessage(v)),
        }
    }
}

/// TryFrom implementation for parsing Extensions from (extension_type, msg_type, payload)
///
/// Note: The channel_msg bit (bit 15) is automatically stripped from extension_type
/// to ensure correct matching regardless of whether the caller passes the raw header
/// value or a pre-processed one.
impl<'a> TryFrom<(u16, u8, &'a mut [u8])> for Extensions<'a> {
    type Error = ParserError;

    fn try_from(v: (u16, u8, &'a mut [u8])) -> Result<Self, Self::Error> {
        // Remove the channel_msg bit (bit 15) from extension_type to ensure correct matching
        const CHANNEL_MSG_MASK: u16 = 0b1000_0000_0000_0000;
        let extension_type = v.0 & !CHANNEL_MSG_MASK;
        let msg_type = v.1;
        let payload = v.2;

        match extension_type {
            EXTENSION_TYPE_EXTENSIONS_NEGOTIATION => {
                let msg_enum: ExtensionsNegotiationTypes = msg_type.try_into()?;
                match msg_enum {
                    ExtensionsNegotiationTypes::RequestExtensions => {
                        let message: RequestExtensions = from_bytes(payload)?;
                        Ok(Extensions::ExtensionsNegotiation(
                            ExtensionsNegotiation::RequestExtensions(message),
                        ))
                    }
                    ExtensionsNegotiationTypes::RequestExtensionsSuccess => {
                        let message: RequestExtensionsSuccess = from_bytes(payload)?;
                        Ok(Extensions::ExtensionsNegotiation(
                            ExtensionsNegotiation::RequestExtensionsSuccess(message),
                        ))
                    }
                    ExtensionsNegotiationTypes::RequestExtensionsError => {
                        let message: RequestExtensionsError = from_bytes(payload)?;
                        Ok(Extensions::ExtensionsNegotiation(
                            ExtensionsNegotiation::RequestExtensionsError(message),
                        ))
                    }
                }
            }
            // Neither defines an extension message: 0 is the core protocol, and this extension
            // only adds TLV fields to other messages.
            0 | EXTENSION_TYPE_WORKER_HASHRATE_TRACKING => {
                Err(ParserError::UnexpectedMessage(msg_type))
            }
            _ => Err(ParserError::UnknownExtension(extension_type)),
        }
    }
}

/// A parser of messages that a Mining Device could send
#[derive(Clone, Debug)]
pub enum MiningDeviceMessages<'a> {
    Common(CommonMessages<'a>),
    Mining(Mining<'a>),
    Extensions(Extensions<'a>),
}

#[derive(Clone, Debug)]
pub enum MiningDeviceMessagesOwned {
    Common(CommonMessagesOwned),
    Mining(MiningOwned),
    Extensions(ExtensionsOwned),
}

impl<'decoder> From<MiningDeviceMessages<'decoder>> for EncodableField<'decoder> {
    fn from(m: MiningDeviceMessages<'decoder>) -> Self {
        match m {
            MiningDeviceMessages::Common(a) => a.into(),
            MiningDeviceMessages::Mining(a) => a.into(),
            MiningDeviceMessages::Extensions(a) => a.into(),
        }
    }
}

impl<'decoder> From<MiningDeviceMessagesOwned> for EncodableField<'decoder> {
    fn from(m: MiningDeviceMessagesOwned) -> Self {
        match m {
            MiningDeviceMessagesOwned::Common(a) => a.into(),
            MiningDeviceMessagesOwned::Mining(a) => a.into(),
            MiningDeviceMessagesOwned::Extensions(a) => a.into(),
        }
    }
}

impl GetSize for MiningDeviceMessages<'_> {
    fn get_size(&self) -> usize {
        match self {
            MiningDeviceMessages::Common(a) => a.get_size(),
            MiningDeviceMessages::Mining(a) => a.get_size(),
            MiningDeviceMessages::Extensions(a) => a.get_size(),
        }
    }
}

impl GetSize for MiningDeviceMessagesOwned {
    fn get_size(&self) -> usize {
        match self {
            MiningDeviceMessagesOwned::Common(a) => a.get_size(),
            MiningDeviceMessagesOwned::Mining(a) => a.get_size(),
            MiningDeviceMessagesOwned::Extensions(a) => a.get_size(),
        }
    }
}
impl<'a> TryFrom<(u8, &'a mut [u8])> for MiningDeviceMessages<'a> {
    type Error = ParserError;

    fn try_from(v: (u8, &'a mut [u8])) -> Result<Self, Self::Error> {
        let is_common: Result<CommonMessageTypes, ParserError> = v.0.try_into();
        let is_mining: Result<MiningTypes, ParserError> = v.0.try_into();
        match (is_common, is_mining) {
            (Ok(_), Err(_)) => Ok(Self::Common(v.try_into()?)),
            (Err(_), Ok(_)) => Ok(Self::Mining(v.try_into()?)),
            (Err(e), Err(_)) => Err(e),
            // This is an impossible state is safe to panic here
            (Ok(_), Ok(_)) => panic!(),
        }
    }
}

/// A parser of all possible SV2 messages
#[derive(Clone, Debug)]
pub enum AnyMessage<'a> {
    Common(CommonMessages<'a>),
    Mining(Mining<'a>),
    JobDeclaration(JobDeclaration<'a>),
    TemplateDistribution(TemplateDistribution<'a>),
    Extensions(Extensions<'a>),
}

#[derive(Clone, Debug)]
pub enum AnyMessageOwned {
    Common(CommonMessagesOwned),
    Mining(MiningOwned),
    JobDeclaration(JobDeclarationOwned),
    TemplateDistribution(TemplateDistributionOwned),
    Extensions(ExtensionsOwned),
}

impl fmt::Display for AnyMessage<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AnyMessage::Common(m) => write!(f, "CommonMessage: {m}"),
            AnyMessage::Mining(m) => write!(f, "MiningMessage: {m}"),
            AnyMessage::JobDeclaration(m) => write!(f, "JobDeclarationMessage: {m}"),
            AnyMessage::TemplateDistribution(m) => write!(f, "TemplateDistributionMessage: {m}"),
            AnyMessage::Extensions(m) => write!(f, "ExtensionsMessage: {m}"),
        }
    }
}

impl fmt::Display for AnyMessageOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AnyMessageOwned::Common(m) => write!(f, "CommonMessage: {m}"),
            AnyMessageOwned::Mining(m) => write!(f, "MiningMessage: {m}"),
            AnyMessageOwned::JobDeclaration(m) => write!(f, "JobDeclarationMessage: {m}"),
            AnyMessageOwned::TemplateDistribution(m) => {
                write!(f, "TemplateDistributionMessage: {m}")
            }
            AnyMessageOwned::Extensions(m) => write!(f, "ExtensionsMessage: {m}"),
        }
    }
}

impl<'a> TryFrom<MiningDeviceMessages<'a>> for AnyMessage<'a> {
    type Error = ParserError;

    fn try_from(value: MiningDeviceMessages<'a>) -> Result<Self, Self::Error> {
        match value {
            MiningDeviceMessages::Common(m) => Ok(AnyMessage::Common(m)),
            MiningDeviceMessages::Mining(m) => Ok(AnyMessage::Mining(m)),
            MiningDeviceMessages::Extensions(m) => Ok(AnyMessage::Extensions(m)),
        }
    }
}

impl From<MiningDeviceMessagesOwned> for AnyMessageOwned {
    fn from(value: MiningDeviceMessagesOwned) -> Self {
        match value {
            MiningDeviceMessagesOwned::Common(m) => AnyMessageOwned::Common(m),
            MiningDeviceMessagesOwned::Mining(m) => AnyMessageOwned::Mining(m),
            MiningDeviceMessagesOwned::Extensions(m) => AnyMessageOwned::Extensions(m),
        }
    }
}

impl<'decoder> From<AnyMessage<'decoder>> for EncodableField<'decoder> {
    fn from(m: AnyMessage<'decoder>) -> Self {
        match m {
            AnyMessage::Common(a) => a.into(),
            AnyMessage::Mining(a) => a.into(),
            AnyMessage::JobDeclaration(a) => a.into(),
            AnyMessage::TemplateDistribution(a) => a.into(),
            AnyMessage::Extensions(a) => a.into(),
        }
    }
}

impl<'decoder> From<AnyMessageOwned> for EncodableField<'decoder> {
    fn from(m: AnyMessageOwned) -> Self {
        match m {
            AnyMessageOwned::Common(a) => a.into(),
            AnyMessageOwned::Mining(a) => a.into(),
            AnyMessageOwned::JobDeclaration(a) => a.into(),
            AnyMessageOwned::TemplateDistribution(a) => a.into(),
            AnyMessageOwned::Extensions(a) => a.into(),
        }
    }
}

impl GetSize for AnyMessage<'_> {
    fn get_size(&self) -> usize {
        match self {
            AnyMessage::Common(a) => a.get_size(),
            AnyMessage::Mining(a) => a.get_size(),
            AnyMessage::JobDeclaration(a) => a.get_size(),
            AnyMessage::TemplateDistribution(a) => a.get_size(),
            AnyMessage::Extensions(a) => a.get_size(),
        }
    }
}

impl GetSize for AnyMessageOwned {
    fn get_size(&self) -> usize {
        match self {
            AnyMessageOwned::Common(a) => a.get_size(),
            AnyMessageOwned::Mining(a) => a.get_size(),
            AnyMessageOwned::JobDeclaration(a) => a.get_size(),
            AnyMessageOwned::TemplateDistribution(a) => a.get_size(),
            AnyMessageOwned::Extensions(a) => a.get_size(),
        }
    }
}

impl IsSv2Message for AnyMessage<'_> {
    fn message_type(&self) -> u8 {
        match self {
            AnyMessage::Common(a) => a.message_type(),
            AnyMessage::Mining(a) => a.message_type(),
            AnyMessage::JobDeclaration(a) => a.message_type(),
            AnyMessage::TemplateDistribution(a) => a.message_type(),
            AnyMessage::Extensions(a) => a.message_type(),
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            AnyMessage::Common(a) => a.channel_bit(),
            AnyMessage::Mining(a) => a.channel_bit(),
            AnyMessage::JobDeclaration(a) => a.channel_bit(),
            AnyMessage::TemplateDistribution(a) => a.channel_bit(),
            AnyMessage::Extensions(a) => a.channel_bit(),
        }
    }

    fn extension_type(&self) -> u16 {
        match self {
            AnyMessage::Common(a) => a.extension_type(),
            AnyMessage::Mining(a) => a.extension_type(),
            AnyMessage::JobDeclaration(a) => a.extension_type(),
            AnyMessage::TemplateDistribution(a) => a.extension_type(),
            AnyMessage::Extensions(a) => a.extension_type(),
        }
    }
}

impl IsSv2Message for AnyMessageOwned {
    fn message_type(&self) -> u8 {
        match self {
            AnyMessageOwned::Common(a) => a.message_type(),
            AnyMessageOwned::Mining(a) => a.message_type(),
            AnyMessageOwned::JobDeclaration(a) => a.message_type(),
            AnyMessageOwned::TemplateDistribution(a) => a.message_type(),
            AnyMessageOwned::Extensions(a) => a.message_type(),
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            AnyMessageOwned::Common(a) => a.channel_bit(),
            AnyMessageOwned::Mining(a) => a.channel_bit(),
            AnyMessageOwned::JobDeclaration(a) => a.channel_bit(),
            AnyMessageOwned::TemplateDistribution(a) => a.channel_bit(),
            AnyMessageOwned::Extensions(a) => a.channel_bit(),
        }
    }

    fn extension_type(&self) -> u16 {
        match self {
            AnyMessageOwned::Common(a) => a.extension_type(),
            AnyMessageOwned::Mining(a) => a.extension_type(),
            AnyMessageOwned::JobDeclaration(a) => a.extension_type(),
            AnyMessageOwned::TemplateDistribution(a) => a.extension_type(),
            AnyMessageOwned::Extensions(a) => a.extension_type(),
        }
    }
}

impl IsSv2Message for MiningDeviceMessages<'_> {
    fn message_type(&self) -> u8 {
        match self {
            MiningDeviceMessages::Common(a) => a.message_type(),
            MiningDeviceMessages::Mining(a) => a.message_type(),
            MiningDeviceMessages::Extensions(a) => a.message_type(),
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            MiningDeviceMessages::Common(a) => a.channel_bit(),
            MiningDeviceMessages::Mining(a) => a.channel_bit(),
            MiningDeviceMessages::Extensions(a) => a.channel_bit(),
        }
    }

    fn extension_type(&self) -> u16 {
        match self {
            MiningDeviceMessages::Common(a) => a.extension_type(),
            MiningDeviceMessages::Mining(a) => a.extension_type(),
            MiningDeviceMessages::Extensions(a) => a.extension_type(),
        }
    }
}

impl IsSv2Message for MiningDeviceMessagesOwned {
    fn message_type(&self) -> u8 {
        match self {
            MiningDeviceMessagesOwned::Common(a) => a.message_type(),
            MiningDeviceMessagesOwned::Mining(a) => a.message_type(),
            MiningDeviceMessagesOwned::Extensions(a) => a.message_type(),
        }
    }

    fn channel_bit(&self) -> bool {
        match self {
            MiningDeviceMessagesOwned::Common(a) => a.channel_bit(),
            MiningDeviceMessagesOwned::Mining(a) => a.channel_bit(),
            MiningDeviceMessagesOwned::Extensions(a) => a.channel_bit(),
        }
    }

    fn extension_type(&self) -> u16 {
        match self {
            MiningDeviceMessagesOwned::Common(a) => a.extension_type(),
            MiningDeviceMessagesOwned::Mining(a) => a.extension_type(),
            MiningDeviceMessagesOwned::Extensions(a) => a.extension_type(),
        }
    }
}

/// Decodes a frame's payload according to its `Header`.
///
/// The header's extension_type selects between Extensions messages and the standard protocol
/// messages (extension_type == 0). The payload must be exactly as long as the header declares,
/// and the header's channel_msg bit must match the one the decoded message type defines.
impl<'a> TryFrom<(Header, &'a mut [u8])> for AnyMessage<'a> {
    type Error = ParserError;

    fn try_from(v: (Header, &'a mut [u8])) -> Result<Self, Self::Error> {
        let (header, payload) = v;
        if payload.len() != header.payload_length() {
            return Err(ParserError::PayloadLengthMismatch {
                declared: header.payload_length(),
                actual: payload.len(),
            });
        }
        let message = Self::decode_payload(header, payload)?;
        if message.channel_bit() != header.channel_msg() {
            return Err(ParserError::ChannelBitMismatch {
                extension_type: header.ext_type_without_channel_msg(),
                message_type: header.msg_type(),
                channel_msg: header.channel_msg(),
            });
        }
        Ok(message)
    }
}

impl<'a> AnyMessage<'a> {
    fn decode_payload(header: Header, payload: &'a mut [u8]) -> Result<Self, ParserError> {
        let extension_type = header.ext_type_without_channel_msg();
        let message_type = header.msg_type();

        // Try to parse as Extensions message first (if extension_type != 0)
        if extension_type != 0 {
            return (extension_type, message_type, payload)
                .try_into()
                .map(Self::Extensions);
        }

        // Fall back to standard protocol message parsing (extension_type == 0)
        let is_common: Result<CommonMessageTypes, ParserError> = message_type.try_into();
        let is_mining: Result<MiningTypes, ParserError> = message_type.try_into();
        let is_job_declaration: Result<JobDeclarationTypes, ParserError> = message_type.try_into();
        let is_template_distribution: Result<TemplateDistributionTypes, ParserError> =
            message_type.try_into();

        match (
            is_common,
            is_mining,
            is_job_declaration,
            is_template_distribution,
        ) {
            (Ok(_), Err(_), Err(_), Err(_)) => {
                Ok(Self::Common((message_type, payload).try_into()?))
            }
            (Err(_), Ok(_), Err(_), Err(_)) => {
                Ok(Self::Mining((message_type, payload).try_into()?))
            }
            (Err(_), Err(_), Ok(_), Err(_)) => {
                Ok(Self::JobDeclaration((message_type, payload).try_into()?))
            }
            (Err(_), Err(_), Err(_), Ok(_)) => Ok(Self::TemplateDistribution(
                (message_type, payload).try_into()?,
            )),
            (Err(e), Err(_), Err(_), Err(_)) => Err(e),
            // This is an impossible state is safe to panic here
            _ => panic!(),
        }
    }
}

impl<'a> From<SetupConnection<'a>> for CommonMessages<'a> {
    fn from(v: SetupConnection<'a>) -> Self {
        CommonMessages::SetupConnection(v)
    }
}

impl From<SetupConnectionOwned> for CommonMessagesOwned {
    fn from(v: SetupConnectionOwned) -> Self {
        CommonMessagesOwned::SetupConnection(v)
    }
}

impl From<SetupConnectionSuccess> for CommonMessages<'_> {
    fn from(v: SetupConnectionSuccess) -> Self {
        CommonMessages::SetupConnectionSuccess(v)
    }
}

impl From<SetupConnectionSuccess> for CommonMessagesOwned {
    fn from(v: SetupConnectionSuccess) -> Self {
        CommonMessagesOwned::SetupConnectionSuccess(v.into_owned())
    }
}

impl<'a> From<SetupConnectionError<'a>> for CommonMessages<'a> {
    fn from(v: SetupConnectionError<'a>) -> Self {
        CommonMessages::SetupConnectionError(v)
    }
}

impl From<SetupConnectionErrorOwned> for CommonMessagesOwned {
    fn from(v: SetupConnectionErrorOwned) -> Self {
        CommonMessagesOwned::SetupConnectionError(v)
    }
}

impl<'a> From<RequestExtensions<'a>> for Extensions<'a> {
    fn from(v: RequestExtensions<'a>) -> Self {
        Extensions::ExtensionsNegotiation(ExtensionsNegotiation::RequestExtensions(v))
    }
}

impl From<RequestExtensionsOwned> for ExtensionsOwned {
    fn from(v: RequestExtensionsOwned) -> Self {
        ExtensionsOwned::ExtensionsNegotiation(ExtensionsNegotiationOwned::RequestExtensions(v))
    }
}

impl<'a> From<RequestExtensionsSuccess<'a>> for Extensions<'a> {
    fn from(v: RequestExtensionsSuccess<'a>) -> Self {
        Extensions::ExtensionsNegotiation(ExtensionsNegotiation::RequestExtensionsSuccess(v))
    }
}

impl From<RequestExtensionsSuccessOwned> for ExtensionsOwned {
    fn from(v: RequestExtensionsSuccessOwned) -> Self {
        ExtensionsOwned::ExtensionsNegotiation(
            ExtensionsNegotiationOwned::RequestExtensionsSuccess(v),
        )
    }
}

impl<'a> From<RequestExtensionsError<'a>> for Extensions<'a> {
    fn from(v: RequestExtensionsError<'a>) -> Self {
        Extensions::ExtensionsNegotiation(ExtensionsNegotiation::RequestExtensionsError(v))
    }
}

impl From<RequestExtensionsErrorOwned> for ExtensionsOwned {
    fn from(v: RequestExtensionsErrorOwned) -> Self {
        ExtensionsOwned::ExtensionsNegotiation(ExtensionsNegotiationOwned::RequestExtensionsError(
            v,
        ))
    }
}

impl<'a> From<OpenStandardMiningChannel<'a>> for Mining<'a> {
    fn from(v: OpenStandardMiningChannel<'a>) -> Self {
        Mining::OpenStandardMiningChannel(v)
    }
}

impl From<OpenStandardMiningChannelOwned> for MiningOwned {
    fn from(v: OpenStandardMiningChannelOwned) -> Self {
        MiningOwned::OpenStandardMiningChannel(v)
    }
}

impl<'a> From<UpdateChannel<'a>> for Mining<'a> {
    fn from(v: UpdateChannel<'a>) -> Self {
        Mining::UpdateChannel(v)
    }
}

impl From<UpdateChannelOwned> for MiningOwned {
    fn from(v: UpdateChannelOwned) -> Self {
        MiningOwned::UpdateChannel(v)
    }
}

impl<'a> From<OpenStandardMiningChannelSuccess<'a>> for Mining<'a> {
    fn from(v: OpenStandardMiningChannelSuccess<'a>) -> Self {
        Mining::OpenStandardMiningChannelSuccess(v)
    }
}

impl From<OpenStandardMiningChannelSuccessOwned> for MiningOwned {
    fn from(v: OpenStandardMiningChannelSuccessOwned) -> Self {
        MiningOwned::OpenStandardMiningChannelSuccess(v)
    }
}

impl<'a, T: Into<CommonMessages<'a>>> From<T> for AnyMessage<'a> {
    fn from(v: T) -> Self {
        AnyMessage::Common(v.into())
    }
}

impl<T: Into<CommonMessagesOwned>> From<T> for AnyMessageOwned {
    fn from(v: T) -> Self {
        AnyMessageOwned::Common(v.into())
    }
}

impl<'a, T: Into<CommonMessages<'a>>> From<T> for MiningDeviceMessages<'a> {
    fn from(v: T) -> Self {
        MiningDeviceMessages::Common(v.into())
    }
}

impl<T: Into<CommonMessagesOwned>> From<T> for MiningDeviceMessagesOwned {
    fn from(v: T) -> Self {
        MiningDeviceMessagesOwned::Common(v.into())
    }
}

impl<'decoder> TryFrom<AnyMessage<'decoder>> for MessageFrame<AnyMessage<'decoder>> {
    type Error = ParserError;

    fn try_from(v: AnyMessage<'decoder>) -> Result<Self, ParserError> {
        let extension_type = v.extension_type();
        let channel_bit = v.channel_bit();
        let message_type = v.message_type();
        MessageFrame::from_message(v, message_type, extension_type, channel_bit)
            .map_err(ParserError::BadPayloadSize)
    }
}

impl TryFrom<AnyMessageOwned> for MessageFrame<AnyMessageOwned> {
    type Error = ParserError;

    fn try_from(v: AnyMessageOwned) -> Result<Self, ParserError> {
        let extension_type = v.extension_type();
        let channel_bit = v.channel_bit();
        let message_type = v.message_type();
        MessageFrame::from_message(v, message_type, extension_type, channel_bit)
            .map_err(ParserError::BadPayloadSize)
    }
}

macro_rules! impl_owned_frame_try_from {
    ($message:ty) => {
        impl TryFrom<$message> for MessageFrame<$message> {
            type Error = ParserError;

            fn try_from(v: $message) -> Result<Self, ParserError> {
                let extension_type = v.extension_type();
                let channel_bit = v.channel_bit();
                let message_type = v.message_type();
                MessageFrame::from_message(v, message_type, extension_type, channel_bit)
                    .map_err(ParserError::BadPayloadSize)
            }
        }
    };
}

impl_owned_frame_try_from!(CommonMessagesOwned);
impl_owned_frame_try_from!(MiningOwned);
impl_owned_frame_try_from!(JobDeclarationOwned);
impl_owned_frame_try_from!(TemplateDistributionOwned);
impl_owned_frame_try_from!(ExtensionsOwned);

impl<'decoder> TryFrom<MiningDeviceMessages<'decoder>>
    for MessageFrame<MiningDeviceMessages<'decoder>>
{
    type Error = ParserError;

    fn try_from(v: MiningDeviceMessages<'decoder>) -> Result<Self, ParserError> {
        let extension_type = v.extension_type();
        let channel_bit = v.channel_bit();
        let message_type = v.message_type();
        MessageFrame::from_message(v, message_type, extension_type, channel_bit)
            .map_err(ParserError::BadPayloadSize)
    }
}

impl TryFrom<MiningDeviceMessagesOwned> for MessageFrame<MiningDeviceMessagesOwned> {
    type Error = ParserError;

    fn try_from(v: MiningDeviceMessagesOwned) -> Result<Self, ParserError> {
        let extension_type = v.extension_type();
        let channel_bit = v.channel_bit();
        let message_type = v.message_type();
        MessageFrame::from_message(v, message_type, extension_type, channel_bit)
            .map_err(ParserError::BadPayloadSize)
    }
}

impl<'decoder> TryFrom<TemplateDistribution<'decoder>>
    for MessageFrame<TemplateDistribution<'decoder>>
{
    type Error = ParserError;

    fn try_from(v: TemplateDistribution<'decoder>) -> Result<Self, ParserError> {
        let extension_type = 0;
        let channel_bit = v.channel_bit();
        let message_type = v.message_type();
        MessageFrame::from_message(v, message_type, extension_type, channel_bit)
            .map_err(ParserError::BadPayloadSize)
    }
}

impl<'decoder> Deserialize<'decoder> for AnyMessageOwned {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }

    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}

impl<'decoder> Deserialize<'decoder> for MiningDeviceMessagesOwned {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }

    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}

impl<'decoder> Deserialize<'decoder> for CommonMessagesOwned {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }

    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}

impl<'decoder> Deserialize<'decoder> for MiningOwned {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }

    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}

impl<'decoder> Deserialize<'decoder> for JobDeclarationOwned {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }

    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}

impl<'decoder> Deserialize<'decoder> for TemplateDistributionOwned {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }

    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}

impl<'decoder> Deserialize<'decoder> for ExtensionsOwned {
    fn get_structure(_v: &[u8]) -> core::result::Result<Vec<FieldMarker>, binary_sv2::Error> {
        unimplemented!()
    }

    fn from_decoded_fields(
        _v: Vec<DecodableField<'decoder>>,
    ) -> core::result::Result<Self, binary_sv2::Error> {
        unimplemented!()
    }
}

impl TryFrom<AnyMessageOwned> for MiningDeviceMessagesOwned {
    type Error = ParserError;

    fn try_from(value: AnyMessageOwned) -> Result<Self, ParserError> {
        match value {
            AnyMessageOwned::Common(message) => Ok(Self::Common(message)),
            AnyMessageOwned::Mining(message) => Ok(Self::Mining(message)),
            AnyMessageOwned::JobDeclaration(_) => Err(ParserError::UnexpectedPoolMessage),
            AnyMessageOwned::TemplateDistribution(_) => Err(ParserError::UnexpectedPoolMessage),
            AnyMessageOwned::Extensions(message) => Ok(Self::Extensions(message)),
        }
    }
}

impl<'a> TryFrom<AnyMessage<'a>> for MiningDeviceMessages<'a> {
    type Error = ParserError;

    fn try_from(value: AnyMessage<'a>) -> Result<Self, ParserError> {
        match value {
            AnyMessage::Common(message) => Ok(Self::Common(message)),
            AnyMessage::Mining(message) => Ok(Self::Mining(message)),
            AnyMessage::JobDeclaration(_) => Err(ParserError::UnexpectedPoolMessage),
            AnyMessage::TemplateDistribution(_) => Err(ParserError::UnexpectedPoolMessage),
            AnyMessage::Extensions(message) => Ok(Self::Extensions(message)),
        }
    }
}

#[cfg(test)]
mod test {
    use crate::{
        parse_message_frame_with_tlvs, AnyMessage, CommonMessages, Extensions,
        ExtensionsNegotiation, JobDeclaration, Mining, ParserError, Tlv, TlvError,
    };
    use alloc::vec;
    use alloc::vec::Vec;
    use binary_sv2::{Seq0255, Seq064K, Str0255, Sv2Option, B0255, B032, B064K, U256};
    use codec_sv2::{EncodableFrame, MessageFrame};
    use common_messages_sv2::{
        MESSAGE_TYPE_CHANNEL_ENDPOINT_CHANGED, MESSAGE_TYPE_SETUP_CONNECTION_SUCCESS,
    };
    use core::convert::{TryFrom, TryInto};
    use extensions_sv2::{RequestExtensions, EXTENSION_TYPE_EXTENSIONS_NEGOTIATION};
    use framing_sv2::header::Header;
    use job_declaration_sv2::PushSolution;
    use mining_sv2::{
        NewMiningJob, SetCustomMiningJob, SetCustomMiningJobError, SetCustomMiningJobSuccess,
    };

    pub type Message<'a> = AnyMessage<'a>;
    pub type StdFrame<'a> = MessageFrame<Message<'a>>;

    #[test]
    fn request_extensions_serialization() {
        // Test that Extensions messages have extension_type set to 1 (0x0001)
        let request_extensions = RequestExtensions {
            request_id: 0,
            requested_extensions: Seq064K::new(vec![2]).unwrap(),
        };
        let extensions_message = AnyMessage::Extensions(Extensions::ExtensionsNegotiation(
            ExtensionsNegotiation::RequestExtensions(request_extensions),
        ));
        let frame = StdFrame::try_from(extensions_message).unwrap();
        let mut buffer = [0; 0xffff];
        let encoded_length = frame.encoded_length();
        frame.encode_into(&mut buffer[..encoded_length]).unwrap();

        // Verify extension_type is 1 (0x0001)
        let extension_type = extract_extension_type(&buffer[..encoded_length]);
        assert_eq!(
            extension_type, EXTENSION_TYPE_EXTENSIONS_NEGOTIATION,
            "Extension type should be 0x0001 for Extensions Negotiation messages"
        );

        // Verify message_type is 0 for RequestExtensions
        let message_type = extract_message_type(&buffer[..encoded_length]);
        assert_eq!(
            message_type, 0,
            "Message type should be 0 for RequestExtensions"
        );
    }

    #[test]
    fn new_mining_job_serialization() {
        const CORRECTLY_SERIALIZED_MSG: &[u8] = &[
            0, 128, 21, 49, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 1, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18,
            19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40,
            41, 42, 43, 44, 45, 46, 47, 48,
        ];
        let merkle_root = <Vec<u8>>::from_iter(17_u8..(17 + 32));
        let mining_message = AnyMessage::Mining(Mining::NewMiningJob(NewMiningJob {
            channel_id: u32::from_le_bytes([1, 2, 3, 4]),
            job_id: u32::from_le_bytes([5, 6, 7, 8]),
            ntime_start: Sv2Option::new(Some(u32::from_le_bytes([9, 10, 11, 12]))),
            version: u32::from_le_bytes([13, 14, 15, 16]),
            merkle_root: U256::try_from(merkle_root.as_slice()).unwrap(),
        }));
        message_serialization_check(mining_message, CORRECTLY_SERIALIZED_MSG);
    }

    #[test]
    fn set_custom_mining_job_messages_use_channel_msg_bit() {
        let token = [3_u8];
        let prev_hash = <Vec<u8>>::from_iter(5_u8..37);
        let coinbase_prefix = [41_u8];
        let coinbase_tx_outputs = [43_u8];
        let messages = [
            Mining::SetCustomMiningJob(SetCustomMiningJob {
                channel_id: 1,
                request_id: 2,
                token: B0255::try_from(token.as_slice()).unwrap(),
                version: 4,
                prev_hash: U256::try_from(prev_hash.as_slice()).unwrap(),
                ntime_start: 38,
                nbits: 39,
                coinbase_tx_version: 40,
                coinbase_prefix: B0255::try_from(coinbase_prefix.as_slice()).unwrap(),
                coinbase_tx_input_n_sequence: 42,
                coinbase_tx_outputs: B064K::try_from(coinbase_tx_outputs.as_slice()).unwrap(),
                coinbase_tx_locktime: 44,
                merkle_path: Seq0255::new(Vec::new()).unwrap(),
            }),
            Mining::SetCustomMiningJobSuccess(SetCustomMiningJobSuccess {
                channel_id: 1,
                request_id: 2,
                job_id: 3,
            }),
            Mining::SetCustomMiningJobError(SetCustomMiningJobError {
                channel_id: 1,
                request_id: 2,
                error_code: Str0255::try_from("invalid-channel-id").unwrap(),
            }),
        ];

        for message in messages {
            let frame = StdFrame::try_from(AnyMessage::Mining(message)).unwrap();
            let mut buffer = [0; 0xffff];
            let encoded_frame_length = frame.encoded_length();
            frame
                .encode_into(&mut buffer[..encoded_frame_length])
                .unwrap();

            assert!(
                is_channel_msg(&buffer[..encoded_frame_length]),
                "SetCustomMiningJob messages must set channel_msg"
            );
        }
    }

    #[test]
    fn push_solution_serialization() {
        let mut correctly_serialized_msg = vec![0, 0, 0x60, 53, 0, 0, 4, 1, 2, 3, 4];
        correctly_serialized_msg.extend(5_u8..37);
        correctly_serialized_msg.extend(0x11223344_u32.to_le_bytes());
        correctly_serialized_msg.extend(0x55667788_u32.to_le_bytes());
        correctly_serialized_msg.extend(0x99aabbcc_u32.to_le_bytes());
        correctly_serialized_msg.extend(0xddeeff00_u32.to_le_bytes());

        let extranonce = [1_u8, 2, 3, 4];
        let prev_hash = <Vec<u8>>::from_iter(5_u8..37);
        let job_declaration_message =
            AnyMessage::JobDeclaration(JobDeclaration::PushSolution(PushSolution {
                extranonce: B032::try_from(extranonce.as_slice()).unwrap(),
                prev_hash: U256::try_from(prev_hash.as_slice()).unwrap(),
                nonce: 0x11223344,
                ntime: 0x55667788,
                nbits: 0x99aabbcc,
                version: 0xddeeff00,
            }));

        message_serialization_check(job_declaration_message, &correctly_serialized_msg);
    }

    // A TLV of extension 0x0002 declaring a 10-byte value and carrying 1 byte.
    const TRUNCATED_TLV: [u8; 6] = [0x02, 0x00, 0x01, 0x0a, 0x00, 0x00];

    fn frame_with_tlv_suffix(tlv_bytes: &[u8]) -> (Header, Vec<u8>) {
        let message = AnyMessage::Mining(Mining::SetCustomMiningJobSuccess(
            SetCustomMiningJobSuccess {
                channel_id: 1,
                request_id: 2,
                job_id: 3,
            },
        ));
        let frame = StdFrame::try_from(message).unwrap();
        let mut bytes = vec![0; frame.encoded_length()];
        frame.encode_into(&mut bytes).unwrap();
        let mut payload = bytes.split_off(Header::SIZE);
        payload.extend_from_slice(tlv_bytes);
        bytes[3..].copy_from_slice(&(payload.len() as u32).to_le_bytes()[..3]);
        (Header::from_bytes(&bytes).unwrap(), payload)
    }

    #[test]
    fn unknown_extension_is_told_apart_from_an_unexpected_message() {
        for (extension_type, negotiated) in [(0x0003u16, &[][..]), (0x8003, &[0x0002][..])] {
            let ext = extension_type.to_le_bytes();
            let header = Header::from_bytes(&[ext[0], ext[1], 0x00, 0, 0, 0]).unwrap();
            assert!(matches!(
                parse_message_frame_with_tlvs(header, &mut [], negotiated),
                Err(ParserError::UnknownExtension(0x0003))
            ));
        }

        // Known extensions: no such message in 0x0001, no message at all in 0x0002.
        for (extension_type, message_type) in [(0x0001u16, 0x7f), (0x0002, 0x00)] {
            let ext = extension_type.to_le_bytes();
            let header = Header::from_bytes(&[ext[0], ext[1], message_type, 0, 0, 0]).unwrap();
            assert!(matches!(
                parse_message_frame_with_tlvs(header, &mut [], &[]),
                Err(ParserError::UnexpectedMessage(m)) if m == message_type
            ));
        }

        // The core protocol is not an unknown extension.
        assert!(matches!(
            Extensions::try_from((0x0000, 0x00, &mut [][..])),
            Err(ParserError::UnexpectedMessage(0x00))
        ));
    }

    #[test]
    fn truncated_tlv_rejects_the_frame() {
        let (header, mut payload) = frame_with_tlv_suffix(&TRUNCATED_TLV);

        assert!(matches!(
            parse_message_frame_with_tlvs(header, &mut payload, &[0x0002]),
            Err(ParserError::TlvError(TlvError::BufferTooShort(6, 15)))
        ));
    }

    #[test]
    fn truncated_tlv_after_a_valid_one_rejects_the_frame() {
        let mut tlv_bytes = Tlv::new(0x0002, 0x01, b"rig-7".to_vec())
            .unwrap()
            .encode()
            .unwrap();
        tlv_bytes.extend_from_slice(&TRUNCATED_TLV);
        let (header, mut payload) = frame_with_tlv_suffix(&tlv_bytes);

        assert!(matches!(
            parse_message_frame_with_tlvs(header, &mut payload, &[0x0002]),
            Err(ParserError::TlvError(TlvError::BufferTooShort(6, 15)))
        ));
    }

    #[test]
    fn truncated_tlv_of_unnegotiated_extension_rejects_the_frame() {
        let (header, mut payload) = frame_with_tlv_suffix(&TRUNCATED_TLV);

        assert!(matches!(
            parse_message_frame_with_tlvs(header, &mut payload, &[0x0003]),
            Err(ParserError::TlvError(TlvError::BufferTooShort(6, 15)))
        ));
    }

    #[test]
    fn tlv_suffix_is_not_read_without_negotiated_extensions() {
        let (header, mut payload) = frame_with_tlv_suffix(&TRUNCATED_TLV);

        let (message, tlvs) = parse_message_frame_with_tlvs(header, &mut payload, &[]).unwrap();
        assert!(matches!(
            message,
            AnyMessage::Mining(Mining::SetCustomMiningJobSuccess(_))
        ));
        assert_eq!(tlvs, None);
    }

    #[test]
    fn valid_tlvs_are_filtered_by_negotiated_extension() {
        let negotiated = Tlv::new(0x0002, 0x01, b"rig-7".to_vec()).unwrap();
        let unnegotiated = Tlv::new(0x0003, 0x01, b"ignored".to_vec()).unwrap();
        let mut tlv_bytes = unnegotiated.encode().unwrap();
        tlv_bytes.extend_from_slice(&negotiated.encode().unwrap());
        let (header, mut payload) = frame_with_tlv_suffix(&tlv_bytes);

        let (message, tlvs) =
            parse_message_frame_with_tlvs(header, &mut payload, &[0x0002]).unwrap();
        assert!(matches!(
            message,
            AnyMessage::Mining(Mining::SetCustomMiningJobSuccess(_))
        ));
        assert_eq!(tlvs, Some(vec![negotiated]));

        let (header, mut payload) = frame_with_tlv_suffix(&unnegotiated.encode().unwrap());
        let (_, tlvs) = parse_message_frame_with_tlvs(header, &mut payload, &[0x0002]).unwrap();
        assert_eq!(tlvs, None);
    }

    #[test]
    fn partial_tlv_header_rejects_the_frame() {
        let (header, mut payload) = frame_with_tlv_suffix(&[0x02, 0x00, 0x01]);

        assert!(matches!(
            parse_message_frame_with_tlvs(header, &mut payload, &[0x0002]),
            Err(ParserError::TlvError(TlvError::BufferTooShort(3, 5)))
        ));
    }

    #[test]
    fn fields_of_negotiated_extensions_are_bounded() {
        let field = Tlv::new(0x0002, 0x01, vec![]).unwrap().encode().unwrap();

        let (header, mut payload) = frame_with_tlv_suffix(&field.repeat(256));
        let (_, tlvs) = parse_message_frame_with_tlvs(header, &mut payload, &[0x0002]).unwrap();
        assert_eq!(tlvs.unwrap().len(), 256);

        for negotiated in [&[0x0002][..], &[0x0002; 3]] {
            let (header, mut payload) = frame_with_tlv_suffix(&field.repeat(257));
            assert!(matches!(
                parse_message_frame_with_tlvs(header, &mut payload, negotiated),
                Err(ParserError::TlvError(TlvError::TooManyFields))
            ));
        }

        let (header, mut payload) = frame_with_tlv_suffix(&field.repeat(257));
        let (_, tlvs) = parse_message_frame_with_tlvs(header, &mut payload, &[0x0003]).unwrap();
        assert_eq!(tlvs, None);
    }

    fn message_serialization_check(message: AnyMessage<'_>, expected_result: &[u8]) {
        let frame = StdFrame::try_from(message).unwrap();
        let encoded_frame_length = frame.encoded_length();

        let mut buffer = [0; 0xffff];
        frame
            .encode_into(&mut buffer[..encoded_frame_length])
            .unwrap();
        check_length_consistency(&buffer[..encoded_frame_length]);
        check_length_consistency(expected_result);
        assert_eq!(
            is_channel_msg(&buffer),
            is_channel_msg(expected_result),
            "Unexpected channel_message flag",
        );
        assert_eq!(
            extract_extension_type(&buffer),
            extract_extension_type(expected_result),
            "Unexpected extension type",
        );
        assert_eq!(
            extract_message_type(&buffer),
            extract_message_type(expected_result),
            "Unexpected message type",
        );
        assert_eq!(
            extract_payload_length(&buffer),
            extract_payload_length(expected_result),
            "Unexpected message length",
        );
        assert_eq!(
            encoded_frame_length as u32,
            expected_result.len() as u32,
            "Method encoded_length() returned different length than the actual message length",
        );
        assert_eq!(
            extract_payload(&buffer[..encoded_frame_length]),
            extract_payload(expected_result),
            "Unexpected payload",
        )
    }

    fn is_channel_msg(serialized_frame: &[u8]) -> bool {
        let array_repre = serialized_frame[..2].try_into().unwrap();
        let decoded_extension_type = u16::from_le_bytes(array_repre);
        (decoded_extension_type & (1 << 15)) != 0
    }
    fn extract_extension_type(serialized_frame: &[u8]) -> u16 {
        let array_repre = serialized_frame[..2].try_into().unwrap();
        let decoded_extension_type = u16::from_le_bytes(array_repre);
        decoded_extension_type & (u16::MAX >> 1)
    }
    fn extract_message_type(serialized_frame: &[u8]) -> u8 {
        serialized_frame[2]
    }
    fn extract_payload_length(serialized_frame: &[u8]) -> u32 {
        let mut array_repre = [0; 4];
        array_repre[..3].copy_from_slice(&serialized_frame[3..6]);
        u32::from_le_bytes(array_repre)
    }
    fn extract_payload(serialized_frame: &[u8]) -> &[u8] {
        assert!(serialized_frame.len() > 6);
        &serialized_frame[6..]
    }

    fn check_length_consistency(serialized_frame: &[u8]) {
        let message_length = extract_payload_length(serialized_frame) as usize;
        let payload_length = extract_payload(serialized_frame).len();
        assert_eq!(
            message_length, payload_length,
            "Header declared length [{message_length} bytes] differs from the actual payload length [{payload_length} bytes]",
        );
    }

    fn header(extension_type: u16, message_type: u8, payload_length: usize) -> Header {
        let ext = extension_type.to_le_bytes();
        let len = (payload_length as u32).to_le_bytes();
        Header::from_bytes(&[ext[0], ext[1], message_type, len[0], len[1], len[2]]).unwrap()
    }

    // SetupConnectionSuccess { used_version: 2, flags: 0 }
    const SETUP_CONNECTION_SUCCESS: [u8; 6] = [2, 0, 0, 0, 0, 0];
    // ChannelEndpointChanged { channel_id: 1 }
    const CHANNEL_ENDPOINT_CHANGED: [u8; 4] = [1, 0, 0, 0];
    const CHANNEL_MSG: u16 = 0x8000;

    #[test]
    fn header_decode_accepts_consistent_frames() {
        let mut payload = SETUP_CONNECTION_SUCCESS;
        let h = header(0, MESSAGE_TYPE_SETUP_CONNECTION_SUCCESS, payload.len());
        assert!(matches!(
            AnyMessage::try_from((h, &mut payload[..])),
            Ok(AnyMessage::Common(CommonMessages::SetupConnectionSuccess(
                _
            )))
        ));

        let mut payload = CHANNEL_ENDPOINT_CHANGED;
        let h = header(
            CHANNEL_MSG,
            MESSAGE_TYPE_CHANNEL_ENDPOINT_CHANGED,
            payload.len(),
        );
        assert!(matches!(
            AnyMessage::try_from((h, &mut payload[..])),
            Ok(AnyMessage::Common(CommonMessages::ChannelEndpointChanged(
                _
            )))
        ));
    }

    #[test]
    fn header_decode_rejects_payload_length_mismatch() {
        for declared in [0, 5, 7] {
            let mut payload = SETUP_CONNECTION_SUCCESS;
            let h = header(0, MESSAGE_TYPE_SETUP_CONNECTION_SUCCESS, declared);
            assert!(matches!(
                AnyMessage::try_from((h, &mut payload[..])),
                Err(ParserError::PayloadLengthMismatch { declared: d, actual: 6 }) if d == declared
            ));
        }
    }

    #[test]
    fn header_decode_rejects_channel_bit_mismatch() {
        let mut payload = SETUP_CONNECTION_SUCCESS;
        let h = header(
            CHANNEL_MSG,
            MESSAGE_TYPE_SETUP_CONNECTION_SUCCESS,
            payload.len(),
        );
        assert!(matches!(
            AnyMessage::try_from((h, &mut payload[..])),
            Err(ParserError::ChannelBitMismatch {
                channel_msg: true,
                ..
            })
        ));

        let mut payload = CHANNEL_ENDPOINT_CHANGED;
        let h = header(0, MESSAGE_TYPE_CHANNEL_ENDPOINT_CHANGED, payload.len());
        assert!(matches!(
            AnyMessage::try_from((h, &mut payload[..])),
            Err(ParserError::ChannelBitMismatch {
                channel_msg: false,
                ..
            })
        ));
    }

    #[test]
    fn frame_with_tlvs_applies_header_checks() {
        let mut payload = SETUP_CONNECTION_SUCCESS;
        let h = header(
            CHANNEL_MSG,
            MESSAGE_TYPE_SETUP_CONNECTION_SUCCESS,
            payload.len(),
        );
        assert!(matches!(
            crate::parse_message_frame_with_tlvs(h, &mut payload[..], &[0x0002]),
            Err(ParserError::ChannelBitMismatch { .. })
        ));
    }
}
