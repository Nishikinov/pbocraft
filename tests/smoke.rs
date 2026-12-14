use pbocraft::pbo::reader::PboReader;
use pbocraft::pbo::writer::{pack_dir_to_bytes, PackOptions};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut p = std::env::temp_dir();
    p.push(format!(
        "pbocraft_smoke_{}_{}_{}_{}",
        name,
        std::process::id(),
        nanos,
        n
    ));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn normalize(name: &str) -> String {
    name.replace('/', "\\").to_ascii_lowercase()
}

fn make_sample_dir() -> PathBuf {
    let dir = temp_dir("sample");
    fs::create_dir_all(dir.join("AddOns")).unwrap();
    write_file(
        &dir.join("AddOns").join("Config.CPP"),
        b"class CfgPatches { class MyAddon {}; };",
    );
    write_file(&dir.join("mission.sqm"), b"version=53;\nclass Mission {};\n");
    write_file(&dir.join("notes.txt"), b"pbocraft smoke\n");
    dir
}

fn pack_sample() -> (PathBuf, Vec<u8>) {
    let dir = make_sample_dir();
    let bytes = pack_dir_to_bytes(&dir, &PackOptions::default()).expect("pack_dir_to_bytes");
    (dir, bytes)
}

fn assert_sample_entries(bytes: &[u8]) {
    let reader = PboReader::from_bytes(bytes.to_vec()).expect("valid pbo must parse");
    let cfg = reader
        .get_entry("AddOns\\Config.CPP")
        .or_else(|| reader.get_entry("addons\\config.cpp"))
        .expect("config entry present");
    assert_eq!(normalize(cfg.filename()), "addons\\config.cpp");
    let cfg_bytes = reader.read_entry_bytes(cfg).expect("read config");
    assert_eq!(cfg_bytes, b"class CfgPatches { class MyAddon {}; };");

    let mission = reader.get_entry("mission.sqm").expect("mission entry present");
    assert_eq!(
        reader.read_entry_bytes(mission).expect("read mission"),
        b"version=53;\nclass Mission {};\n"
    );

    let notes = reader.get_entry("notes.txt").expect("notes entry present");
    assert_eq!(
        reader.read_entry_bytes(notes).expect("read notes"),
        b"pbocraft smoke\n"
    );
}

#[test]
fn pack_roundtrip_public_api() {
    let (dir, bytes) = pack_sample();
    assert_sample_entries(&bytes);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_truncated_pbo() {
    let (dir, bytes) = pack_sample();
    assert!(bytes.len() > 8);
    let truncated = bytes[..bytes.len() - 5].to_vec();
    let err = PboReader::from_bytes(truncated).err();
    assert!(err.is_some(), "truncated PBO must fail");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_sha1_bit_flip() {
    let (dir, mut bytes) = pack_sample();
    assert!(bytes.len() > 21);
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    let err = PboReader::from_bytes(bytes).err();
    assert!(err.is_some(), "PBO with flipped SHA1 bit must fail");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_trailing_garbage_after_end() {
    let (dir, mut bytes) = pack_sample();
    bytes.extend_from_slice(b"EXTRA_MUTABLE_GARBAGE");
    let err = PboReader::from_bytes(bytes).err();
    assert!(err.is_some(), "PBO with trailing garbage must fail");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_corrupted_compressed_entry() {
    let dir = temp_dir("compressed");
    write_file(&dir.join("big.txt"), &vec![b'A'; 8192]);

    let mut opts = PackOptions::default();
    opts.compress = true;
    opts.compress_threshold = 0;
    opts.min_compress_gain = 0;
    let mut bytes = pack_dir_to_bytes(&dir, &opts).expect("pack compressed sample");

    let reader = PboReader::from_bytes(bytes.clone()).expect("baseline compressed pbo parses");
    let entry = reader
        .entries()
        .iter()
        .find(|e| e.is_compressed())
        .cloned()
        .expect("expected at least one compressed entry");

    let start = entry.data_offset as usize;
    let end = start + entry.header.data_size as usize;
    assert!(end <= bytes.len(), "compressed data range inside file");
    // Corrupt compressed payload bytes while preserving container/layout.
    for b in &mut bytes[start..end] {
        *b ^= 0xFF;
    }

    let parsed = PboReader::from_bytes(bytes.clone());
    match parsed {
        Err(_) => {
            // strict parser rejects corrupted compressed container
        }
        Ok(reader2) => {
            let e2 = reader2
                .get_entry(entry.filename())
                .expect("entry still listed");
            let read = reader2.read_entry_bytes(e2);
            assert!(
                read.is_err(),
                "corrupted compressed entry must fail on parse or read"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}
