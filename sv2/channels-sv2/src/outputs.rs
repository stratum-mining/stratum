//! Utilities to deserialize outputs.
use bitcoin::{
    consensus::{deserialize, Decodable},
    transaction::TxOut,
};
use std::io::Cursor;

#[derive(Debug)]
pub struct OutputsDeserializationError;

/// Deserializes a vector of serialized outputs into a vector of `TxOut`s.
///
/// Only to be used for deserializing outputs from a `NewTemplate` message, as it expects a given
/// number of outputs: it decodes exactly `coinbase_tx_outputs_count` outputs and fails if the
/// buffer holds fewer. Any bytes after the last expected output are ignored, so a buffer with more
/// outputs than the count, or with other trailing bytes, is accepted.
///
/// Not suitable for deserializing outputs from a `SetCustomMiningJob` message or
/// `AllocateMiningJobToken.Success`.
pub fn deserialize_template_outputs(
    serialized_outputs: Vec<u8>,
    coinbase_tx_outputs_count: u32,
) -> Result<Vec<TxOut>, OutputsDeserializationError> {
    let mut cursor = Cursor::new(serialized_outputs);

    (0..coinbase_tx_outputs_count)
        .map(|_| TxOut::consensus_decode(&mut cursor).map_err(|_| OutputsDeserializationError))
        .collect()
}

/// Deserializes a vector of serialized outputs into a vector of TxOuts.
///
/// Does not assert the expected number of outputs.
pub fn deserialize_outputs(
    serialized_outputs: Vec<u8>,
) -> Result<Vec<TxOut>, OutputsDeserializationError> {
    match deserialize(serialized_outputs.as_slice()) {
        Ok(outputs) => Ok(outputs),
        Err(_) => Err(OutputsDeserializationError),
    }
}
