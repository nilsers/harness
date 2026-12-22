//! Minimal pure-Rust protobuf wire reader for SCIP `.scip` index files.
//!
//! Implements only what the SCIP proto needs: varints, 64/32-bit fixed
//! fields, and length-delimited fields. Unknown fields are skipped so
//! newer index files remain readable.

use super::model;
use anyhow::{bail, Result};

pub const WIRE_VARINT: u8 = 0;
pub const WIRE_FIXED_64: u8 = 1;
pub const WIRE_LEN: u8 = 2;
pub const WIRE_FIXED_32: u8 = 5;

/// Hard cap on message nesting depth to bound work on crafted inputs.
pub const MAX_NESTING_DEPTH: usize = 16;

/// Sequential reader over a protobuf-encoded byte slice.
pub struct WireReader<'a> {
    data: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> WireReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            depth: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.pos >= self.data.len()
    }

    /// Read a base-128 varint. Rejects more than 10 bytes and overflow.
    pub fn read_varint(&mut self) -> Result<u64> {
        let mut result: u64 = 0;
        let mut shift = 0u32;
        let mut count = 0;
        loop {
            let byte = *self
                .data
                .get(self.pos)
                .ok_or_else(|| anyhow::anyhow!("truncated varint"))?;
            self.pos += 1;
            count += 1;
            if count > 10 {
                bail!("varint exceeds 10 bytes");
            }
            result |= match shift {
                s if s >= 64 => 0,
                s => (u64::from(byte & 0x7f)) << s,
            };
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
        Ok(result)
    }

    /// Read the next field tag, or `None` at end of input.
    pub fn read_tag(&mut self) -> Result<Option<(u32, u8)>> {
        if self.is_empty() {
            return Ok(None);
        }
        let key = self.read_varint()?;
        let field_number = (key >> 3) as u32;
        let wire_type = (key & 7) as u8;
        match wire_type {
            WIRE_VARINT | WIRE_FIXED_64 | WIRE_LEN | WIRE_FIXED_32 => {}
            other => bail!("invalid protobuf wire type {other}"),
        }
        Ok(Some((field_number, wire_type)))
    }

    /// Read a length-delimited field as a borrowed slice.
    pub fn read_bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.read_varint()? as usize;
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| anyhow::anyhow!("length-delimited field overflow"))?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| anyhow::anyhow!("length-delimited field past end of input"))?;
        self.pos = end;
        Ok(slice)
    }

    /// Read a length-delimited field, validating UTF-8.
    pub fn read_string(&mut self) -> Result<String> {
        let bytes = self.read_bytes()?;
        Ok(std::str::from_utf8(bytes)?.to_string())
    }

    pub fn read_fixed_64(&mut self) -> Result<u64> {
        let bytes: [u8; 8] = self
            .data
            .get(self.pos..self.pos + 8)
            .ok_or_else(|| anyhow::anyhow!("truncated fixed64"))?
            .try_into()
            .map_err(|_| anyhow::anyhow!("truncated fixed64"))?;
        self.pos += 8;
        Ok(u64::from_le_bytes(bytes))
    }

    /// Append packed (wire type 2) or a single unpacked (wire type 0) int32.
    pub fn read_i32_field(&mut self, wire_type: u8, out: &mut Vec<i32>) -> Result<()> {
        match wire_type {
            WIRE_VARINT => out.push(self.read_varint()? as i32),
            WIRE_LEN => {
                let bytes = self.read_bytes()?;
                let mut reader = WireReader::new(bytes);
                while !reader.is_empty() {
                    out.push(reader.read_varint()? as i32);
                }
            }
            other => bail!("unexpected wire type {other} for repeated int32"),
        }
        Ok(())
    }

    /// Skip a field payload of the given wire type.
    pub fn skip_field(&mut self, wire_type: u8) -> Result<()> {
        match wire_type {
            WIRE_VARINT => {
                self.read_varint()?;
            }
            WIRE_FIXED_64 => {
                self.read_fixed_64()?;
            }
            WIRE_LEN => {
                let bytes = self.read_bytes()?;
                self.skip_len_payload(bytes)?;
            }
            WIRE_FIXED_32 => self.skip_fixed_32()?,
            other => bail!("invalid protobuf wire type {other}"),
        }
        Ok(())
    }

    fn skip_fixed_32(&mut self) -> Result<()> {
        self.pos = self
            .pos
            .checked_add(4)
            .ok_or_else(|| anyhow::anyhow!("field offset overflow"))?;
        if self.pos > self.data.len() {
            bail!("truncated fixed32");
        }
        Ok(())
    }

    /// Skip a length-delimited payload. Unknown fields are opaque bytes per
    /// the protobuf spec: re-parsing them as nested messages misreads packed
    /// scalar payloads (for example SCIP's packed `range` varints) and can
    /// fail on valid index files, so the payload is skipped without walking.
    fn skip_len_payload(&mut self, _bytes: &[u8]) -> Result<()> {
        Ok(())
    }

    pub fn read_u32(&mut self) -> Result<u32> {
        Ok(self.read_varint()? as u32)
    }

    pub fn read_u64(&mut self) -> Result<u64> {
        self.read_varint()
    }

    pub fn read_i32(&mut self) -> Result<i32> {
        Ok(self.read_varint()? as i32)
    }

    /// Iterate fields of a nested message with a depth guard.
    pub fn for_each_field<F>(&mut self, mut field: F) -> Result<()>
    where
        F: FnMut(&mut Self, u32, u8) -> Result<()>,
    {
        self.depth += 1;
        if self.depth > MAX_NESTING_DEPTH {
            self.depth -= 1;
            bail!("protobuf nesting depth exceeds {MAX_NESTING_DEPTH}");
        }
        while let Some((field_number, wire_type)) = self.read_tag()? {
            field(self, field_number, wire_type)?;
        }
        self.depth -= 1;
        Ok(())
    }
}

pub fn write_min_index(index: &model::ScipIndex) -> Vec<u8> {
    struct Buf(Vec<u8>);
    impl Buf {
        fn new() -> Self {
            Self(Vec::new())
        }
        fn varint(&mut self, mut value: u64) {
            loop {
                let byte = (value & 0x7f) as u8;
                value >>= 7;
                if value == 0 {
                    self.0.push(byte);
                    break;
                }
                self.0.push(byte | 0x80);
            }
        }
        fn varint_field(&mut self, field: u32, value: u64) {
            self.0.push((field << 3) as u8);
            self.varint(value);
        }
        fn bytes_field(&mut self, field: u32, value: &[u8]) {
            self.0.push((field << 3 | 2) as u8);
            self.varint(value.len() as u64);
            self.0.extend_from_slice(value);
        }
        fn str_field(&mut self, field: u32, value: &str) {
            self.bytes_field(field, value.as_bytes());
        }
        fn packed_i32(&mut self, field: u32, values: &[i32]) {
            let mut payload = Buf::new();
            for value in values {
                payload.varint(*value as u64);
            }
            self.bytes_field(field, &payload.0);
        }
    }

    let mut buf = Buf::new();
    let mut meta_buf = Buf::new();
    meta_buf.varint_field(1, u64::from(index.metadata.version));
    meta_buf.str_field(3, &index.metadata.project_root);
    meta_buf.varint_field(4, 1);
    buf.bytes_field(1, &meta_buf.0);
    for doc in &index.documents {
        let mut doc_buf = Buf::new();
        doc_buf.str_field(1, &doc.relative_path);
        for occ in &doc.occurrences {
            let mut occ_buf = Buf::new();
            occ_buf.packed_i32(
                1,
                &[
                    occ.range.start_line as i32,
                    occ.range.start_col as i32,
                    occ.range.end_line as i32,
                    occ.range.end_col as i32,
                ],
            );
            occ_buf.str_field(2, &occ.symbol);
            occ_buf.varint_field(3, occ.roles.0 as u64);
            doc_buf.bytes_field(2, &occ_buf.0);
        }
        doc_buf.str_field(4, &doc.language);
        doc_buf.varint_field(6, 1);
        buf.bytes_field(2, &doc_buf.0);
    }
    buf.0
}
