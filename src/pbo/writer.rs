use crate::lzss::{compress_lzss_bounded_with_scratch, LzssScratch};
use crate::pbo::entry::{write_cstring, EntryHeader, COMPRESSION_MAGIC, ZERO_MIME};
use crate::pbo::error::{PboError, Result};
use indexmap::IndexMap;
use rayon::prelude::*;
use serde::Deserialize;
use sha1::{Digest, Sha1};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct PackOptions {
    pub compress: bool,
    pub compress_threshold: usize,
    /// Minimum byte savings required to keep compressed output.
    /// If compression saves fewer than this many bytes, the entry is stored raw.
    /// Default: 16 bytes, to avoid micro-compressions with negligible size win and extra CPU.
    pub min_compress_gain: usize,
    pub no_compress_exts: Vec<String>,
    /// Root-relative file names excluded from packed entries (case-insensitive, root only).
    pub exclude_names: Vec<String>,
    pub threads: Option<usize>,
    pub prefix: Option<String>,
    pub properties: IndexMap<String, String>,
    pub compress_include: Vec<String>,
    pub compress_exclude: Vec<String>,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            compress: true,
            compress_threshold: 0,
            min_compress_gain: 16,
            no_compress_exts: default_no_compress_exts(),
            exclude_names: vec!["pbo.json".to_string(), "$pboprefix$.txt".to_string()],
            threads: None,
            prefix: None,
            properties: IndexMap::new(),
            compress_include: Vec::new(),
            compress_exclude: Vec::new(),
        }
    }
}

fn default_no_compress_exts() -> Vec<String> {
    [
        "paa", "jpg", "jpeg", "png", "ogg", "wss", "wav", "mp3", "p3d", "rtm", "rvmat", "pac",
        "fxy", "wrp", "pbo", "zip", "7z", "gz", "bisign", "bikey",
    ]
    .into_iter()
    .map(|s| s.to_string())
    .collect()
}

#[derive(Debug, Clone, Default)]
pub struct PackReport {
    pub output: PathBuf,
    pub files: usize,
    pub original_bytes: u64,
    pub stored_bytes: u64,
    pub compressed_files: usize,
}

#[derive(Debug, Deserialize, Default)]
struct PboJson {
    #[serde(default)]
    headers: Vec<PboJsonHeader>,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    product: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    compress: PboJsonCompress,
}

#[derive(Debug, Deserialize, Default)]
struct PboJsonCompress {
    #[serde(default)]
    include: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct PboJsonHeader {
    name: String,
    value: String,
}

#[derive(Debug)]
struct ScannedFile {
    rel: String,
    rel_lower: String,
    abs: PathBuf,
    size: u64,
    timestamp: u32,
    ext_lower: String,
}

enum StoredData {
    OnDisk(PathBuf),
    Bytes(Vec<u8>),
}

struct PackedFile {
    header: EntryHeader,
    data: StoredData,
}

struct HashWriter<W: Write> {
    inner: W,
    hasher: Sha1,
}

impl<W: Write> HashWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: Sha1::new(),
        }
    }

    fn finish(mut self) -> io::Result<(W, [u8; 20])> {
        let hash: [u8; 20] = self.hasher.clone().finalize().into();
        self.inner.flush()?;
        Ok((self.inner, hash))
    }
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub fn pack_dir<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    output: Q,
    options: &PackOptions,
) -> Result<PackReport> {
    let input = input.as_ref();
    let output = output.as_ref();
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let tmp_path = temp_output_path(output);
    let file = File::create(&tmp_path).map_err(|e| PboError::Io(e))?;
    let writer = BufWriter::with_capacity(1024 * 1024, file);
    let report = match pack_dir_to_writer_internal(input, writer, options, output.to_path_buf()) {
        Ok(r) => r,
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
    };

    atomic_replace_output(&tmp_path, output)?;
    Ok(report)
}

fn atomic_replace_output(tmp_path: &Path, output: &Path) -> Result<()> {
    let backup_path = backup_output_path(output);
    let mut backup_made = false;

    if output.exists() {
        if backup_path.exists() {
            fs::remove_file(&backup_path)?;
        }
        fs::rename(output, &backup_path).map_err(|e| {
            let _ = fs::remove_file(tmp_path);
            PboError::Io(e)
        })?;
        backup_made = true;
    }

    match fs::rename(tmp_path, output) {
        Ok(()) => {
            if backup_made && backup_path.exists() {
                let _ = fs::remove_file(&backup_path);
            }
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(tmp_path);
            if backup_made && backup_path.exists() {
                let _ = fs::rename(&backup_path, output);
            }
            Err(PboError::Io(e))
        }
    }
}

pub fn pack_dir_to_writer<P: AsRef<Path>, W: Write>(
    input: P,
    writer: W,
    options: &PackOptions,
) -> Result<PackReport> {
    pack_dir_to_writer_internal(input.as_ref(), writer, options, PathBuf::from("<writer>"))
}

pub fn pack_dir_to_bytes(input: &Path, options: &PackOptions) -> Result<Vec<u8>> {
    let estimated = estimate_output_size(input, options).unwrap_or(0);
    let mut buf = Vec::with_capacity(estimated as usize);
    pack_dir_to_writer_internal(input, &mut buf, options, PathBuf::from("<bytes>"))?;
    Ok(buf)
}

fn temp_output_path(output: &Path) -> PathBuf {
    let mut os = output.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

fn backup_output_path(output: &Path) -> PathBuf {
    let mut os = output.as_os_str().to_os_string();
    os.push(".bak");
    PathBuf::from(os)
}

fn estimate_output_size(input: &Path, options: &PackOptions) -> Result<u64> {
    let mut options = options.clone();
    let props = load_properties(input, &mut options);
    let files = scan_files(input, &options)?;
    let mut total = 21u64; // boundary + trailing marker/hash
    total += 21; // product boundary header
    total += 1; // properties terminator
    for (k, v) in &props {
        total += k.len() as u64 + 1 + v.len() as u64 + 1;
    }
    for f in &files {
        total += 21; // entry header fixed fields
        total += f.rel.len() as u64 + 1;
        total += f.size;
    }
    total += 21; // final boundary header
    Ok(total)
}

fn pack_dir_to_writer_internal<W: Write>(
    input: &Path,
    writer: W,
    options: &PackOptions,
    output_name: PathBuf,
) -> Result<PackReport> {
    if !input.is_dir() {
        return Err(PboError::InvalidMsg(format!(
            "input is not a directory: {}",
            input.display()
        )));
    }

    let mut options = options.clone();
    let properties = load_properties(input, &mut options);
    let mut files = scan_files(input, &options)?;
    files.sort_by(|a, b| a.rel_lower.cmp(&b.rel_lower).then(a.rel.cmp(&b.rel)));
    let packed = build_packed_files(&files, &options)?;

    let mut hw = HashWriter::new(writer);

    // Batch the entire header into one buffer: HashWriter/SHA1 then sees a
    // single large write instead of thousands of tiny ones.
    let header_cap = 64
        + properties.iter().map(|(k, v)| k.len() + v.len() + 2).sum::<usize>()
        + packed.iter().map(|e| e.header.filename.len() + 21).sum::<usize>();
    let mut header_buf: Vec<u8> = Vec::with_capacity(header_cap);
    let mut prod = EntryHeader::boundary();
    prod.mime_type = *b"sreV";
    prod.write(&mut header_buf)?;
    for (k, v) in &properties {
        write_cstring(&mut header_buf, k)?;
        write_cstring(&mut header_buf, v)?;
    }
    header_buf.push(0);
    for e in &packed {
        e.header.write(&mut header_buf)?;
    }
    EntryHeader::boundary().write(&mut header_buf)?;
    hw.write_all(&header_buf)?;

    let mut original_bytes = 0u64;
    let mut stored_bytes = 0u64;
    let mut compressed_files = 0usize;
    let mut copy_buf = vec![0u8; 1024 * 1024];
    for e in &packed {
        write_stored_data(&mut hw, &e.data, &mut copy_buf)?;
        original_bytes += e.header.original_size as u64;
        stored_bytes += e.header.data_size as u64;
        if e.header.mime_type == *COMPRESSION_MAGIC {
            compressed_files += 1;
        }
    }

    let (mut inner, hash) = hw.finish().map_err(PboError::Io)?;
    inner.write_all(&[0]).map_err(PboError::Io)?;
    inner.write_all(&hash).map_err(PboError::Io)?;
    inner.flush().map_err(PboError::Io)?;

    Ok(PackReport {
        output: output_name,
        files: packed.len(),
        original_bytes,
        stored_bytes,
        compressed_files,
    })
}

fn scan_files(input_dir: &Path, options: &PackOptions) -> Result<Vec<ScannedFile>> {
    let mut out = Vec::new();
    let exclude_names: HashSet<String> = options
        .exclude_names
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let compress_include: Vec<String> = options
        .compress_include
        .iter()
        .map(|s| normalize_filter_pattern(s))
        .filter(|s| !s.is_empty())
        .collect();
    let compress_exclude: Vec<String> = options
        .compress_exclude
        .iter()
        .map(|s| normalize_filter_pattern(s))
        .filter(|s| !s.is_empty())
        .collect();

    for ent in WalkDir::new(input_dir).follow_links(false) {
        let ent = ent.map_err(|e| PboError::InvalidMsg(e.to_string()))?;
        if !ent.file_type().is_file() {
            continue;
        }
        let abs = ent.path().to_path_buf();
        let rel_os = abs
            .strip_prefix(input_dir)
            .map_err(|_| PboError::InvalidMsg("strip_prefix failed".into()))?;
        let rel_path = normalize_rel_path(rel_os);
        if rel_path.is_empty() {
            continue;
        }
        let rel_lower = rel_path.to_ascii_lowercase();
        if !rel_lower.as_bytes().contains(&92) && exclude_names.contains(&rel_lower) {
            continue;
        }
        if !compress_include.is_empty() && !compress_include.iter().any(|p| pattern_matches(p, &rel_lower)) {
            continue;
        }
        if compress_exclude.iter().any(|p| pattern_matches(p, &rel_lower)) {
            continue;
        }

        let meta = ent
            .metadata()
            .map_err(|e| PboError::InvalidMsg(e.to_string()))?;
        let size = meta.len();
        let timestamp = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs().min(u64::from(u32::MAX)) as u32)
            .unwrap_or(0);
        let ext_lower = Path::new(&rel_lower)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();

        out.push(ScannedFile {
            rel: rel_path,
            rel_lower,
            abs,
            size,
            timestamp,
            ext_lower,
        });
    }
    Ok(out)
}

fn normalize_filter_pattern(pattern: &str) -> String {
    pattern.trim().replace('/', "\\").to_ascii_lowercase()
}

fn pattern_matches(pattern: &str, rel_lower: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    if !pattern.contains('*') {
        return rel_lower == pattern
            || (rel_lower.len() > pattern.len() + 1
                && rel_lower.as_bytes()[rel_lower.len() - pattern.len() - 1] == 92
                && rel_lower.ends_with(pattern));
    }

    let mut rest = rel_lower;
    let mut parts = pattern.split('*');
    let Some(first) = parts.next() else {
        return false;
    };

    if !first.is_empty() {
        if !rest.starts_with(first) {
            return false;
        }
        rest = &rest[first.len()..];
    }

    let mut last: Option<&str> = None;
    for part in parts {
        if part.is_empty() {
            last = Some(part);
            continue;
        }
        let Some(pos) = rest.find(part) else {
            return false;
        };
        rest = &rest[pos + part.len()..];
        last = Some(part);
    }

    match last {
        Some(last_part) if !last_part.is_empty() && !pattern.ends_with('*') => {
            rel_lower.ends_with(last_part)
        }
        _ => true,
    }
}

fn normalize_rel_path(rel: &Path) -> String {
    let mut out = String::with_capacity(rel.as_os_str().len());
    for comp in rel.components() {
        if let std::path::Component::Normal(s) = comp {
            let s = s.to_string_lossy();
            if !s.is_empty() {
                if !out.is_empty() {
                    out.push(92u8 as char); // backslash separator
                }
                out.push_str(&s);
            }
        }
    }
    out
}

fn build_packed_files(files: &[ScannedFile], options: &PackOptions) -> Result<Vec<PackedFile>> {
    let no_compress_exts: HashSet<String> = options
        .no_compress_exts
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    // Fast path: with compression disabled every file stays on disk, so
    // skip the rayon pool and per-thread LZSS scratch allocation.
    if !options.compress {
        let mut scratch = LzssScratch::new();
        let mut packed = Vec::with_capacity(files.len());
        for file in files {
            packed.push(build_packed_file(file, options, &no_compress_exts, &mut scratch)?);
        }
        return Ok(packed);
    }

    let packed_res: Vec<Result<PackedFile>> =
        maybe_par_map_init(files, options.threads, LzssScratch::new, |scratch, file| {
            build_packed_file(file, options, &no_compress_exts, scratch)
        });

    let mut packed = Vec::with_capacity(packed_res.len());
    for r in packed_res {
        packed.push(r?);
    }
    Ok(packed)
}

fn maybe_par_map_init<T, R, S, INIT, F>(
    items: &[T],
    threads: Option<usize>,
    init: INIT,
    f: F,
) -> Vec<R>
where
    T: Sync,
    R: Send,
    S: Send,
    INIT: Fn() -> S + Sync + Send,
    F: Fn(&mut S, &T) -> R + Sync + Send,
{
    let run = || items.par_iter().map_init(init, f).collect();
    if let Some(t) = threads {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(t.max(1))
            .build();
        match pool {
            Ok(pool) => pool.install(run),
            Err(_) => run(),
        }
    } else {
        run()
    }
}

fn build_packed_file(
    file: &ScannedFile,
    options: &PackOptions,
    no_compress_exts: &HashSet<String>,
    scratch: &mut LzssScratch,
) -> Result<PackedFile> {
    let original_size_u32 = u32::try_from(file.size).map_err(|_| {
        PboError::InvalidMsg(format!("file too large for PBO entry: {}", file.rel))
    })?;

    let can_compress = options.compress
        && (file.size as usize) >= options.compress_threshold
        && !no_compress_exts.contains(&file.ext_lower);

    if !can_compress {
        return Ok(PackedFile {
            header: EntryHeader {
                filename: file.rel.clone(),
                mime_type: *ZERO_MIME,
                original_size: original_size_u32,
                reserved: 0,
                timestamp: file.timestamp,
                data_size: original_size_u32,
            },
            data: StoredData::OnDisk(file.abs.clone()),
        });
    }

    let data = fs::read(&file.abs)?;
    // Accept compression only when it saves at least min_compress_gain bytes.
    // compress_lzss_bounded_with_scratch aborts when output >= max_output_len, so use
    // original_len - min_compress_gain + 1 as the exclusive upper bound.
    let max_output_len = data
        .len()
        .saturating_sub(options.min_compress_gain)
        .saturating_add(1);
    let compressed = if max_output_len <= 4 {
        false
    } else {
        compress_lzss_bounded_with_scratch(&data, false, max_output_len, scratch)
    };
    let (mime, stored) = if compressed {
        (*COMPRESSION_MAGIC, scratch.take_output())
    } else {
        (*ZERO_MIME, data)
    };

    let data_size_u32 = u32::try_from(stored.len()).map_err(|_| {
        PboError::InvalidMsg(format!("compressed entry too large: {}", file.rel))
    })?;

    Ok(PackedFile {
        header: EntryHeader {
            filename: file.rel.clone(),
            mime_type: mime,
            original_size: original_size_u32,
            reserved: 0,
            timestamp: file.timestamp,
            data_size: data_size_u32,
        },
        data: StoredData::Bytes(stored),
    })
}

fn write_stored_data<W: Write>(out: &mut W, data: &StoredData, buf: &mut [u8]) -> Result<()> {
    match data {
        StoredData::Bytes(bytes) => out.write_all(bytes).map_err(PboError::Io),
        StoredData::OnDisk(path) => {
            let mut f = File::open(path).map_err(PboError::Io)?;
            loop {
                let n = f.read(buf).map_err(PboError::Io)?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n]).map_err(PboError::Io)?;
            }
            Ok(())
        }
    }
}

fn load_properties(input_dir: &Path, options: &mut PackOptions) -> IndexMap<String, String> {
    let mut props = options.properties.clone();

    // $PBOPREFIX$.txt fallback/compat
    let prefix_txt = input_dir.join("$PBOPREFIX$.txt");
    if !props.contains_key("prefix") && prefix_txt.is_file() {
        if let Ok(content) = fs::read_to_string(&prefix_txt) {
            let value = content.trim().to_string();
            if !value.is_empty() {
                props.insert("prefix".to_string(), value);
            }
        }
    }

    // pbo.json
    let pbo_json = input_dir.join("pbo.json");
    if pbo_json.is_file() {
        if let Ok(text) = fs::read_to_string(&pbo_json) {
            parse_pbo_json_headers(&text, &mut props, options);
        }
    }

    if let Some(prefix) = &options.prefix {
        props.insert("prefix".to_string(), prefix.clone());
    }

    props
}

fn parse_pbo_json_headers(
    text: &str,
    props: &mut IndexMap<String, String>,
    options: &mut PackOptions,
) {
    // Accept {"headers":[{"name":"k","value":"v"}]}, {"properties":{"k":"v"}}, or flat keys
    if let Ok(parsed) = serde_json::from_str::<PboJson>(text) {
        if !parsed.headers.is_empty() {
            for h in parsed.headers {
                props.insert(h.name, h.value);
            }
        }
        if let Some(prefix) = parsed.prefix {
            props.insert("prefix".to_string(), prefix);
        }
        if let Some(product) = parsed.product {
            props.insert("product".to_string(), product);
        }
        if let Some(version) = parsed.version {
            props.insert("version".to_string(), version);
        }
        if !parsed.compress.include.is_empty() {
            options.compress_include = parsed.compress.include;
        }
        if !parsed.compress.exclude.is_empty() {
            options.compress_exclude = parsed.compress.exclude;
        }
        return;
    }

    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
        if let Some(obj) = v.get("properties").and_then(|p| p.as_object()) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    props.insert(k.clone(), s.to_string());
                }
            }
        }
        if let Some(obj) = v.as_object() {
            for key in ["prefix", "product", "version"] {
                if let Some(s) = obj.get(key).and_then(|p| p.as_str()) {
                    props.insert(key.to_string(), s.to_string());
                }
            }
            if let Some(compress) = obj.get("compress").and_then(|c| c.as_object()) {
                if let Some(arr) = compress.get("include").and_then(|v| v.as_array()) {
                    let vals: Vec<String> = arr
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect();
                    if !vals.is_empty() {
                        options.compress_include = vals;
                    }
                }
                if let Some(arr) = compress.get("exclude").and_then(|v| v.as_array()) {
                    let vals: Vec<String> = arr
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect();
                    if !vals.is_empty() {
                        options.compress_exclude = vals;
                    }
                }
            }
        }
    }
}

pub fn unpack_pbo<P: AsRef<Path>, Q: AsRef<Path>>(pbo_path: P, out_dir: Q) -> Result<()> {
    crate::pbo::reader::unpack_pbo_simple(pbo_path, out_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pbo::reader::PboReader;
    use std::io::Cursor;

    fn temp_dir(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("pbocraft_test_{}_{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn pack_unpack_roundtrip() {
        let dir = temp_dir("roundtrip");
        let src = dir.join("src");
        let out = dir.join("out");
        let pbo_path = dir.join("test.pbo");
        fs::create_dir_all(src.join("addons")).unwrap();
        fs::write(src.join("addons\\config.cpp"), b"class CfgPatches {};").unwrap();
        fs::write(src.join("addons\\data.txt"), b"hello world\n".repeat(100)).unwrap();
        fs::write(src.join("$PBOPREFIX$.txt"), b"my\\addon").unwrap();

        let report = pack_dir(&src, &pbo_path, &PackOptions::default()).unwrap();
        assert_eq!(report.files, 2);

        let reader = PboReader::from_path(&pbo_path).unwrap();
        assert_eq!(
            reader.properties().get("prefix").map(|s| s.as_str()),
            Some("my\\addon")
        );
        assert!(reader.get_entry("addons\\config.cpp").is_some());
        assert!(reader.get_entry("addons\\data.txt").is_some());

        unpack_pbo(&pbo_path, &out).unwrap();
        assert_eq!(
            fs::read(out.join("addons/config.cpp")).unwrap(),
            b"class CfgPatches {};"
        );
        assert_eq!(
            fs::read(out.join("addons/data.txt")).unwrap(),
            b"hello world\n".repeat(100)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_deterministic_order() {
        let dir = temp_dir("det");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("b.txt"), b"b").unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        let p1 = dir.join("1.pbo");
        let p2 = dir.join("2.pbo");
        pack_dir(&src, &p1, &PackOptions::default()).unwrap();
        pack_dir(&src, &p2, &PackOptions::default()).unwrap();
        let b1 = fs::read(&p1).unwrap();
        let b2 = fs::read(&p2).unwrap();
        assert_eq!(b1, b2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compresses_when_smaller() {
        let dir = temp_dir("compress");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("big.txt"), vec![b'a'; 4096]).unwrap();
        let pbo_path = dir.join("t.pbo");
        let report = pack_dir(&src, &pbo_path, &PackOptions::default()).unwrap();
        assert_eq!(report.compressed_files, 1);
        let r = PboReader::from_path(&pbo_path).unwrap();
        let e = r.get_entry("big.txt").unwrap();
        assert!(e.is_compressed());
        assert_eq!(r.read_entry_bytes(e).unwrap(), vec![b'a'; 4096]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_dir_to_writer_roundtrip() {
        let dir = temp_dir("writer");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("file.txt"), b"payload").unwrap();
        let mut buf = Cursor::new(Vec::new());
        let report = pack_dir_to_writer(&src, &mut buf, &PackOptions::default()).unwrap();
        assert_eq!(report.files, 1);
        let bytes = buf.into_inner();
        let reader = PboReader::from_bytes(bytes).unwrap();
        let e = reader.get_entry("file.txt").unwrap();
        assert_eq!(reader.read_entry_bytes(e).unwrap(), b"payload");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn min_compress_gain_prevents_micro_compression() {
        let dir = temp_dir("min_gain");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        // Repetitive data is compressible, but we set min_compress_gain above actual savings.
        let data = vec![b'a'; 4096];
        fs::write(src.join("big.txt"), &data).unwrap();

        let compressed = crate::lzss::compress_lzss_bounded(&data, false, data.len())
            .expect("should compress");
        let gain = data.len() - compressed.len();
        assert!(gain > 0, "test data must be compressible");

        // Gain threshold above actual savings -> must stay raw.
        let mut opts = PackOptions::default();
        opts.min_compress_gain = gain + 1;
        let pbo_path = dir.join("raw.pbo");
        let report = pack_dir(&src, &pbo_path, &opts).unwrap();
        assert_eq!(report.compressed_files, 0);
        let r = PboReader::from_path(&pbo_path).unwrap();
        let e = r.get_entry("big.txt").unwrap();
        assert!(!e.is_compressed());
        assert_eq!(e.header.data_size as usize, data.len());
        assert_eq!(r.read_entry_bytes(e).unwrap(), data);

        // Gain threshold equal to actual savings -> compression accepted.
        let mut opts2 = PackOptions::default();
        opts2.min_compress_gain = gain;
        let pbo_path2 = dir.join("compressed.pbo");
        let report2 = pack_dir(&src, &pbo_path2, &opts2).unwrap();
        assert_eq!(report2.compressed_files, 1);
        let r2 = PboReader::from_path(&pbo_path2).unwrap();
        let e2 = r2.get_entry("big.txt").unwrap();
        assert!(e2.is_compressed());
        assert_eq!(r2.read_entry_bytes(e2).unwrap(), data);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_compress_overrides_min_compress_gain() {
        let dir = temp_dir("no_compress_override");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("big.txt"), vec![b'a'; 4096]).unwrap();
        let mut opts = PackOptions::default();
        opts.compress = false;
        opts.min_compress_gain = 0;
        let pbo_path = dir.join("t.pbo");
        let report = pack_dir(&src, &pbo_path, &opts).unwrap();
        assert_eq!(report.compressed_files, 0);
        let r = PboReader::from_path(&pbo_path).unwrap();
        let e = r.get_entry("big.txt").unwrap();
        assert!(!e.is_compressed());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_preserves_entry_name_case() {
        let dir = temp_dir("case_preserve");
        let src = dir.join("src");
        fs::create_dir_all(src.join("AddOns")).unwrap();
        fs::write(src.join("AddOns").join("Config.CPP"), b"class CfgPatches {};").unwrap();

        let pbo_path = dir.join("case.pbo");
        let report = pack_dir(&src, &pbo_path, &PackOptions::default()).unwrap();
        assert_eq!(report.files, 1);

        let bytes = fs::read(&pbo_path).unwrap();
        let reader = PboReader::from_bytes(bytes).unwrap();
        let e = reader
            .get_entry("addons\\config.cpp")
            .expect("case-insensitive lookup should find entry");
        assert_eq!(e.filename(), "AddOns\\Config.CPP");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_respects_pbo_json_compress_filters() {
        let dir = temp_dir("filters");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("keep.txt"), b"keep").unwrap();
        fs::write(src.join("skip.bin"), b"skip").unwrap();
        fs::write(src.join("other.bin"), b"other").unwrap();
        fs::write(
            src.join("pbo.json"),
            br#"{
  "compress": {
    "exclude": ["skip.bin"],
    "include": ["*.txt"]
  }
}"#,
        )
        .unwrap();

        let pbo_path = dir.join("filtered.pbo");
        let report = pack_dir(&src, &pbo_path, &PackOptions::default()).unwrap();
        assert_eq!(report.files, 1);

        let reader = PboReader::from_path(&pbo_path).unwrap();
        assert!(reader.get_entry("keep.txt").is_some());
        assert!(reader.get_entry("skip.bin").is_none());
        assert!(reader.get_entry("other.bin").is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}

