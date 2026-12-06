use parsers_sv2::ParserError;

/// Builds the implementor's error for a frame that a handler trait hands to no handler.
pub trait HandlerErrorType {
    /// The frame holds a message that the handler trait does not receive.
    fn unexpected_message(extension_type: u16, message_type: u8) -> Self;

    /// The frame could not be parsed.
    ///
    /// The handler traits decide nothing about the error: the implementor should look at it
    /// instead of treating every parse error alike, since some call for no more than a log line.
    /// [`ParserError::UnknownExtension`] is one of them: the Sv2 specification has a frame with an
    /// unknown extension type discarded and ignored by the device it is meant for, and forwarded
    /// by a proxy when its channel_msg bit is set.
    fn parse_error(error: ParserError) -> Self;
}
