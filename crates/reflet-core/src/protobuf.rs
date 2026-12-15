//! Minimal proto2 writer and reader.
//!
//! Only the wire types the console uses are implemented: varints and
//! length-delimited fields. This mirrors the C++ reference so encoded messages
//! stay byte-identical.

const WIRE_VARINT: u32 = 0;
const WIRE_LENGTH_DELIMITED: u32 = 2;

/// Incremental protobuf encoder.
#[derive(Default)]
pub struct ProtoWriter {
    buffer: Vec<u8>,
}

impl ProtoWriter {
    /// Creates an empty writer.
    pub fn new() -> Self {
        Self::default()
    }

    fn raw_varint(out: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            out.push(((value & 0x7f) as u8) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    fn tag(out: &mut Vec<u8>, field: u32, wire: u32) {
        Self::raw_varint(out, (u64::from(field) << 3) | u64::from(wire));
    }

    /// Appends a varint field.
    pub fn varint(&mut self, field: u32, value: u64) {
        Self::tag(&mut self.buffer, field, WIRE_VARINT);
        Self::raw_varint(&mut self.buffer, value);
    }

    /// Appends a 32-bit varint field.
    pub fn uint32(&mut self, field: u32, value: u32) {
        self.varint(field, u64::from(value));
    }

    /// Appends a boolean varint field.
    pub fn boolean(&mut self, field: u32, value: bool) {
        self.varint(field, u64::from(value));
    }

    /// Appends a length-delimited bytes field.
    pub fn bytes(&mut self, field: u32, value: &[u8]) {
        Self::tag(&mut self.buffer, field, WIRE_LENGTH_DELIMITED);
        Self::raw_varint(&mut self.buffer, value.len() as u64);
        self.buffer.extend_from_slice(value);
    }

    /// Appends a length-delimited string field.
    pub fn string(&mut self, field: u32, value: &str) {
        self.bytes(field, value.as_bytes());
    }

    /// Appends a nested message field.
    pub fn message(&mut self, field: u32, nested: &ProtoWriter) {
        self.bytes(field, nested.data());
    }

    /// Appends a 64-bit fixed double field.
    pub fn double(&mut self, field: u32, value: f64) {
        Self::tag(&mut self.buffer, field, 1);
        self.buffer.extend_from_slice(&value.to_le_bytes());
    }

    /// Appends a 32-bit fixed float field.
    pub fn float(&mut self, field: u32, value: f32) {
        Self::tag(&mut self.buffer, field, 5);
        self.buffer.extend_from_slice(&value.to_le_bytes());
    }

    /// Encoded bytes.
    pub fn data(&self) -> &[u8] {
        &self.buffer
    }

    /// Consumes the writer and returns its bytes.
    pub fn into_vec(self) -> Vec<u8> {
        self.buffer
    }
}

/// One decoded protobuf field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProtoField<'a> {
    /// Field number.
    pub number: u32,
    /// Wire type.
    pub wire: u32,
    /// Varint payload, zero for other wire types.
    pub varint: u64,
    /// Length-delimited payload, empty for other wire types.
    pub bytes: &'a [u8],
}

/// Cursor over an encoded protobuf message.
pub struct ProtoReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ProtoReader<'a> {
    /// Creates a reader over `data`.
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_varint(&mut self) -> Option<u64> {
        let mut value = 0_u64;
        let mut shift = 0;
        while self.pos < self.data.len() && shift < 64 {
            let byte = self.data[self.pos];
            self.pos += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
        }
        None
    }

    fn skip_bytes(&mut self, count: usize) -> bool {
        if self.pos + count > self.data.len() {
            return false;
        }
        self.pos += count;
        true
    }

    /// Advances to the next field, returning `None` at the end or on malformed
    /// input.
    pub fn next_field(&mut self) -> Option<ProtoField<'a>> {
        if self.pos >= self.data.len() {
            return None;
        }
        let key = self.read_varint()?;
        let number = (key >> 3) as u32;
        let wire = (key & 0x7) as u32;
        let mut field = ProtoField {
            number,
            wire,
            varint: 0,
            bytes: &[],
        };
        match wire {
            WIRE_VARINT => {
                field.varint = self.read_varint()?;
                Some(field)
            }
            WIRE_LENGTH_DELIMITED => {
                let length = self.read_varint()? as usize;
                if self.pos + length > self.data.len() {
                    return None;
                }
                field.bytes = &self.data[self.pos..self.pos + length];
                self.pos += length;
                Some(field)
            }
            1 => {
                if self.skip_bytes(8) {
                    Some(field)
                } else {
                    None
                }
            }
            5 => {
                if self.skip_bytes(4) {
                    Some(field)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Bytes left after the current position.
    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_and_string_round_trip() {
        let mut writer = ProtoWriter::new();
        writer.varint(1, 300);
        writer.string(2, "hi");
        let mut reader = ProtoReader::new(writer.data());

        let first = reader.next_field().expect("varint field");
        assert_eq!(first.number, 1);
        assert_eq!(first.varint, 300);

        let second = reader.next_field().expect("string field");
        assert_eq!(second.number, 2);
        assert_eq!(second.bytes, b"hi");
        assert!(reader.next_field().is_none());
    }

    #[test]
    fn nested_messages_are_length_delimited() {
        let mut inner = ProtoWriter::new();
        inner.uint32(1, 7);
        let mut outer = ProtoWriter::new();
        outer.message(9, &inner);
        let mut reader = ProtoReader::new(outer.data());
        let field = reader.next_field().expect("nested field");
        assert_eq!(field.number, 9);
        let mut nested = ProtoReader::new(field.bytes);
        assert_eq!(nested.next_field().expect("inner").varint, 7);
    }
}
