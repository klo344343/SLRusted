//! `Mirror.NetworkWriter` / `NetworkReader` and their extension formats.
//!
//! Everything is little-endian. Strings are `u16 (bytes + 1)` + UTF-8, 0 meaning null; byte
//! arrays `u32 (count + 1)` + bytes, 0 meaning null; generic arrays and lists `i32 count`, -1
//! meaning null; nullable blittables a `bool` then the value; network identities their `netId`
//! (`NetworkBehaviour` references add the component index).

/// `NetworkWriter.MaxStringLength`.
pub const MAX_STRING_LENGTH: usize = 65534;
/// `NetworkReader.AllocationLimit`.
pub const ALLOCATION_LIMIT: usize = 16_777_216;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkWriter {
    buffer: Vec<u8>,
}

impl NetworkWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buffer
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buffer
    }

    /// Reuses an existing allocation for a fresh message. Any bytes left by the previous owner
    /// are discarded: appending to a non-empty buffer would silently produce a corrupt wire message.
    pub fn from_buffer(mut buffer: Vec<u8>) -> Self {
        buffer.clear();
        Self { buffer }
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
    }

    /// Removes bytes after `len`, keeping the allocation. Used to roll back a partially written
    /// message when serialization fails.
    pub fn truncate(&mut self, len: usize) {
        self.buffer.truncate(len);
    }

    /// Replaces a byte already written at `index`. Used for Mirror's one-byte component length,
    /// whose value is known only after the body has been written into the same buffer. An invalid
    /// index is a programming error: silently ignoring it would send the placeholder byte.
    pub fn patch_u8(&mut self, index: usize, v: u8) {
        self.buffer[index] = v;
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) -> &mut Self {
        self.buffer.extend_from_slice(bytes);
        self
    }

    pub fn write_u8(&mut self, v: u8) -> &mut Self {
        self.buffer.push(v);
        self
    }

    pub fn write_i8(&mut self, v: i8) -> &mut Self {
        self.write_u8(v as u8)
    }

    pub fn write_bool(&mut self, v: bool) -> &mut Self {
        self.write_u8(v as u8)
    }

    pub fn write_u16(&mut self, v: u16) -> &mut Self {
        self.write_bytes(&v.to_le_bytes())
    }

    pub fn write_i16(&mut self, v: i16) -> &mut Self {
        self.write_bytes(&v.to_le_bytes())
    }

    pub fn write_u32(&mut self, v: u32) -> &mut Self {
        self.write_bytes(&v.to_le_bytes())
    }

    pub fn write_i32(&mut self, v: i32) -> &mut Self {
        self.write_bytes(&v.to_le_bytes())
    }

    pub fn write_u64(&mut self, v: u64) -> &mut Self {
        self.write_bytes(&v.to_le_bytes())
    }

    pub fn write_i64(&mut self, v: i64) -> &mut Self {
        self.write_bytes(&v.to_le_bytes())
    }

    pub fn write_f32(&mut self, v: f32) -> &mut Self {
        self.write_bytes(&v.to_le_bytes())
    }

    pub fn write_f64(&mut self, v: f64) -> &mut Self {
        self.write_bytes(&v.to_le_bytes())
    }

    /// `Compression.CompressVarUInt` (SQLite4-style variable length).
    pub fn write_var_u64(&mut self, v: u64) -> &mut Self {
        match v {
            0..=240 => self.write_u8(v as u8),
            241..=2287 => {
                let x = v - 240;
                self.write_u8((x >> 8) as u8 + 241).write_u8(x as u8)
            }
            2288..=67823 => {
                let x = v - 2288;
                self.write_u8(249)
                    .write_u8((x >> 8) as u8)
                    .write_u8(x as u8)
            }
            67824..=16_777_215 => self
                .write_u8(250)
                .write_bytes(&(v as u32).to_le_bytes()[..3]),
            16_777_216..=0xFFFF_FFFF => self.write_u8(251).write_u32(v as u32),
            0x1_0000_0000..=0xFF_FFFF_FFFF => self.write_u8(252).write_bytes(&v.to_le_bytes()[..5]),
            0x100_0000_0000..=0xFFFF_FFFF_FFFF => {
                self.write_u8(253).write_bytes(&v.to_le_bytes()[..6])
            }
            0x1_0000_0000_0000..=0xFF_FFFF_FFFF_FFFF => {
                self.write_u8(254).write_bytes(&v.to_le_bytes()[..7])
            }
            _ => self.write_u8(255).write_u64(v),
        }
    }

    /// `Compression.CompressVarInt` (zig-zag, then var uint).
    pub fn write_var_i64(&mut self, v: i64) -> &mut Self {
        self.write_var_u64(((v >> 63) ^ (v << 1)) as u64)
    }

    /// `WriteString`; `None` is null.
    pub fn write_string(&mut self, v: Option<&str>) -> &mut Self {
        match v {
            None => self.write_u16(0),
            Some(s) => {
                assert!(
                    s.len() <= MAX_STRING_LENGTH,
                    "string too long: {} bytes",
                    s.len()
                );
                self.write_u16(s.len() as u16 + 1).write_bytes(s.as_bytes())
            }
        }
    }

    /// `WriteBytesAndSize`; `None` is null.
    pub fn write_bytes_and_size(&mut self, v: Option<&[u8]>) -> &mut Self {
        match v {
            None => self.write_u32(0),
            Some(b) => self.write_u32(b.len() as u32 + 1).write_bytes(b),
        }
    }

    /// `WriteArray` / `WriteList` header: element count, -1 for null.
    pub fn write_array_len(&mut self, len: Option<usize>) -> &mut Self {
        self.write_i32(len.map_or(-1, |l| l as i32))
    }

    /// `WriteBlittableNullable`: a presence byte, then the value.
    pub fn write_nullable(&mut self, present: bool, value: impl FnOnce(&mut Self)) -> &mut Self {
        self.write_bool(present);
        if present {
            value(self);
        }
        self
    }

    pub fn write_vector2(&mut self, v: [f32; 2]) -> &mut Self {
        self.write_f32(v[0]).write_f32(v[1])
    }

    pub fn write_vector3(&mut self, v: [f32; 3]) -> &mut Self {
        self.write_f32(v[0]).write_f32(v[1]).write_f32(v[2])
    }

    /// Unity's `Quaternion` field order: x, y, z, w.
    pub fn write_quaternion(&mut self, q: [f32; 4]) -> &mut Self {
        self.write_f32(q[0])
            .write_f32(q[1])
            .write_f32(q[2])
            .write_f32(q[3])
    }

    /// `Color32`: r, g, b, a.
    pub fn write_color32(&mut self, c: [u8; 4]) -> &mut Self {
        self.write_bytes(&c)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    #[error("end of stream: needed {needed} bytes, {remaining} remaining")]
    EndOfStream { needed: usize, remaining: usize },
    #[error("invalid UTF-8 in string")]
    InvalidUtf8,
    #[error("length {0} exceeds the allocation limit")]
    TooLong(usize),
    #[error("invalid data: {0}")]
    InvalidData(&'static str),
}

pub type ReadResult<T> = Result<T, ReadError>;

#[derive(Clone, Debug)]
pub struct NetworkReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> NetworkReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub fn position(&self) -> usize {
        self.position
    }

    pub fn remaining(&self) -> usize {
        self.data.len() - self.position
    }

    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.position..]
    }

    pub fn read_bytes(&mut self, n: usize) -> ReadResult<&'a [u8]> {
        if self.remaining() < n {
            return Err(ReadError::EndOfStream {
                needed: n,
                remaining: self.remaining(),
            });
        }
        let s = &self.data[self.position..self.position + n];
        self.position += n;
        Ok(s)
    }

    fn array<const N: usize>(&mut self) -> ReadResult<[u8; N]> {
        Ok(self.read_bytes(N)?.try_into().unwrap())
    }

    pub fn read_u8(&mut self) -> ReadResult<u8> {
        Ok(self.read_bytes(1)?[0])
    }

    pub fn read_i8(&mut self) -> ReadResult<i8> {
        Ok(self.read_u8()? as i8)
    }

    /// `ReadBool`: any non-zero byte is true.
    pub fn read_bool(&mut self) -> ReadResult<bool> {
        Ok(self.read_u8()? != 0)
    }

    pub fn read_u16(&mut self) -> ReadResult<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    pub fn read_i16(&mut self) -> ReadResult<i16> {
        Ok(i16::from_le_bytes(self.array()?))
    }

    pub fn read_u32(&mut self) -> ReadResult<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    pub fn read_i32(&mut self) -> ReadResult<i32> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    pub fn read_u64(&mut self) -> ReadResult<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    pub fn read_i64(&mut self) -> ReadResult<i64> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    pub fn read_f32(&mut self) -> ReadResult<f32> {
        Ok(f32::from_le_bytes(self.array()?))
    }

    pub fn read_f64(&mut self) -> ReadResult<f64> {
        Ok(f64::from_le_bytes(self.array()?))
    }

    /// `Compression.DecompressVarUInt`.
    pub fn read_var_u64(&mut self) -> ReadResult<u64> {
        let b = self.read_u8()? as u64;
        if b < 241 {
            return Ok(b);
        }
        let b2 = self.read_u8()? as u64;
        if b <= 248 {
            return Ok(240 + ((b - 241) << 8) + b2);
        }
        let b3 = self.read_u8()? as u64;
        if b == 249 {
            return Ok(2288 + (b2 << 8) + b3);
        }
        let mut value = b2 | (b3 << 8);
        let extra = match b {
            250 => 1,
            251 => 2,
            252 => 3,
            253 => 4,
            254 => 5,
            _ => 6,
        };
        for i in 0..extra {
            value |= (self.read_u8()? as u64) << (16 + 8 * i);
        }
        Ok(value)
    }

    pub fn read_var_i64(&mut self) -> ReadResult<i64> {
        let v = self.read_var_u64()?;
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    pub fn read_string(&mut self) -> ReadResult<Option<String>> {
        let len = self.read_u16()?;
        if len == 0 {
            return Ok(None);
        }
        let bytes = self.read_bytes(len as usize - 1)?;
        String::from_utf8(bytes.to_vec())
            .map(Some)
            .map_err(|_| ReadError::InvalidUtf8)
    }

    pub fn read_bytes_and_size(&mut self) -> ReadResult<Option<&'a [u8]>> {
        let count = self.read_u32()?;
        if count == 0 {
            return Ok(None);
        }
        let n = (count - 1) as usize;
        if n > ALLOCATION_LIMIT {
            return Err(ReadError::TooLong(n));
        }
        self.read_bytes(n).map(Some)
    }

    /// `ReadArray` / `ReadList` header; `None` for null.
    pub fn read_array_len(&mut self) -> ReadResult<Option<usize>> {
        let n = self.read_i32()?;
        if n < 0 {
            return Ok(None);
        }
        if n as usize > ALLOCATION_LIMIT {
            return Err(ReadError::TooLong(n as usize));
        }
        Ok(Some(n as usize))
    }

    pub fn read_vector2(&mut self) -> ReadResult<[f32; 2]> {
        Ok([self.read_f32()?, self.read_f32()?])
    }

    pub fn read_vector3(&mut self) -> ReadResult<[f32; 3]> {
        Ok([self.read_f32()?, self.read_f32()?, self.read_f32()?])
    }

    pub fn read_quaternion(&mut self) -> ReadResult<[f32; 4]> {
        Ok([
            self.read_f32()?,
            self.read_f32()?,
            self.read_f32()?,
            self.read_f32()?,
        ])
    }

    pub fn read_color32(&mut self) -> ReadResult<[u8; 4]> {
        self.array()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn var_uint_round_trip_at_every_boundary() {
        let values = [
            0u64,
            240,
            241,
            2287,
            2288,
            67823,
            67824,
            16_777_215,
            16_777_216,
            0xFFFF_FFFF,
            0x1_0000_0000,
            0xFF_FFFF_FFFF,
            0x100_0000_0000,
            0xFFFF_FFFF_FFFF,
            0x1_0000_0000_0000,
            0xFF_FFFF_FFFF_FFFF,
            u64::MAX,
        ];
        let sizes = [1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9];
        for (v, size) in values.into_iter().zip(sizes) {
            let mut w = NetworkWriter::new();
            w.write_var_u64(v);
            assert_eq!(w.len(), size, "size of {v}");
            assert_eq!(NetworkReader::new(w.as_bytes()).read_var_u64().unwrap(), v);
        }
        for v in [0i64, -1, 1, -64, i64::MIN, i64::MAX] {
            let mut w = NetworkWriter::new();
            w.write_var_i64(v);
            assert_eq!(NetworkReader::new(w.as_bytes()).read_var_i64().unwrap(), v);
        }
    }

    #[test]
    fn strings_and_bytes() {
        let mut w = NetworkWriter::new();
        w.write_string(None)
            .write_string(Some(""))
            .write_string(Some("ść"))
            .write_bytes_and_size(None)
            .write_bytes_and_size(Some(&[9]));
        assert_eq!(
            w.as_bytes(),
            &[
                0, 0, 1, 0, 5, 0, 0xC5, 0x9B, 0xC4, 0x87, 0, 0, 0, 0, 2, 0, 0, 0, 9
            ]
        );
        let mut r = NetworkReader::new(w.as_bytes());
        assert_eq!(r.read_string().unwrap(), None);
        assert_eq!(r.read_string().unwrap(), Some(String::new()));
        assert_eq!(r.read_string().unwrap().as_deref(), Some("ść"));
        assert_eq!(r.read_bytes_and_size().unwrap(), None);
        assert_eq!(r.read_bytes_and_size().unwrap(), Some(&[9u8][..]));
        assert!(matches!(r.read_u8(), Err(ReadError::EndOfStream { .. })));
    }

    #[test]
    fn reused_buffer_starts_empty_and_can_be_rolled_back() {
        let mut w = NetworkWriter::from_buffer(vec![0xAA, 0xBB, 0xCC]);
        assert!(w.is_empty(), "reuse must not append to stale bytes");
        w.write_u8(1).write_u8(2);
        w.patch_u8(0, 0x7F);
        assert_eq!(w.as_bytes(), &[0x7F, 2]);
        w.truncate(1);
        assert_eq!(w.as_bytes(), &[0x7F]);
    }
}
