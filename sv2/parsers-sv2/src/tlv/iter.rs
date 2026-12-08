//! TLV iterator for parsing byte streams.

use super::{Tlv, TlvError};

/// Iterator over TLV fields in a byte buffer.
///
/// Lazily decodes TLV fields as the iterator is consumed. Ends when every byte has been read, and
/// yields an error, then ends, if the remaining bytes are not a complete TLV.
pub struct TlvIter<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> TlvIter<'a> {
    /// Creates a new TLV iterator over the provided data.
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }
}

impl<'a> Iterator for TlvIter<'a> {
    type Item = Result<Tlv, TlvError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset == self.data.len() {
            return None;
        }

        match Tlv::decode(&self.data[self.offset..]) {
            Ok(tlv) => {
                let size = tlv.encoded_size();
                self.offset += size;
                Some(Ok(tlv))
            }
            Err(e) => {
                // Stop iteration on error by advancing to end
                self.offset = self.data.len();
                Some(Err(e))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tlv::TLV_HEADER_SIZE;
    use alloc::vec::Vec;

    extern crate alloc;

    #[test]
    fn test_tlv_iter() {
        let tlv1 = Tlv::new(0x0002, 0x01, b"worker1".to_vec()).unwrap();
        let tlv2 = Tlv::new(0x0003, 0x01, b"data".to_vec()).unwrap();

        let mut buffer = Vec::new();
        buffer.extend_from_slice(&tlv1.encode().unwrap());
        buffer.extend_from_slice(&tlv2.encode().unwrap());

        let mut iter = TlvIter::new(&buffer);

        assert_eq!(iter.next().unwrap().unwrap(), tlv1);
        assert_eq!(iter.next().unwrap().unwrap(), tlv2);
        assert!(iter.next().is_none());
    }

    #[test]
    fn test_tlv_iter_empty() {
        let buffer: Vec<u8> = Vec::new();
        let mut iter = TlvIter::new(&buffer);
        assert!(iter.next().is_none());
    }

    #[test]
    fn test_tlv_iter_rejects_a_partial_header() {
        let tlv1 = Tlv::new(0x0002, 0x01, b"worker1".to_vec()).unwrap();

        for partial in 1..TLV_HEADER_SIZE {
            let mut buffer = tlv1.encode().unwrap();
            buffer.extend_from_slice(&[0x03, 0x00, 0x01, 0x00][..partial]);

            let mut iter = TlvIter::new(&buffer);

            assert_eq!(iter.next().unwrap().unwrap(), tlv1);
            assert_eq!(
                iter.next(),
                Some(Err(TlvError::BufferTooShort(partial, TLV_HEADER_SIZE)))
            );
            assert!(iter.next().is_none());
        }
    }
}
