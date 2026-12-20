use crate::pbo::error::Result;
use std::io::{Read, Write};

pub const COMPRESSION_MAGIC: &[u8; 4] = b"srpC";
pub const ZERO_MIME: &[u8; 4] = b"\0\0\0\0";

#[derive(Debug, Clone, Default)]
pub struct EntryHeader {
    pub filename: String,
    pub mime_type: [u8; 4],
    pub original_size: u32,
    pub reserved: u32,
    pub timestamp: u32,
    pub data_size: u32,
}

impl EntryHeader {
    pub fn is_boundary(&self) -> bool {
        self.filename.is_empty()
            && self.mime_type == *ZERO_MIME
            && self.original_size == 0
            && self.reserved == 0
            && self.timestamp == 0
            && self.data_size == 0
    }

    pub fn read<R: Read>(r: &mut R) -> Result<Self> {
        let filename = read_cstring(r)?;
        let mut mime_type = [0u8; 4];
        r.read_exact(&mut mime_type)?;
        let original_size = read_u32(r)?;
        let reserved = read_u32(r)?;
        let timestamp = read_u32(r)?;
        let data_size = read_u32(r)?;
        Ok(Self {
            filename,
            mime_type,
            original_size,
            reserved,
            timestamp,
            data_size,
        })
    }

    pub fn write<W: Write>(&self, w: &mut W) -> Result<()> {
        write_cstring(w, &self.filename)?;
        w.write_all(&self.mime_type)?;
        write_u32(w, self.original_size)?;
        write_u32(w, self.reserved)?;
        write_u32(w, self.timestamp)?;
        write_u32(w, self.data_size)?;
        Ok(())
    }

    pub fn boundary() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub header: EntryHeader,
    pub data_offset: u64,
}

impl Entry {
    pub fn filename(&self) -> &str {
        &self.header.filename
    }
    pub fn is_compressed(&self) -> bool {
        &self.header.mime_type == COMPRESSION_MAGIC
    }
    pub fn effective_size(&self) -> u32 {
        if self.is_compressed() {
            self.header.original_size
        } else {
            self.header.data_size
        }
    }
}

/// Decodes a NUL-terminated PBO header string.
///
/// Header strings are byte strings and are not guaranteed to be UTF-8: Arma
/// tools write them in the author's ANSI code page (CP1251 for missions from
/// Russian authors). Valid UTF-8 is kept as-is; anything else is decoded as
/// Windows-1251, with lossy UTF-8 as the last resort.
pub fn decode_cstring(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        Err(_) => {
            let (decoded, had_errors) = encoding_rs::WINDOWS_1251.decode_without_bom_handling(raw);
            if had_errors {
                String::from_utf8_lossy(raw).into_owned()
            } else {
                decoded.into_owned()
            }
        }
    }
}

pub fn read_cstring<R: Read>(r: &mut R) -> Result<String> {
    let mut buf = Vec::with_capacity(64);
    let mut b = [0u8; 1];
    loop {
        r.read_exact(&mut b)?;
        if b[0] == 0 {
            break;
        }
        buf.push(b[0]);
    }
    Ok(decode_cstring(&buf))
}

pub fn write_cstring<W: Write>(w: &mut W, s: &str) -> Result<()> {
    w.write_all(s.as_bytes())?;
    w.write_all(&[0])?;
    Ok(())
}

pub fn read_u32<R: Read>(r: &mut R) -> Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

pub fn write_u32<W: Write>(w: &mut W, v: u32) -> Result<()> {
    w.write_all(&v.to_le_bytes())?;
    Ok(())
}

pub fn read_u8<R: Read>(r: &mut R) -> Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

#[cfg(test)]
mod tests {
    use super::decode_cstring;

    #[test]
    fn decodes_utf8_and_cp1251() {
        assert_eq!(decode_cstring("Снаряды".as_bytes()), "Снаряды");
        assert_eq!(decode_cstring(b"\xD1\xED\xE0\xF0\xFF\xE4\xFB"), "Снаряды");
    }
}
