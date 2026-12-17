//! Hand-crafted Protocol Buffers wire format reader for MVT v2.1 decoding.

use core::fmt;

/// Protobuf wire types relevant to MVT v2.1 (and unknown-field skipping).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireType {
    Varint = 0,
    Fixed64 = 1,
    LengthDelimited = 2,
    Fixed32 = 5,
}

impl WireType {
    pub fn from_u8(value: u8) -> Result<Self, ProtobufError> {
        match value {
            0 => Ok(Self::Varint),
            1 => Ok(Self::Fixed64),
            2 => Ok(Self::LengthDelimited),
            5 => Ok(Self::Fixed32),
            other => Err(ProtobufError::InvalidWireType(other)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtobufError {
    UnexpectedEof,
    VarintOverflow,
    InvalidWireType(u8),
    InvalidFieldNumber,
    InvalidUtf8,
    TruncatedLengthDelimited {
        expected: usize,
        available: usize,
    },
    UnexpectedWireType {
        expected: WireType,
        actual: WireType,
    },
}

impl fmt::Display for ProtobufError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => write!(f, "unexpected end of protobuf buffer"),
            Self::VarintOverflow => write!(f, "varint exceeded 64-bit limit"),
            Self::InvalidWireType(w) => write!(f, "unsupported or invalid protobuf wire type {w}"),
            Self::InvalidFieldNumber => write!(f, "invalid protobuf field number 0"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 string in protobuf payload"),
            Self::TruncatedLengthDelimited {
                expected,
                available,
            } => write!(
                f,
                "truncated length-delimited field: expected {expected} bytes, only {available} available"
            ),
            Self::UnexpectedWireType { expected, actual } => write!(
                f,
                "unexpected wire type: expected {expected:?}, got {actual:?}"
            ),
        }
    }
}

impl std::error::Error for ProtobufError {}

/// ZigZag decode for 32-bit signed integers (`sint32` and MVT geometry deltas).
#[inline]
pub fn zigzag_decode_32(n: u32) -> i32 {
    ((n >> 1) as i32) ^ -((n & 1) as i32)
}

/// ZigZag decode for 64-bit signed integers (`sint64`).
#[inline]
pub fn zigzag_decode_64(n: u64) -> i64 {
    ((n >> 1) as i64) ^ -((n & 1) as i64)
}

/// Zero-copy cursor over raw Protobuf wire bytes.
#[derive(Clone, Copy, Debug)]
pub struct ProtobufReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ProtobufReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    #[inline]
    pub fn is_eof(&self) -> bool {
        self.pos >= self.buf.len()
    }

    #[inline]
    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    #[inline]
    pub fn position(&self) -> usize {
        self.pos
    }

    /// Read the next `(field_number, wire_type)` tag, or `Ok(None)` at EOF.
    pub fn read_tag(&mut self) -> Result<Option<(u32, WireType)>, ProtobufError> {
        if self.is_eof() {
            return Ok(None);
        }
        let raw = self.read_varint()?;
        let wire_type = WireType::from_u8((raw & 0x7) as u8)?;
        let field_number = (raw >> 3) as u32;
        if field_number == 0 {
            return Err(ProtobufError::InvalidFieldNumber);
        }
        Ok(Some((field_number, wire_type)))
    }

    /// Read a base-128 unsigned varint (up to 64 bits / 10 bytes).
    pub fn read_varint(&mut self) -> Result<u64, ProtobufError> {
        let mut result: u64 = 0;
        let mut shift: u32 = 0;
        for _ in 0..10 {
            if self.pos >= self.buf.len() {
                return Err(ProtobufError::UnexpectedEof);
            }
            let byte = self.buf[self.pos];
            self.pos += 1;

            // On the 10th byte (shift == 63), only bit 0 is valid for u64.
            if shift == 63 && (byte & 0xFE) != 0 {
                return Err(ProtobufError::VarintOverflow);
            }
            result |= u64::from(byte & 0x7F) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(ProtobufError::VarintOverflow)
    }

    #[inline]
    pub fn read_uint32(&mut self) -> Result<u32, ProtobufError> {
        Ok(self.read_varint()? as u32)
    }

    #[inline]
    pub fn read_int64(&mut self) -> Result<i64, ProtobufError> {
        Ok(self.read_varint()? as i64)
    }

    #[inline]
    pub fn read_sint64(&mut self) -> Result<i64, ProtobufError> {
        Ok(zigzag_decode_64(self.read_varint()?))
    }

    #[inline]
    pub fn read_bool(&mut self) -> Result<bool, ProtobufError> {
        Ok(self.read_varint()? != 0)
    }

    pub fn read_fixed32(&mut self) -> Result<u32, ProtobufError> {
        if self.remaining() < 4 {
            return Err(ProtobufError::UnexpectedEof);
        }
        let bytes: [u8; 4] = self.buf[self.pos..self.pos + 4]
            .try_into()
            .map_err(|_| ProtobufError::UnexpectedEof)?;
        self.pos += 4;
        Ok(u32::from_le_bytes(bytes))
    }

    pub fn read_fixed64(&mut self) -> Result<u64, ProtobufError> {
        if self.remaining() < 8 {
            return Err(ProtobufError::UnexpectedEof);
        }
        let bytes: [u8; 8] = self.buf[self.pos..self.pos + 8]
            .try_into()
            .map_err(|_| ProtobufError::UnexpectedEof)?;
        self.pos += 8;
        Ok(u64::from_le_bytes(bytes))
    }

    #[inline]
    pub fn read_float(&mut self) -> Result<f32, ProtobufError> {
        Ok(f32::from_bits(self.read_fixed32()?))
    }

    #[inline]
    pub fn read_double(&mut self) -> Result<f64, ProtobufError> {
        Ok(f64::from_bits(self.read_fixed64()?))
    }

    pub fn read_bytes(&mut self) -> Result<&'a [u8], ProtobufError> {
        let len = self.read_varint()? as usize;
        let available = self.remaining();
        if len > available {
            return Err(ProtobufError::TruncatedLengthDelimited {
                expected: len,
                available,
            });
        }
        let slice = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        Ok(slice)
    }

    pub fn read_string(&mut self) -> Result<&'a str, ProtobufError> {
        let bytes = self.read_bytes()?;
        core::str::from_utf8(bytes).map_err(|_| ProtobufError::InvalidUtf8)
    }

    /// Read a packed repeated `uint32` field (wire type `LengthDelimited`) or a single
    /// unpacked `uint32` element (wire type `Varint`), appending into `out`.
    pub fn read_packed_or_single_uint32(
        &mut self,
        wire_type: WireType,
        out: &mut Vec<u32>,
    ) -> Result<(), ProtobufError> {
        match wire_type {
            WireType::LengthDelimited => {
                let slice = self.read_bytes()?;
                let mut sub = ProtobufReader::new(slice);
                while !sub.is_eof() {
                    out.push(sub.read_uint32()?);
                }
                Ok(())
            }
            WireType::Varint => {
                out.push(self.read_uint32()?);
                Ok(())
            }
            other => Err(ProtobufError::UnexpectedWireType {
                expected: WireType::LengthDelimited,
                actual: other,
            }),
        }
    }

    /// Skip a field of the given wire type cleanly.
    pub fn skip_field(&mut self, wire_type: WireType) -> Result<(), ProtobufError> {
        match wire_type {
            WireType::Varint => {
                let _ = self.read_varint()?;
                Ok(())
            }
            WireType::Fixed64 => {
                let _ = self.read_fixed64()?;
                Ok(())
            }
            WireType::LengthDelimited => {
                let _ = self.read_bytes()?;
                Ok(())
            }
            WireType::Fixed32 => {
                let _ = self.read_fixed32()?;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut byte = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if v == 0 {
                break;
            }
        }
    }

    fn encode_tag(field: u32, wire: WireType, out: &mut Vec<u8>) {
        encode_varint((u64::from(field) << 3) | (wire as u64), out);
    }

    #[test]
    fn varint_boundaries_and_overflow() {
        let cases: &[u64] = &[0, 1, 127, 128, 300, 16384, u32::MAX as u64, u64::MAX];
        for &expected in cases {
            let mut buf = Vec::new();
            encode_varint(expected, &mut buf);
            let mut reader = ProtobufReader::new(&buf);
            assert_eq!(reader.read_varint().unwrap(), expected);
            assert!(reader.is_eof());
        }

        // 11-byte varint overflows u64.
        let overflow = [0x80u8; 11];
        assert_eq!(
            ProtobufReader::new(&overflow).read_varint(),
            Err(ProtobufError::VarintOverflow)
        );

        // Truncated varint returns UnexpectedEof.
        assert_eq!(
            ProtobufReader::new(&[0x80]).read_varint(),
            Err(ProtobufError::UnexpectedEof)
        );
    }

    #[test]
    fn zigzag_decoding_32_and_64() {
        assert_eq!(zigzag_decode_32(0), 0);
        assert_eq!(zigzag_decode_32(1), -1);
        assert_eq!(zigzag_decode_32(2), 1);
        assert_eq!(zigzag_decode_32(3), -2);
        assert_eq!(zigzag_decode_32(4294967294), i32::MAX);
        assert_eq!(zigzag_decode_32(4294967295), i32::MIN);

        assert_eq!(zigzag_decode_64(0), 0);
        assert_eq!(zigzag_decode_64(1), -1);
        assert_eq!(zigzag_decode_64(2), 1);
        assert_eq!(zigzag_decode_64(3), -2);
        assert_eq!(zigzag_decode_64(u64::MAX - 1), i64::MAX);
        assert_eq!(zigzag_decode_64(u64::MAX), i64::MIN);
    }

    #[test]
    fn primitives_packed_uint32_and_unknown_field_skipping() {
        let mut buf = Vec::new();

        // Field 1: string "hangzhou"
        encode_tag(1, WireType::LengthDelimited, &mut buf);
        encode_varint(8, &mut buf);
        buf.extend_from_slice(b"hangzhou");

        // Field 2: float 3.25
        encode_tag(2, WireType::Fixed32, &mut buf);
        buf.extend_from_slice(&3.25f32.to_le_bytes());

        // Field 3: double -120.125
        encode_tag(3, WireType::Fixed64, &mut buf);
        buf.extend_from_slice(&(-120.125f64).to_le_bytes());

        // Field 99 (unknown varint)
        encode_tag(99, WireType::Varint, &mut buf);
        encode_varint(987_654_321, &mut buf);

        // Field 100 (unknown fixed64)
        encode_tag(100, WireType::Fixed64, &mut buf);
        buf.extend_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());

        // Field 101 (unknown length-delimited)
        encode_tag(101, WireType::LengthDelimited, &mut buf);
        encode_varint(4, &mut buf);
        buf.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);

        // Field 102 (unknown fixed32)
        encode_tag(102, WireType::Fixed32, &mut buf);
        buf.extend_from_slice(&0xCAFE_BABEu32.to_le_bytes());

        // Field 4: bool true
        encode_tag(4, WireType::Varint, &mut buf);
        encode_varint(1, &mut buf);

        // Field 5: packed repeated uint32 [10, 200, 3000]
        let mut packed = Vec::new();
        encode_varint(10, &mut packed);
        encode_varint(200, &mut packed);
        encode_varint(3000, &mut packed);
        encode_tag(5, WireType::LengthDelimited, &mut buf);
        encode_varint(packed.len() as u64, &mut buf);
        buf.extend_from_slice(&packed);

        // Field 6: sint64 -42
        encode_tag(6, WireType::Varint, &mut buf);
        encode_varint(83, &mut buf);

        let mut reader = ProtobufReader::new(&buf);
        let mut s = String::new();
        let mut f = 0.0f32;
        let mut d = 0.0f64;
        let mut b = false;
        let mut nums = Vec::new();
        let mut sint = 0i64;
        let mut skipped = 0usize;

        while let Some((field, wire)) = reader.read_tag().unwrap() {
            match field {
                1 => s = reader.read_string().unwrap().to_string(),
                2 => f = reader.read_float().unwrap(),
                3 => d = reader.read_double().unwrap(),
                4 => b = reader.read_bool().unwrap(),
                5 => reader
                    .read_packed_or_single_uint32(wire, &mut nums)
                    .unwrap(),
                6 => sint = reader.read_sint64().unwrap(),
                _ => {
                    reader.skip_field(wire).unwrap();
                    skipped += 1;
                }
            }
        }

        assert_eq!(s, "hangzhou");
        assert_eq!(f, 3.25);
        assert_eq!(d, -120.125);
        assert!(b);
        assert_eq!(nums, vec![10, 200, 3000]);
        assert_eq!(sint, -42);
        assert_eq!(skipped, 4);
        assert!(reader.is_eof());
    }
}
