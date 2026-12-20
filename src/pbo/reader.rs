use crate::lzss::decompress_lzss_slice;
use crate::pbo::entry::{decode_cstring, Entry, EntryHeader};
use crate::pbo::error::{PboError, Result};
use indexmap::IndexMap;
use memmap2::Mmap;
use rayon::prelude::*;
use sha1::{Digest, Sha1};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const PBO_MAGIC: &[u8; 4] = b"sreV";

#[derive(Debug)]
enum Backing {
    Mmap(Mmap),
    Buf(Vec<u8>),
}

impl Backing {
    fn as_slice(&self) -> &[u8] {
        match self {
            Backing::Mmap(m) => m.as_ref(),
            Backing::Buf(b) => b.as_slice(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct UnpackReport {
    pub files_extracted: usize,
    pub bytes_written: u64,
    pub pbo_json_written: bool,
    pub json_path: Option<PathBuf>,
}

#[derive(Debug)]
pub struct PboFile {
    pub properties: IndexMap<String, String>,
    pub entries: Vec<Entry>,
    pub hash: [u8; 20],
    index: HashMap<String, usize>,
    backing: Backing,
}

impl PboFile {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let file = File::open(path.as_ref())?;
        let mmap = unsafe { Mmap::map(&file)? };
        Self::from_backing(Backing::Mmap(mmap))
    }

    /// Open without SHA1 verification: fast browsing/listing. Extraction
    /// (unpack_pbo) still verifies the hash before writing any files.
    pub fn open_unverified<P: AsRef<Path>>(path: P) -> Result<Self> {
        let file = File::open(path.as_ref())?;
        let mmap = unsafe { Mmap::map(&file)? };
        Self::from_backing_verify(Backing::Mmap(mmap), false)
    }

    pub fn from_reader<R: Read + Seek>(mut reader: R) -> Result<Self> {
        let mut buf = Vec::new();
        reader.seek(SeekFrom::Start(0))?;
        reader.read_to_end(&mut buf)?;
        Self::from_backing(Backing::Buf(buf))
    }

    fn from_backing(backing: Backing) -> Result<Self> {
        Self::from_backing_verify(backing, true)
    }

    fn from_backing_verify(backing: Backing, verify: bool) -> Result<Self> {
        let parsed = parse_pbo(backing.as_slice(), verify)?;
        Ok(Self::from_parsed(backing, parsed))
    }

    fn from_parsed(backing: Backing, parsed: ParsedPbo) -> Self {
        let index = build_index(&parsed.entries);
        Self {
            properties: parsed.properties,
            entries: parsed.entries,
            hash: parsed.hash,
            index,
            backing,
        }
    }

    pub fn data(&self) -> &[u8] {
        self.backing.as_slice()
    }

    pub fn entry_bytes<'a>(&'a self, entry: &Entry) -> Result<Cow<'a, [u8]>> {
        let data = self.data();
        let start = entry.data_offset as usize;
        let end = start
            .checked_add(entry.header.data_size as usize)
            .ok_or(PboError::Invalid("entry data range overflow"))?;
        if end > data.len() {
            return Err(PboError::Invalid("entry data out of bounds"));
        }
        let raw = &data[start..end];
        if entry.is_compressed() {
            let expected = entry.header.original_size as usize;
            if expected == 0 {
                return Ok(Cow::Owned(Vec::new()));
            }
            let (read_size, out) = decompress_lzss_slice(raw, expected, false).map_err(|e| {
                PboError::InvalidMsg(format!(
                    "lzss decompress failed for '{}': {e}",
                    entry.filename()
                ))
            })?;
            if read_size != entry.header.data_size as usize {
                return Err(PboError::InvalidMsg(format!(
                    "lzss checksum mismatch for '{}': consumed {} bytes but entry declares {}",
                    entry.filename(),
                    read_size,
                    entry.header.data_size
                )));
            }
            Ok(Cow::Owned(out))
        } else {
            Ok(Cow::Borrowed(raw))
        }
    }

    /// Explicit opt-in for obfuscated/compressed entries whose compressed payload
    /// does not match declared sizes. Normal reads stay strict; use only when the
    /// caller intentionally accepts obfuscation garbage.
    pub fn entry_bytes_allow_obfuscated<'a>(&'a self, entry: &Entry) -> Result<Cow<'a, [u8]>> {
        let data = self.data();
        let start = entry.data_offset as usize;
        let end = start
            .checked_add(entry.header.data_size as usize)
            .ok_or(PboError::Invalid("entry data range overflow"))?;
        if end > data.len() {
            return Err(PboError::Invalid("entry data out of bounds"));
        }
        let raw = &data[start..end];
        if entry.is_compressed() {
            let expected = entry.header.original_size as usize;
            if expected == 0 {
                return Ok(Cow::Owned(Vec::new()));
            }
            match decompress_lzss_slice(raw, expected, false) {
                Ok((read_size, out)) if read_size == entry.header.data_size as usize => {
                    Ok(Cow::Owned(out))
                }
                Ok(_) | Err(_) => Ok(Cow::Borrowed(raw)),
            }
        } else {
            Ok(Cow::Borrowed(raw))
        }
    }

    pub fn entry_data(&self, entry: &Entry) -> Result<Vec<u8>> {
        Ok(self.entry_bytes(entry)?.into_owned())
    }

    pub fn get(&self, name: &str) -> Option<&Entry> {
        let needle = normalize_lookup(name);
        self.index.get(&needle).map(|&i| &self.entries[i])
    }

    pub fn unpack_to<P: AsRef<Path>>(&self, output: P, use_prefix: bool) -> Result<UnpackReport> {
        unpack_pbo_file(self, output.as_ref(), use_prefix)
    }
}

#[derive(Debug)]
pub struct PboReader {
    inner: PboFile,
}

impl PboReader {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        Ok(Self {
            inner: PboFile::open(path)?,
        })
    }

    pub fn from_path<P: AsRef<Path>>(path: P) -> Result<Self> {
        Self::open(path)
    }

    pub fn open_unverified<P: AsRef<Path>>(path: P) -> Result<Self> {
        Ok(Self {
            inner: PboFile::open_unverified(path)?,
        })
    }

    pub fn from_reader<R: Read + Seek>(reader: R) -> Result<Self> {
        Ok(Self {
            inner: PboFile::from_reader(reader)?,
        })
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::from_reader(std::io::Cursor::new(bytes))
    }

    pub fn get(&self, name: &str) -> Option<&Entry> {
        self.inner.get(name)
    }

    pub fn get_entry(&self, name: &str) -> Option<&Entry> {
        self.get(name)
    }

    pub fn read_entry_bytes(&self, entry: &Entry) -> Result<Vec<u8>> {
        self.entry_data(entry)
    }

    pub fn file(&self) -> &PboFile {
        &self.inner
    }

    pub fn into_file(self) -> PboFile {
        self.inner
    }

    pub fn properties(&self) -> &IndexMap<String, String> {
        &self.inner.properties
    }

    pub fn entries(&self) -> &[Entry] {
        &self.inner.entries
    }

    pub fn hash(&self) -> &[u8; 20] {
        &self.inner.hash
    }

    pub fn entry_data(&self, entry: &Entry) -> Result<Vec<u8>> {
        self.inner.entry_data(entry)
    }

    pub fn entry_bytes<'a>(&'a self, entry: &Entry) -> Result<Cow<'a, [u8]>> {
        self.inner.entry_bytes(entry)
    }

    pub fn unpack_to<P: AsRef<Path>>(&self, output: P, use_prefix: bool) -> Result<UnpackReport> {
        self.inner.unpack_to(output, use_prefix)
    }
}

fn build_index(entries: &[Entry]) -> HashMap<String, usize> {
    let mut m = HashMap::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        m.entry(normalize_lookup(e.filename())).or_insert(i);
    }
    m
}

fn normalize_lookup(name: &str) -> String {
    name.replace('/', "\\").to_lowercase()
}

struct ParsedPbo {
    properties: IndexMap<String, String>,
    entries: Vec<Entry>,
    hash: [u8; 20],
}

fn parse_pbo(data: &[u8], verify_hash: bool) -> Result<ParsedPbo> {
    if data.len() < 21
        || data[0] != 0
        || &data[1..5] != PBO_MAGIC
        || data[5..21].iter().any(|&b| b != 0)
    {
        return Err(PboError::Invalid("invalid pbo header"));
    }
    let mut pos = 21usize;
    let mut properties = IndexMap::new();
    loop {
        if pos >= data.len() {
            return Err(PboError::Invalid("unexpected eof in properties"));
        }
        if data[pos] == 0 {
            pos += 1;
            break;
        }
        let key = read_cstr(data, &mut pos)?;
        let value = read_cstr(data, &mut pos)?;
        properties.insert(key, value);
    }
    let mut headers: Vec<EntryHeader> = Vec::new();
    loop {
        if pos >= data.len() {
            return Err(PboError::Invalid("unexpected eof in entry headers"));
        }
        if data[pos] == 0 {
            let boundary = parse_entry_header(data, &mut pos)?;
            if !boundary.is_boundary() {
                return Err(PboError::Invalid("invalid boundary entry"));
            }
            break;
        }
        let hdr = parse_entry_header(data, &mut pos)?;
        if hdr.filename.is_empty() {
            if hdr.is_boundary() {
                break;
            }
            return Err(PboError::Invalid("empty filename in entry header"));
        }
        headers.push(hdr);
    }
    let mut data_pos = pos as u64;
    let mut entries = Vec::with_capacity(headers.len());
    for header in headers {
        let entry = Entry { data_offset: data_pos, header };
        data_pos = data_pos.checked_add(u64::from(entry.header.data_size)).ok_or(PboError::Invalid("data offset overflow"))?;
        entries.push(entry);
    }
    let expected_end = data_pos.checked_add(21).ok_or(PboError::Invalid("hash offset overflow"))? as usize;
    if expected_end != data.len() {
        if data.len() < expected_end {
            return Err(PboError::Invalid("missing sha1 hash"));
        }
        return Err(PboError::Invalid("trailing data after PBO"));
    }
    let mut hash = [0u8; 20];
    hash.copy_from_slice(&data[data.len() - 20..]);
    if verify_hash {
        verify_pbo_hash(data, data_pos, &hash)?;
    }
    Ok(ParsedPbo { properties, entries, hash })
}

fn read_cstr(data: &[u8], pos: &mut usize) -> Result<String> {
    let start = *pos;
    let rel = data[start..].iter().position(|&b| b == 0).ok_or(PboError::Invalid("unterminated cstring"))?;
    let end = start + rel;
    *pos = end + 1;
    Ok(decode_cstring(&data[start..end]))
}

fn read_slice_u32(data: &[u8], pos: &mut usize) -> Result<u32> {
    if *pos + 4 > data.len() {
        return Err(PboError::Invalid("unexpected eof in entry header"));
    }
    let v = u32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(v)
}

fn parse_entry_header(data: &[u8], pos: &mut usize) -> Result<EntryHeader> {
    let filename = read_cstr(data, pos)?;
    if *pos + 4 > data.len() {
        return Err(PboError::Invalid("unexpected eof in entry header"));
    }
    let mut mime_type = [0u8; 4];
    mime_type.copy_from_slice(&data[*pos..*pos + 4]);
    *pos += 4;
    Ok(EntryHeader {
        filename,
        mime_type,
        original_size: read_slice_u32(data, pos)?,
        reserved: read_slice_u32(data, pos)?,
        timestamp: read_slice_u32(data, pos)?,
        data_size: read_slice_u32(data, pos)?,
    })
}

fn verify_pbo_hash(data: &[u8], data_pos: u64, expected: &[u8; 20]) -> Result<()> {
    // Real Arma 3 PBOs: SHA1 over all bytes before the 20-byte hash
    // (covers 0..data_pos, i.e. excludes trailing 0 marker and hash itself).
    // Observed on Contact props_f_contact.pbo: hash == SHA1(file[..len-21]).
    let mut hasher = Sha1::new();
    hasher.update(&data[..(data_pos as usize)]);
    let got: [u8; 20] = hasher.clone().finalize().into();
    if &got == expected {
        return Ok(());
    }
    // Compatibility: accept SHA1 including trailing marker (some writers).
    // Clone-before-finalize above keeps state, so this is O(1) extra, not a re-read.
    hasher.update(&[0]);
    let got2: [u8; 20] = hasher.finalize().into();
    if &got2 == expected {
        return Ok(());
    }
    Err(PboError::Invalid("sha1 hash mismatch"))
}

fn sanitize_entry_path(filename: &str) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    let mut has_component = false;
    for part in filename.split(['\\', '/']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(PboError::PathTraversal(filename.to_string()));
        }
        out.push(part);
        has_component = true;
    }
    if !has_component {
        return Err(PboError::InvalidMsg(format!(
            "empty entry path: {filename}"
        )));
    }
    Ok(out)
}

pub fn unpack_pbo(input: &Path, output: &Path, use_prefix: bool) -> Result<UnpackReport> {
    let file = File::open(input)?;
    let mmap = unsafe { Mmap::map(&file)? };
    let backing = Backing::Mmap(mmap);
    // Verify structure + SHA1 before creating any output files.
    // The file is not trusted until hash verification passes.
    let parsed = parse_pbo(backing.as_slice(), true)?;
    let pbo = PboFile::from_parsed(backing, parsed);
    unpack_pbo_file(&pbo, output, use_prefix)
}

pub fn unpack_pbo_simple<P: AsRef<Path>, Q: AsRef<Path>>(pbo_path: P, out_dir: Q) -> Result<()> {
    unpack_pbo(pbo_path.as_ref(), out_dir.as_ref(), false).map(|_| ())
}

fn unpack_pbo_file(pbo: &PboFile, output: &Path, use_prefix: bool) -> Result<UnpackReport> {
    let prefix = pbo
        .properties
        .get("prefix")
        .map(|s| s.as_str())
        .unwrap_or("");
    let base = if use_prefix && !prefix.is_empty() {
        let mut b = output.to_path_buf();
        for part in prefix.split(['\\', '/']) {
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." {
                return Err(PboError::PathTraversal(prefix.to_string()));
            }
            b.push(part);
        }
        b
    } else {
        output.to_path_buf()
    };

    fs::create_dir_all(&base)?;

    struct Plan {
        out_path: PathBuf,
        entry_idx: usize,
    }
    let mut plans = Vec::with_capacity(pbo.entries.len());
    let mut dirs: Vec<PathBuf> = Vec::new();
    for (idx, entry) in pbo.entries.iter().enumerate() {
        let rel = sanitize_entry_path(&entry.header.filename)?;
        let out_path = base.join(rel);
        if let Some(parent) = out_path.parent() {
            if parent != base.as_path() {
                dirs.push(parent.to_path_buf());
            }
        }
        plans.push(Plan { out_path, entry_idx: idx });
    }

    dirs.sort();
    dirs.dedup();
    for dir in &dirs {
        fs::create_dir_all(dir)?;
    }

    // Grouped parallel extraction: each worker processes a contiguous
    // chunk of the plan sequentially (preserving PBO data locality and
    // mmap page order) while workers run concurrently. This overlaps
    // file-create/write syscalls (and AV scanning) across cores without
    // the IO thrash of fully interleaved per-entry parallelism on HDDs.
    let extract_one = |plan: &Plan| -> Result<u64> {
        let entry = &pbo.entries[plan.entry_idx];
        let bytes = pbo.entry_bytes(entry)?;
        fs::write(&plan.out_path, bytes.as_ref())?;
        Ok(bytes.len() as u64)
    };
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(8);
    let results: Vec<Result<u64>> = if plans.len() <= 64 || workers <= 1 {
        let mut out = Vec::with_capacity(plans.len());
        for plan in &plans {
            out.push(extract_one(plan));
        }
        out
    } else {
        let chunk = plans.len().div_ceil(workers);
        plans
            .par_chunks(chunk)
            .map(|chunk| chunk.iter().map(&extract_one).collect::<Vec<_>>())
            .collect::<Vec<_>>()
            .into_iter()
            .flatten()
            .collect()
    };

    let mut report = UnpackReport::default();
    for r in results {
        let n = r?;
        report.files_extracted += 1;
        report.bytes_written += n;
    }

    let has_meta = pbo.properties.contains_key("prefix")
        || pbo.properties.contains_key("product")
        || pbo.properties.contains_key("version");
    if has_meta {
        write_pbo_json(&base, &pbo.properties)?;
        report.pbo_json_written = true;
        report.json_path = Some(base.join("pbo.json"));
    }

    Ok(report)
}

fn write_pbo_json(base: &Path, properties: &IndexMap<String, String>) -> Result<()> {
    let headers: Vec<serde_json::Value> = properties
        .iter()
        .map(|(k, v)| serde_json::json!({"name": k, "value": v}))
        .collect();
    let json = serde_json::json!({
        "compress": {
            "exclude": [],
            "include": []
        },
        "headers": headers
    });
    let mut out = serde_json::to_string_pretty(&json)
        .map_err(|e| PboError::InvalidMsg(format!("failed to serialize pbo.json: {e}")))?;
    out.push('\n');
    fs::write(base.join("pbo.json"), out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lzss::compress_lzss;
    use crate::pbo::entry::{COMPRESSION_MAGIC, ZERO_MIME};
    use sha1::{Digest, Sha1};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn build_simple_pbo() -> Vec<u8> {
        let mut out = Vec::new();
        out.push(0);
        out.extend_from_slice(b"sreV");
        out.extend_from_slice(&[0u8; 16]);
        out.extend_from_slice(b"prefix\0");
        out.extend_from_slice(b"test\\addon\0");
        out.push(0);
        let filename = b"file.txt\0";
        out.extend_from_slice(filename);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&5u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&5u32.to_le_bytes());
        out.push(0);
        out.extend_from_slice(ZERO_MIME);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"hello");
        finalize_pbo(out)
    }

    fn finalize_pbo(mut out: Vec<u8>) -> Vec<u8> {
        let mut hasher = Sha1::new();
        hasher.update(&out[..]);
        let hash: [u8; 20] = hasher.finalize().into();
        out.push(0);
        out.extend_from_slice(&hash);
        out
    }

    fn build_compressed_pbo(payload: &[u8]) -> Vec<u8> {
        let compressed = compress_lzss(payload, false);
        let mut out = Vec::new();
        out.push(0);
        out.extend_from_slice(b"sreV");
        out.extend_from_slice(&[0u8; 16]);
        out.push(0); // no properties
        out.extend_from_slice(b"data.bin\0");
        out.extend_from_slice(COMPRESSION_MAGIC);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.push(0);
        out.extend_from_slice(ZERO_MIME);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&compressed);
        finalize_pbo(out)
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("pbocraft-{name}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn parse_simple() {
        let data = build_simple_pbo();
        let pbo = PboFile::from_backing(Backing::Buf(data)).unwrap();
        assert_eq!(pbo.properties.get("prefix").unwrap(), "test\\addon");
        assert_eq!(pbo.entries.len(), 1);
        assert_eq!(pbo.entries[0].filename(), "file.txt");
        let content = pbo.entry_data(&pbo.entries[0]).unwrap();
        assert_eq!(content, b"hello");
    }

    #[test]
    fn parses_cp1251_header_strings() {
        // Arma tools store header strings in ANSI, not UTF-8: CP1251 here.
        let product = b"\xCF\xF0\xEE\xE4\xF3\xEA\xF2"; // "Продукт"
        let filename = b"Equipment\\\xD1\xED\xE0\xF0\xFF\xE4\xFB.sqf"; // "Equipment\Снаряды.sqf"
        let mut out = Vec::new();
        out.push(0);
        out.extend_from_slice(b"sreV");
        out.extend_from_slice(&[0u8; 16]);
        out.extend_from_slice(b"product\0");
        out.extend_from_slice(product);
        out.push(0);
        out.push(0); // properties terminator
        out.extend_from_slice(filename);
        out.push(0);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&5u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&5u32.to_le_bytes());
        out.push(0);
        out.extend_from_slice(ZERO_MIME);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"hello");
        let data = finalize_pbo(out);

        let pbo = PboFile::from_backing(Backing::Buf(data)).unwrap();
        assert_eq!(pbo.properties.get("product").unwrap(), "Продукт");
        assert_eq!(pbo.entries.len(), 1);
        assert_eq!(pbo.entries[0].filename(), "Equipment\\Снаряды.sqf");
        assert_eq!(pbo.entry_data(&pbo.entries[0]).unwrap(), b"hello");
    }

    #[test]
    fn rejects_truncated_hash() {
        let mut data = build_simple_pbo();
        data.truncate(data.len() - 5); // cut hash tail
        let err = PboFile::from_backing(Backing::Buf(data)).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("missing sha1 hash") || msg.contains("trailing data"), "{msg}");
    }

    #[test]
    fn rejects_wrong_sha1() {
        let mut data = build_simple_pbo();
        let last = data.len() - 1;
        data[last] ^= 0xFF;
        let err = PboFile::from_backing(Backing::Buf(data)).unwrap_err();
        assert!(err.to_string().contains("sha1 hash mismatch"), "{err}");
    }

    #[test]
    fn rejects_trailing_garbage_after_trailer() {
        let mut data = build_simple_pbo();
        data.extend_from_slice(b"mutable-junk");
        let err = PboFile::from_backing(Backing::Buf(data)).unwrap_err();
        assert!(
            err.to_string().contains("trailing data after PBO"),
            "{err}"
        );
    }

    #[test]
    fn rejects_bad_compressed_checksum() {
        let payload = b"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let mut data = build_compressed_pbo(payload);
        // Flip a byte inside compressed payload (before trailing hash) to break lzss/checksum.
        let flip_at = data.len() - 21 - 5;
        data[flip_at] ^= 0xFF;
        // Recompute PBO hash so file-level hash is valid; defect is inside compressed entry.
        let body_len = data.len() - 21;
        let mut hasher = Sha1::new();
        hasher.update(&data[..body_len]);
        let hash: [u8; 20] = hasher.finalize().into();
        data[body_len + 1..].copy_from_slice(&hash);

        let pbo = PboFile::from_backing(Backing::Buf(data)).unwrap();
        let err = pbo.entry_bytes(&pbo.entries[0]).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("lzss decompress failed") || msg.contains("lzss checksum mismatch"),
            "{msg}"
        );
    }

    #[test]
    fn rejects_bad_compressed_size_tail() {
        let payload = b"repeat repeat repeat repeat repeat repeat repeat";
        let mut compressed = compress_lzss(payload, false);
        compressed.push(0x00); // trailing garbage inside declared payload
        let mut out = Vec::new();
        out.push(0);
        out.extend_from_slice(b"sreV");
        out.extend_from_slice(&[0u8; 16]);
        out.push(0);
        out.extend_from_slice(b"data.bin\0");
        out.extend_from_slice(COMPRESSION_MAGIC);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.push(0);
        out.extend_from_slice(ZERO_MIME);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&compressed);
        let data = finalize_pbo(out);

        let pbo = PboFile::from_backing(Backing::Buf(data)).unwrap();
        let err = pbo.entry_bytes(&pbo.entries[0]).unwrap_err();
        assert!(
            err.to_string().contains("lzss checksum mismatch"),
            "{err}"
        );
    }

    #[test]
    fn unpack_rejects_bad_hash_without_creating_files() {
        let mut data = build_simple_pbo();
        let last = data.len() - 1;
        data[last] ^= 0xFF;
        let input = temp_dir("bad-hash-input.pbo");
        let output = temp_dir("bad-hash-out");
        std::fs::write(&input, &data).unwrap();

        let err = unpack_pbo(&input, &output, false).unwrap_err();
        assert!(err.to_string().contains("sha1 hash mismatch"), "{err}");
        assert!(
            !output.exists(),
            "output dir must not be created for bad hash"
        );

        let _ = std::fs::remove_file(&input);
    }

    #[test]
    fn unpack_rejects_trailing_garbage_without_creating_files() {
        let mut data = build_simple_pbo();
        data.extend_from_slice(b"junk");
        let input = temp_dir("trailing-input.pbo");
        let output = temp_dir("trailing-out");
        std::fs::write(&input, &data).unwrap();

        let err = unpack_pbo(&input, &output, false).unwrap_err();
        assert!(err.to_string().contains("trailing data after PBO"), "{err}");
        assert!(!output.exists(), "output dir must not be created");

        let _ = std::fs::remove_file(&input);
    }
}


