use crate::{
    codec::{
        decodable::{
            Decodable, DecodableField, DecodablePrimitive, FieldMarker, GetMarker, PrimitiveMarker,
        },
        encodable::{EncodableField, EncodablePrimitive},
    },
    datatypes::*,
    Error,
};
use alloc::vec::Vec;
use core::convert::TryInto;

macro_rules! impl_get_marker {
    ($(($ty:ty, $marker:ident)),+ $(,)?) => {
        $(
            impl GetMarker for $ty {
                fn get_marker() -> FieldMarker {
                    FieldMarker::Primitive(PrimitiveMarker::$marker)
                }
            }
        )+
    };
}

macro_rules! impl_decodable {
    ($(($ty:ty, $marker:ident)),+ $(,)?) => {
        $(
            impl<'a> Decodable<'a> for $ty {
                fn get_structure(_: &[u8]) -> Result<Vec<FieldMarker>, Error> {
                    Ok(vec![PrimitiveMarker::$marker.into()])
                }

                fn from_decoded_fields(
                    mut data: Vec<DecodableField<'a>>,
                ) -> Result<Self, Error> {
                    data.pop().ok_or(Error::NoDecodableFieldPassed)?.try_into()
                }
            }
        )+
    };
}

macro_rules! impl_try_from_decodable_primitive {
    ($(($ty:ty, $variant:ident)),+ $(,)?) => {
        $(
            impl<'a> TryFrom<DecodablePrimitive<'a>> for $ty {
                type Error = Error;

                fn try_from(value: DecodablePrimitive<'a>) -> Result<Self, Self::Error> {
                    match value {
                        DecodablePrimitive::$variant(val) => Ok(val),
                        _ => Err(Error::PrimitiveConversionError),
                    }
                }
            }
        )+
    };
}

macro_rules! impl_try_from_decodable_primitive_owned {
    ($(($ty:ty, $borrowed:ident, $owned:ident)),+ $(,)?) => {
        $(
            impl<'a> TryFrom<DecodablePrimitive<'a>> for $ty {
                type Error = Error;

                fn try_from(value: DecodablePrimitive<'a>) -> Result<Self, Self::Error> {
                    match value {
                        DecodablePrimitive::$owned(val) => Ok(val),
                        DecodablePrimitive::$borrowed(val) => Ok(val.into_owned()),
                        _ => Err(Error::PrimitiveConversionError),
                    }
                }
            }
        )+
    };
}

macro_rules! impl_try_from_decodable_field {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl<'a> TryFrom<DecodableField<'a>> for $ty {
                type Error = Error;

                fn try_from(value: DecodableField<'a>) -> Result<Self, Self::Error> {
                    match value {
                        DecodableField::Primitive(p) => p.try_into(),
                        _ => Err(Error::DecodableConversionError),
                    }
                }
            }
        )+
    };
}

macro_rules! impl_encodable_field_conversion {
    ($(($ty:ty, $variant:ident)),+ $(,)?) => {
        $(
            impl<'a> From<$ty> for EncodableField<'a> {
                fn from(v: $ty) -> Self {
                    EncodableField::Primitive(EncodablePrimitive::$variant(v))
                }
            }
        )+
    };
}

macro_rules! impl_field_marker_from_owned {
    ($(($ty:ty, $marker:ident)),+ $(,)?) => {
        $(
            impl From<$ty> for FieldMarker {
                fn from(_: $ty) -> Self {
                    FieldMarker::Primitive(PrimitiveMarker::$marker)
                }
            }
        )+
    };
}

macro_rules! impl_field_marker_from_borrowed {
    ($(($ty:ty, $marker:ident)),+ $(,)?) => {
        $(
            impl<'a> From<$ty> for FieldMarker {
                fn from(_: $ty) -> Self {
                    FieldMarker::Primitive(PrimitiveMarker::$marker)
                }
            }
        )+
    };
}

impl_get_marker!(
    (bool, Bool),
    (u8, U8),
    (u16, U16),
    (U24, U24),
    (u32, U32),
    (f32, F32),
    (u64, U64),
    (U256<'_>, U256),
    (Mac<'_>, Mac),
    (Signature<'_>, Signature),
    (B032<'_>, B032),
    (B0255<'_>, B0255),
    (Str0255<'_>, Str0255),
    (B064K<'_>, B064K),
    (B016M<'_>, B016M),
    (U256Owned, U256Owned),
    (MacOwned, MacOwned),
    (SignatureOwned, SignatureOwned),
    (B032Owned, B032Owned),
    (B0255Owned, B0255Owned),
    (Str0255Owned, Str0255Owned),
    (B064KOwned, B064KOwned),
    (B016MOwned, B016MOwned),
);

impl_decodable!(
    (u8, U8),
    (u16, U16),
    (u32, U32),
    (f32, F32),
    (u64, U64),
    (bool, Bool),
    (U24, U24),
    (U256<'a>, U256),
    (Mac<'a>, Mac),
    (Signature<'a>, Signature),
    (B032<'a>, B032),
    (B0255<'a>, B0255),
    (Str0255<'a>, Str0255),
    (B064K<'a>, B064K),
    (B016M<'a>, B016M),
    (U256Owned, U256Owned),
    (MacOwned, MacOwned),
    (SignatureOwned, SignatureOwned),
    (B032Owned, B032Owned),
    (B0255Owned, B0255Owned),
    (Str0255Owned, Str0255Owned),
    (B064KOwned, B064KOwned),
    (B016MOwned, B016MOwned),
);

impl_try_from_decodable_primitive!(
    (u8, U8),
    (u16, U16),
    (u32, U32),
    (f32, F32),
    (u64, U64),
    (bool, Bool),
    (U24, U24),
    (U256<'a>, U256),
    (Mac<'a>, Mac),
    (Signature<'a>, Signature),
    (B032<'a>, B032),
    (B0255<'a>, B0255),
    (Str0255<'a>, Str0255),
    (B064K<'a>, B064K),
    (B016M<'a>, B016M),
);

impl_try_from_decodable_field!(
    u8,
    u16,
    u32,
    f32,
    u64,
    bool,
    U24,
    U256<'a>,
    Mac<'a>,
    Signature<'a>,
    B032<'a>,
    B0255<'a>,
    Str0255<'a>,
    B064K<'a>,
    B016M<'a>,
    U256Owned,
    MacOwned,
    SignatureOwned,
    B032Owned,
    B0255Owned,
    Str0255Owned,
    B064KOwned,
    B016MOwned,
);

impl_try_from_decodable_primitive_owned!(
    (U256Owned, U256, U256Owned),
    (MacOwned, Mac, MacOwned),
    (SignatureOwned, Signature, SignatureOwned),
    (B032Owned, B032, B032Owned),
    (B0255Owned, B0255, B0255Owned),
    (Str0255Owned, Str0255, Str0255Owned),
    (B064KOwned, B064K, B064KOwned),
    (B016MOwned, B016M, B016MOwned),
);

impl_encodable_field_conversion!(
    (bool, Bool),
    (u8, U8),
    (u16, U16),
    (U24, U24),
    (u32, U32),
    (f32, F32),
    (u64, U64),
    (U256<'a>, U256),
    (Mac<'a>, Mac),
    (Signature<'a>, Signature),
    (B032<'a>, B032),
    (B0255<'a>, B0255),
    (Str0255<'a>, Str0255),
    (B064K<'a>, B064K),
    (B016M<'a>, B016M),
    (U256Owned, U256Owned),
    (MacOwned, MacOwned),
    (SignatureOwned, SignatureOwned),
    (B032Owned, B032Owned),
    (B0255Owned, B0255Owned),
    (Str0255Owned, Str0255Owned),
    (B064KOwned, B064KOwned),
    (B016MOwned, B016MOwned),
);

impl_field_marker_from_owned!(
    (bool, Bool),
    (u8, U8),
    (u16, U16),
    (u32, U32),
    (f32, F32),
    (u64, U64),
    (U24, U24),
    (U256Owned, U256Owned),
    (MacOwned, MacOwned),
    (SignatureOwned, SignatureOwned),
    (B032Owned, B032Owned),
    (B0255Owned, B0255Owned),
    (Str0255Owned, Str0255Owned),
    (B064KOwned, B064KOwned),
    (B016MOwned, B016MOwned),
);

impl_field_marker_from_borrowed!(
    (Inner<'a, true, 16, 0, 0, false>, Mac),
    (Inner<'a, true, 32, 0, 0, false>, U256),
    (Inner<'a, true, 64, 0, 0, false>, Signature),
    (Inner<'a, false, 1, 1, 32, false>, B032),
    (Inner<'a, false, 1, 1, 255, false>, B0255),
    (Inner<'a, false, 1, 1, 255, true>, Str0255),
    (
        Inner<'a, false, 1, 2, { 2_usize.pow(16) - 1 }, false>,
        B064K
    ),
    (
        Inner<'a, false, 1, 3, { 2_usize.pow(24) - 1 }, false>,
        B016M
    ),
);
