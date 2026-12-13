//! Encoding values: the inverse of `Value::decode`.

use alloc::vec::Vec;

use crate::tiff::{ByteOrder, Type};
use crate::value::Value;

/// A value as an IFD entry stores it.
pub(crate) struct Encoded {
    /// Its field type.
    pub(crate) ty: Type,
    /// How many values of `ty` it holds.
    pub(crate) count: u32,
    /// The values, in the byte order asked for.
    pub(crate) bytes: Vec<u8>,
}

impl Value {
    /// The value as an IFD entry stores it, or `None` for
    /// [`Value::Unknown`], which cannot be written.
    pub(crate) fn encode(&self, order: ByteOrder) -> Option<Encoded> {
        let ty = self.ty()?;
        let count = u32::try_from(self.count()).ok()?;
        let mut out = Vec::new();
        match self {
            Value::Byte(v) | Value::Ascii(v) | Value::Undefined(v) | Value::Utf8(v) => {
                out.extend_from_slice(v);
            }
            Value::SByte(v) => out.extend(v.iter().map(|b| b.cast_unsigned())),
            Value::Short(v) => v.iter().for_each(|&x| order.put_u16(&mut out, x)),
            Value::SShort(v) => v
                .iter()
                .for_each(|&x| order.put_u16(&mut out, x.cast_unsigned())),
            Value::Long(v) | Value::Ifd(v) => v.iter().for_each(|&x| order.put_u32(&mut out, x)),
            Value::SLong(v) => v
                .iter()
                .for_each(|&x| order.put_u32(&mut out, x.cast_unsigned())),
            Value::Rational(v) => v.iter().for_each(|r| {
                order.put_u32(&mut out, r.num);
                order.put_u32(&mut out, r.den);
            }),
            Value::SRational(v) => v.iter().for_each(|r| {
                order.put_u32(&mut out, r.num.cast_unsigned());
                order.put_u32(&mut out, r.den.cast_unsigned());
            }),
            Value::Float(v) => v.iter().for_each(|&x| order.put_u32(&mut out, x.to_bits())),
            Value::Double(v) => v.iter().for_each(|&x| order.put_u64(&mut out, x.to_bits())),
            Value::Unknown { .. } => return None,
        }
        Some(Encoded {
            ty,
            count,
            bytes: out,
        })
    }

    /// The length of the bytes [`Value::encode`] gives, without encoding;
    /// `None` where it gives `None`.
    pub(crate) fn encoded_len(&self) -> Option<u64> {
        let count = u32::try_from(self.count()).ok()?;
        Some(u64::from(self.ty()?.size()) * u64::from(count))
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::value::{Rational, SRational};

    #[test]
    fn encode_is_the_inverse_of_decode() {
        let values = [
            Value::Byte([1, 2].into()),
            Value::ascii("Canon"),
            Value::Short([1, 0xFFFF].into()),
            Value::Long([70_000].into()),
            Value::Rational([Rational::new(1, 250)].into()),
            Value::SByte([-1].into()),
            Value::Undefined(b"0300".into()),
            Value::SShort([-2].into()),
            Value::SLong([-3].into()),
            Value::SRational([SRational::new(-1, 3)].into()),
            Value::Float([1.5, f32::NAN].into()),
            Value::Double([-0.0].into()),
            Value::Ifd([8].into()),
            Value::utf8("Ünï"),
        ];
        for order in [ByteOrder::LittleEndian, ByteOrder::BigEndian] {
            for value in &values {
                let Encoded { ty, count, bytes } = value.encode(order).unwrap();
                assert_eq!(usize::try_from(count).unwrap(), value.count());
                assert_eq!(bytes.len(), value.count() * usize::from(ty.size()));
                assert_eq!(
                    value.encoded_len(),
                    Some(u64::try_from(bytes.len()).unwrap())
                );
                assert_eq!(&Value::decode(ty, bytes.into(), order), value);
            }
        }
        let unknown = Value::Unknown {
            type_id: 99,
            count: 1,
            field: [0; 4],
        };
        assert!(unknown.encode(ByteOrder::LittleEndian).is_none());
        assert!(unknown.encoded_len().is_none());
    }
}
