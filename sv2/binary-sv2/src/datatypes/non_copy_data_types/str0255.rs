// `STR0_255`: a string with a 1-byte length prefix, restricted to printable ASCII.
//
// On the wire it is laid out exactly like `B0_255`, so both types wrap a `B0255` and reuse its
// codec primitive. What they add is the byte rule, checked by every constructor and by decoding,
// so holding a `Str0255` is proof that its bytes are printable ASCII.

use super::{
    B0255Owned, Seq0255, Seq0255Owned, Seq064K, Seq064KOwned, Sv2Option, Sv2OptionOwned, B0255,
};
use crate::{
    codec::{
        decodable::DecodablePrimitive,
        encodable::{EncodableField, EncodablePrimitive},
        GetSize, SizeHint,
    },
    datatypes::Sv2DataType,
    Error,
};
use alloc::{string::String, vec::Vec};
use core::{
    convert::{TryFrom, TryInto},
    fmt,
};

/// Borrowed string of 0 to 255 printable ASCII characters (`0x20` to `0x7E`), encoded with a
/// 1-byte length prefix.
///
/// Constructing or decoding one from any other byte fails with [`Error::InvalidStr0255`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Str0255<'a>(B0255<'a>);

/// Owned counterpart of [`Str0255`], with the same byte rule.
#[derive(Clone, PartialEq, Eq)]
pub struct Str0255Owned(B0255Owned);

fn validate(bytes: &[u8]) -> Result<(), Error> {
    match bytes.iter().find(|byte| !matches!(byte, 0x20..=0x7E)) {
        Some(byte) => Err(Error::InvalidStr0255(*byte)),
        None => Ok(()),
    }
}

impl<'a> Str0255<'a> {
    /// Copies the string into an owned value.
    pub fn into_owned(self) -> Str0255Owned {
        Str0255Owned(self.0.into_owned())
    }
}

macro_rules! impl_str0255 {
    ($ty:ty, $name:literal) => {
        impl $ty {
            /// Returns the string.
            pub fn as_str(&self) -> &str {
                core::str::from_utf8(self.0.as_bytes())
                    .expect("printable ASCII, checked at construction, is valid UTF-8")
            }

            /// Returns the bytes of the string, without the length prefix.
            pub fn as_bytes(&self) -> &[u8] {
                self.0.as_bytes()
            }

            /// Returns the length of the string in bytes, without the length prefix.
            pub fn len(&self) -> usize {
                self.0.len()
            }

            /// Returns true if the string is empty.
            pub fn is_empty(&self) -> bool {
                self.0.is_empty()
            }
        }

        impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_tuple($name).field(&self.as_str()).finish()
            }
        }

        impl AsRef<[u8]> for $ty {
            fn as_ref(&self) -> &[u8] {
                self.as_bytes()
            }
        }

        impl GetSize for $ty {
            fn get_size(&self) -> usize {
                self.0.get_size()
            }
        }

        impl SizeHint for $ty {
            fn size_hint(data: &[u8], offset: usize) -> Result<usize, Error> {
                B0255::size_hint(data, offset)
            }

            fn size_hint_(&self, data: &[u8], offset: usize) -> Result<usize, Error> {
                Self::size_hint(data, offset)
            }
        }
    };
}

impl_str0255!(Str0255<'_>, "Str0255");
impl_str0255!(Str0255Owned, "Str0255Owned");

// `derive_codec` calls `into_owned` on every borrowed field of a message. These keep a message
// with a sequence or an option of `Str0255` deriving, as it does for one of `B0255`.
impl<'a> Seq0255<'a, Str0255<'a>> {
    /// Converts into an owned sequence.
    pub fn into_owned(self) -> Seq0255Owned<Str0255Owned> {
        let owned = self.into_inner().into_iter().map(Str0255::into_owned);
        Seq0255Owned::new(owned.collect()).expect("the length of a valid Seq0255 is kept")
    }
}

impl<'a> Seq064K<'a, Str0255<'a>> {
    /// Converts into an owned sequence.
    pub fn into_owned(self) -> Seq064KOwned<Str0255Owned> {
        let owned = self.into_inner().into_iter().map(Str0255::into_owned);
        Seq064KOwned::new(owned.collect()).expect("the length of a valid Seq064K is kept")
    }
}

impl<'a> Sv2Option<'a, Str0255<'a>> {
    /// Converts into an owned option.
    pub fn into_owned(self) -> Sv2OptionOwned<Str0255Owned> {
        Sv2OptionOwned::new(self.into_inner().map(Str0255::into_owned))
    }
}

impl<'a> TryFrom<B0255<'a>> for Str0255<'a> {
    type Error = Error;

    fn try_from(value: B0255<'a>) -> Result<Self, Self::Error> {
        validate(value.as_bytes())?;
        Ok(Self(value))
    }
}

impl TryFrom<B0255Owned> for Str0255Owned {
    type Error = Error;

    fn try_from(value: B0255Owned) -> Result<Self, Self::Error> {
        validate(value.as_bytes())?;
        Ok(Self(value))
    }
}

impl<'a> TryFrom<&'a [u8]> for Str0255<'a> {
    type Error = Error;

    fn try_from(value: &'a [u8]) -> Result<Self, Self::Error> {
        B0255::try_from(value)?.try_into()
    }
}

impl<'a> TryFrom<&'a str> for Str0255<'a> {
    type Error = Error;

    fn try_from(value: &'a str) -> Result<Self, Self::Error> {
        value.as_bytes().try_into()
    }
}

impl<'a> TryFrom<&'a String> for Str0255<'a> {
    type Error = Error;

    fn try_from(value: &'a String) -> Result<Self, Self::Error> {
        value.as_str().try_into()
    }
}

impl TryFrom<Vec<u8>> for Str0255Owned {
    type Error = Error;

    fn try_from(value: Vec<u8>) -> Result<Self, Self::Error> {
        B0255Owned::try_from(value)?.try_into()
    }
}

impl TryFrom<&[u8]> for Str0255Owned {
    type Error = Error;

    fn try_from(value: &[u8]) -> Result<Self, Self::Error> {
        B0255Owned::try_from(value)?.try_into()
    }
}

impl TryFrom<String> for Str0255Owned {
    type Error = Error;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.into_bytes().try_into()
    }
}

impl TryFrom<&str> for Str0255Owned {
    type Error = Error;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.as_bytes().try_into()
    }
}

impl<'a> Sv2DataType<'a> for Str0255<'a> {
    fn from_bytes_(data: &'a mut [u8]) -> Result<Self, Error> {
        B0255::from_bytes_(data)?.try_into()
    }

    fn to_slice(&'a self, dst: &mut [u8]) -> Result<usize, Error> {
        self.0.to_slice(dst)
    }
}

impl<'a> Sv2DataType<'a> for Str0255Owned {
    fn from_bytes_(data: &'a mut [u8]) -> Result<Self, Error> {
        B0255Owned::from_bytes_(data)?.try_into()
    }

    fn to_slice(&'a self, dst: &mut [u8]) -> Result<usize, Error> {
        self.0.to_slice(dst)
    }
}

// Decoding goes through the `B0255` primitive, then applies the byte rule.
impl<'a> TryFrom<DecodablePrimitive<'a>> for Str0255<'a> {
    type Error = Error;

    fn try_from(value: DecodablePrimitive<'a>) -> Result<Self, Self::Error> {
        B0255::try_from(value)?.try_into()
    }
}

impl<'a> TryFrom<DecodablePrimitive<'a>> for Str0255Owned {
    type Error = Error;

    fn try_from(value: DecodablePrimitive<'a>) -> Result<Self, Self::Error> {
        B0255Owned::try_from(value)?.try_into()
    }
}

impl<'a> From<Str0255<'a>> for EncodableField<'a> {
    fn from(v: Str0255<'a>) -> Self {
        EncodableField::Primitive(EncodablePrimitive::B0255(v.0))
    }
}

impl<'a> From<Str0255Owned> for EncodableField<'a> {
    fn from(v: Str0255Owned) -> Self {
        EncodableField::Primitive(EncodablePrimitive::B0255Owned(v.0))
    }
}

#[cfg(test)]
mod test {
    use super::{Str0255, Str0255Owned};
    use crate::{from_bytes, to_bytes, Error, Seq0255, Seq064K, Sv2Option};
    use alloc::{format, string::ToString, vec, vec::Vec};
    use core::convert::TryFrom;

    #[test]
    fn accepts_exactly_the_printable_ascii_range() {
        for byte in 0..=u8::MAX {
            let printable = (0x20..=0x7E).contains(&byte);
            let bytes = [b'a', byte];
            assert_eq!(
                Str0255::try_from(&bytes[..]).is_ok(),
                printable,
                "{byte:#x}"
            );
            assert_eq!(
                Str0255Owned::try_from(bytes.to_vec()).is_ok(),
                printable,
                "{byte:#x}"
            );
        }
        assert!(Str0255::try_from("").unwrap().is_empty());
        assert_eq!(Str0255::try_from("é"), Err(Error::InvalidStr0255(0xC3)));
        assert_eq!(
            Str0255Owned::try_from("tab\t".to_string()),
            Err(Error::InvalidStr0255(b'\t'))
        );
    }

    #[test]
    fn length_limit_still_applies() {
        assert!(Str0255::try_from("a".repeat(255).as_str()).is_ok());
        assert!(matches!(
            Str0255::try_from("a".repeat(256).as_str()),
            Err(Error::ValueExceedsMaxSize(..))
        ));
    }

    #[test]
    fn decoding_rejects_non_printable_bytes() {
        let mut valid = vec![3, b'a', b' ', b'~'];
        let decoded: Str0255 = from_bytes(&mut valid).unwrap();
        assert_eq!(decoded.as_str(), "a ~");
        assert_eq!(to_bytes(decoded).unwrap(), vec![3, b'a', b' ', b'~']);

        for invalid in [vec![1, 0x1F], vec![1, 0x7F], vec![2, b'a', 0x00]] {
            let last = *invalid.last().unwrap();
            let mut bytes = invalid.clone();
            assert_eq!(
                from_bytes::<Str0255>(&mut bytes),
                Err(Error::InvalidStr0255(last))
            );
            let mut bytes = invalid;
            assert_eq!(
                from_bytes::<Str0255Owned>(&mut bytes),
                Err(Error::InvalidStr0255(last))
            );
        }
    }

    #[test]
    fn sequences_apply_the_byte_rule_to_each_element() {
        let mut valid = vec![2, 1, b'a', 1, b'b'];
        let seq: Seq0255<Str0255> = from_bytes(&mut valid).unwrap();
        let strings: Vec<&str> = seq.iter().map(|s| s.as_str()).collect();
        assert_eq!(strings, ["a", "b"]);
        assert_eq!(to_bytes(seq).unwrap(), vec![2, 1, b'a', 1, b'b']);

        let mut invalid = vec![2, 1, b'a', 1, 0x80];
        assert_eq!(
            from_bytes::<Seq0255<Str0255>>(&mut invalid),
            Err(Error::InvalidStr0255(0x80))
        );
        let mut invalid = vec![1, 0, 1, 0x80];
        assert_eq!(
            from_bytes::<Seq064K<Str0255>>(&mut invalid),
            Err(Error::InvalidStr0255(0x80))
        );
        let mut invalid = vec![1, 1, 0x80];
        assert_eq!(
            from_bytes::<Sv2Option<Str0255>>(&mut invalid),
            Err(Error::InvalidStr0255(0x80))
        );
    }

    #[test]
    fn sequences_convert_into_owned() {
        let a = Str0255::try_from("a").unwrap();

        let owned = Seq0255::new(vec![a]).unwrap().into_owned();
        assert_eq!(owned[0].as_str(), "a");
        let owned = Seq064K::new(vec![a]).unwrap().into_owned();
        assert_eq!(owned[0].as_str(), "a");
        let owned = Sv2Option::new(Some(a)).into_owned();
        assert_eq!(owned.into_inner().unwrap().as_str(), "a");
    }

    #[test]
    fn debug_shows_the_string() {
        let borrowed = Str0255::try_from("pool.example").unwrap();
        let owned = borrowed.into_owned();
        assert_eq!(format!("{borrowed:?}"), "Str0255(\"pool.example\")");
        assert_eq!(format!("{owned:?}"), "Str0255Owned(\"pool.example\")");
    }
}
