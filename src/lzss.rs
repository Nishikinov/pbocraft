use crate::pbo::error::{PboError, Result};
use std::io::{Read, Seek};

const N: usize = 4096;
const F: usize = 18;
const THRESHOLD: usize = 2;
const NIL: i32 = -1;
const HASH_SIZE: usize = 1 << 14; // 16384

#[inline(always)]
fn add_hash(hash: i32, b: u8, signed: bool) -> i32 {
    if signed {
        hash.wrapping_add(b as i8 as i32)
    } else {
        hash.wrapping_add(b as i32)
    }
}

pub fn decompress_lzss<R: Read + Seek>(
    reader: &mut R,
    expected_size: usize,
    use_signed_checksum: bool,
) -> Result<(u64, Vec<u8>)> {
    if expected_size == 0 {
        return Ok((0, Vec::new()));
    }
    let start = reader.stream_position()?;
    let mut input = Vec::new();
    reader.read_to_end(&mut input)?;
    let (consumed, out) = decompress_lzss_slice(&input, expected_size, use_signed_checksum)?;
    reader.seek(std::io::SeekFrom::Start(start + consumed as u64))?;
    Ok((consumed as u64, out))
}

pub fn decompress_lzss_slice(
    input: &[u8],
    expected_size: usize,
    use_signed_checksum: bool,
) -> Result<(usize, Vec<u8>)> {
    if expected_size == 0 {
        return Ok((0, Vec::new()));
    }

    let mut text_buf = [0u8; N + F - 1];
    for b in &mut text_buf[..N - F] {
        *b = 0x20;
    }

    let mut dst = Vec::with_capacity(expected_size);
    let mut in_pos = 0usize;
    let mut out_pos = 0usize;
    let mut remaining = expected_size;
    let mut hash: i32 = 0;
    let mut r: usize = N - F;
    let mut flags: u32 = 0;

    while remaining > 0 {
        flags >>= 1;
        if (flags & 0x100) == 0 {
            if in_pos >= input.len() {
                return Err(PboError::Lzss("unexpected eof"));
            }
            flags = input[in_pos] as u32 | 0xFF00;
            in_pos += 1;
        }

        if (flags & 1) != 0 {
            if in_pos >= input.len() {
                return Err(PboError::Lzss("unexpected eof"));
            }
            let c = input[in_pos];
            in_pos += 1;
            hash = add_hash(hash, c, use_signed_checksum);
            dst.push(c);
            out_pos += 1;
            remaining -= 1;
            text_buf[r] = c;
            r = (r + 1) & (N - 1);
        } else {
            if in_pos + 1 >= input.len() {
                return Err(PboError::Lzss("unexpected eof"));
            }
            let b0 = input[in_pos] as usize;
            let b1 = input[in_pos + 1] as usize;
            in_pos += 2;
            let off = b0 | ((b1 & 0xF0) << 4);
            let count = (b1 & 0x0F) + THRESHOLD + 1;
            if count > remaining {
                return Err(PboError::Lzss("overflow"));
            }
            if off < count {
                let mut src = (r.wrapping_sub(off)) & (N - 1);
                for _ in 0..count {
                    let c = text_buf[src];
                    hash = add_hash(hash, c, use_signed_checksum);
                    dst.push(c);
                    out_pos += 1;
                    remaining -= 1;
                    text_buf[r] = c;
                    r = (r + 1) & (N - 1);
                    src = (src + 1) & (N - 1);
                }
                continue;
            }
            let src0 = (r.wrapping_sub(off)) & (N - 1);
            let mut tmp = [0u8; F];
            for i in 0..count {
                tmp[i] = text_buf[(src0 + i) & (N - 1)];
            }
            if use_signed_checksum {
                let s: i32 = tmp[..count].iter().map(|&c| c as i8 as i32).sum();
                hash = hash.wrapping_add(s);
            } else {
                let s: i32 = tmp[..count].iter().map(|&c| c as i32).sum();
                hash = hash.wrapping_add(s);
            }
            dst.extend_from_slice(&tmp[..count]);
            out_pos += count;
            remaining -= count;
            let first = count.min(N - r);
            text_buf[r..r + first].copy_from_slice(&tmp[..first]);
            if first < count {
                text_buf[..count - first].copy_from_slice(&tmp[first..count]);
            }
            r = (r + count) & (N - 1);
        }
    }

    if in_pos + 4 > input.len() {
        return Err(PboError::Lzss("missing checksum"));
    }
    let expected_hash = i32::from_le_bytes([
        input[in_pos],
        input[in_pos + 1],
        input[in_pos + 2],
        input[in_pos + 3],
    ]);
    in_pos += 4;
    if expected_hash != hash {
        return Err(PboError::Lzss("checksum mismatch"));
    }

    debug_assert_eq!(out_pos, expected_size);
    Ok((in_pos, dst))
}

#[derive(Clone)]
pub struct LzssScratch {
    buf: Vec<u8>,
    head: Vec<i32>,
    prev: Vec<i32>,
    out: Vec<u8>,
    touched: Vec<u16>,
}

impl Default for LzssScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl LzssScratch {
    pub fn new() -> Self {
        let mut buf = vec![0u8; N + F - 1];
        for b in &mut buf[..N - F] {
            *b = 0x20;
        }
        Self {
            buf,
            head: vec![NIL; HASH_SIZE],
            prev: vec![NIL; N],
            out: Vec::new(),
            touched: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.buf.fill(0);
        for b in &mut self.buf[..N - F] {
            *b = 0x20;
        }
        for &h in &self.touched {
            self.head[h as usize] = NIL;
        }
        self.touched.clear();
        // prev does not need full clear: reachable only through head
        self.out.clear();
    }

    pub fn output(&self) -> &[u8] {
        &self.out
    }

    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }
}

pub fn compress_lzss(input: &[u8], use_signed_checksum: bool) -> Vec<u8> {
    compress_lzss_bounded(input, use_signed_checksum, usize::MAX).unwrap_or_default()
}

pub fn compress_lzss_bounded(
    input: &[u8],
    use_signed_checksum: bool,
    max_output_len: usize,
) -> Option<Vec<u8>> {
    let mut scratch = LzssScratch::new();
    if compress_lzss_bounded_with_scratch(input, use_signed_checksum, max_output_len, &mut scratch) {
        Some(scratch.take_output())
    } else {
        None
    }
}

#[inline(always)]
fn ring_at(buf: &[u8], p: usize) -> u8 {
    buf[p & (N - 1)]
}

#[inline(always)]
fn buf_set(buf: &mut [u8], idx: usize, c: u8) {
    let i = idx & (N - 1);
    buf[i] = c;
    if i < F - 1 {
        buf[i + N] = c;
    }
}

#[inline(always)]
fn h3(buf: &[u8], p: usize) -> usize {
    (((ring_at(buf, p) as usize) << 5)
        ^ ((ring_at(buf, p + 1) as usize) << 2)
        ^ (ring_at(buf, p + 2) as usize))
        & (HASH_SIZE - 1)
}

#[inline(always)]
fn insert_hash(head: &mut [i32], prev: &mut [i32], buf: &[u8], r: usize, touched: &mut Vec<u16>) {
    let h = h3(buf, r);
    let rp = r & (N - 1);
    if head[h] == NIL {
        touched.push(h as u16);
    }
    prev[rp] = head[h];
    head[h] = rp as i32;
}

#[inline(always)]
fn match_len(a: &[u8], b: &[u8], max: usize) -> usize {
    let mut k = 0usize;
    while k + 8 <= max {
        let x = u64::from_le_bytes(a[k..k + 8].try_into().unwrap())
            ^ u64::from_le_bytes(b[k..k + 8].try_into().unwrap());
        if x != 0 {
            return k + (x.trailing_zeros() / 8) as usize;
        }
        k += 8;
    }
    while k < max && a[k] == b[k] {
        k += 1;
    }
    k
}

fn find_match(buf: &[u8], head: &[i32], prev: &[i32], r: usize, max_match: usize) -> (usize, usize) {
    if max_match < 3 {
        return (1, 0);
    }
    let mut best_len = 1usize;
    let mut best_off = 0usize;
    let h = h3(buf, r);
    let mut m = head[h];
    let mut chain = 0usize;
    let max_chain = 64usize;

    while m >= 0 && chain < max_chain {
        let mp = m as usize;
        let off = (r.wrapping_sub(mp)) & (N - 1);
        // Reject offsets pointing into the current/stale lookahead window [r, r+F).
        // Only ring history outside that window is valid as a match source.
        if off != 0 && off <= N - F {
            let k = match_len(&buf[mp..mp + max_match], &buf[r..r + max_match], max_match);
            if k > best_len {
                best_len = k;
                best_off = off;
                if best_len >= max_match {
                    break;
                }
                if best_len >= 12 && chain >= 4 {
                    break;
                }
                if best_len >= 6 && chain >= 16 {
                    break;
                }
            }
        }
        m = prev[mp];
        chain += 1;
    }
    (best_len, best_off)
}

pub fn compress_lzss_bounded_with_scratch(
    input: &[u8],
    use_signed_checksum: bool,
    max_output_len: usize,
    scratch: &mut LzssScratch,
) -> bool {
    scratch.reset();

    if input.is_empty() {
        return true;
    }
    if max_output_len <= 4 {
        return false;
    }

    let mut hash: i32 = 0;

    let len = input.len();
    let buf = &mut scratch.buf;
    let head = &mut scratch.head;
    let prev = &mut scratch.prev;
    let out = &mut scratch.out;
    let touched = &mut scratch.touched;
    let want_cap = len.min(max_output_len);
    if want_cap > out.capacity() {
        out.reserve(want_cap - out.capacity());
    }
    let mut r = N - F;

    let preload = len.min(F);
    for i in 0..preload {
        hash = add_hash(hash, input[i], use_signed_checksum);
        buf_set(buf, r + i, input[i]);
    }
    let mut pos = preload;
    let mut lookahead = preload;

    let mut code_buf = [0u8; 1 + 2 * 8];
    code_buf[0] = 0;
    let mut code_len = 1usize;
    let mut mask_bit: u8 = 1;

    let mut pending: Option<(usize, usize)> = None; // (len, off) for current r

    while lookahead > 0 {
        let max_match = lookahead.min(F);
        let (mut best_len, mut best_off) = if let Some(p) = pending.take() {
            p
        } else {
            find_match(buf, head, prev, r, max_match)
        };

        // Lazy matching: if we have a short match, see if next position gives better.
        if (THRESHOLD + 1..=4).contains(&best_len) && best_len < max_match && lookahead > 1 {
            let h_cur = h3(buf, r);
            let old_head = head[h_cur];
            if old_head == NIL {
                touched.push(h_cur as u16);
            }
            let rp = r & (N - 1);
            prev[rp] = old_head;
            head[h_cur] = rp as i32;

            let r1 = (r + 1) & (N - 1);
            let max_match1 = (lookahead - 1).min(F);
            let (len2, off2) = find_match(buf, head, prev, r1, max_match1);
            if len2 > best_len {
                // Emit literal at r; keep r inserted; use len2/off2 at r1.
                pending = Some((len2, off2));
                best_len = 1;
                best_off = 0;
            } else {
                // Revert speculative insertion.
                head[h_cur] = old_head;
                // prev[rp] becomes stale but harmless (reachable only through head[h_cur]).
            }
        }

        let token_len;
        if best_len <= THRESHOLD {
            token_len = 1;
            code_buf[0] |= mask_bit;
            code_buf[code_len] = ring_at(buf, r);
            code_len += 1;
        } else {
            token_len = best_len;
            let off = best_off;
            let len_enc = best_len - THRESHOLD - 1;
            code_buf[code_len] = (off & 0xFF) as u8;
            code_buf[code_len + 1] = (((off >> 4) & 0xF0) | (len_enc & 0x0F)) as u8;
            code_len += 2;
        }

        mask_bit <<= 1;
        if mask_bit == 0 {
            if out.len() + code_len + 4 >= max_output_len {
                return false;
            }
            out.extend_from_slice(&code_buf[..code_len]);
            code_buf[0] = 0;
            code_len = 1;
            mask_bit = 1;
        }

        for _ in 0..token_len {
            if lookahead >= 3 {
                insert_hash(head, prev, buf, r, touched);
            }
            let old_r = r;
            r = (r + 1) & (N - 1);
            lookahead -= 1;
            if pos < len {
                let c = input[pos];
                pos += 1;
                hash = add_hash(hash, c, use_signed_checksum);
                buf_set(buf, old_r + F, c);
                lookahead += 1;
            }
        }
    }

    if code_len > 1 {
        if out.len() + code_len + 4 >= max_output_len {
            return false;
        }
        out.extend_from_slice(&code_buf[..code_len]);
    }
    if out.len() + 4 >= max_output_len {
        return false;
    }
    out.extend_from_slice(&hash.to_le_bytes());
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn roundtrip() {
        let data: Vec<u8> = (0..10000).map(|i| (i * 7 % 251) as u8).collect();
        for signed in [false, true] {
            let c = compress_lzss(&data, signed);
            let (_sz, d) = decompress_lzss(&mut Cursor::new(&c), data.len(), signed).unwrap();
            assert_eq!(d, data);
            let (_sz2, d2) = decompress_lzss_slice(&c, data.len(), signed).unwrap();
            assert_eq!(d2, data);
        }
    }

    #[test]
    fn roundtrip_text() {
        let data = b"hello hello hello hello world world world".to_vec();
        let c = compress_lzss(&data, false);
        let (_, d) = decompress_lzss(&mut Cursor::new(&c), data.len(), false).unwrap();
        assert_eq!(d, data);
    }

    #[test]
    fn bounded_aborts_when_not_smaller() {
        let data: Vec<u8> = (0..4096).map(|i| ((i * 31 + 17) % 251) as u8).collect();
        let bounded = compress_lzss_bounded(&data, false, data.len());
        if let Some(c) = bounded {
            assert!(c.len() < data.len());
            let (_, d) = decompress_lzss(&mut Cursor::new(&c), data.len(), false).unwrap();
            assert_eq!(d, data);
        }
    }

    #[test]
    fn lazy_roundtrip_various() {
        let mut cases: Vec<Vec<u8>> = vec![
            vec![],
            vec![0],
            vec![1, 2, 3],
            b"abcabcabcabcabcabcabcabc".to_vec(),
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_vec(),
            (0u8..255).collect(),
        ];
        let mut s = Vec::new();
        for i in 0..2000u32 {
            s.extend_from_slice(format!("k{}=v{};", i % 17, i % 31).as_bytes());
        }
        cases.push(s);
        let mut bin = Vec::new();
        for i in 0..8192usize {
            bin.push(((i * 13 + 7) % 256) as u8);
            if i % 37 == 0 { bin.extend_from_slice(b"ABCDABCD"); }
        }
        cases.push(bin);

        for data in cases {
            for signed in [false, true] {
                let c = compress_lzss(&data, signed);
                let (c1, d1) = decompress_lzss(&mut Cursor::new(&c), data.len(), signed).unwrap();
                assert_eq!(d1, data);
                let (c2, d2) = decompress_lzss_slice(&c, data.len(), signed).unwrap();
                assert_eq!(d2, data);
                assert_eq!(c1 as usize, c2);
            }
        }
    }

    #[test]
    fn lazy_deterministic() {
        let data: Vec<u8> = (0..4096).map(|i| ((i * 7 + 3) % 251) as u8).collect();
        let a = compress_lzss(&data, false);
        let b = compress_lzss(&data, false);
        assert_eq!(a, b);
        let mut s1 = LzssScratch::new();
        let mut s2 = LzssScratch::new();
        assert!(compress_lzss_bounded_with_scratch(&data, false, usize::MAX, &mut s1));
        assert!(compress_lzss_bounded_with_scratch(&data, false, usize::MAX, &mut s2));
        assert_eq!(s1.output(), s2.output());
    }

    #[test]
    fn roundtrip_wraparound_lookahead_zone() {
        // Regression: a hash hit may point at a ring slot inside the stale
        // lookahead window (offset > N-F). Emitting such a match copies bytes
        // that no longer correspond to original input, producing a stream that
        // fails checksum validation on decompress. Reproduced by
        // sounds_f_contact.pbo config.bin (1,531,895 bytes).
        for signed in [false, true] {
            // Deterministic pattern that wraps the 4096-byte ring many times and
            // creates repeated 3-byte prefixes near the wrap boundary.
            let mut data = Vec::with_capacity(20000);
            for i in 0usize..20000 {
                let v = ((i.wrapping_mul(131)) ^ (i / 257) ^ (i.wrapping_mul(i + 3) >> 5)) & 0xFF;
                data.push(v as u8);
                // Inject periodic repeats to create hash collisions across wrap.
                if i % 4093 < 24 {
                    data[i] = b"ABCDEFGHIJKLMNOPQRSTUVWX"[i % 24];
                }
            }
            let c = compress_lzss(&data, signed);
            let (_consumed, d) = decompress_lzss_slice(&c, data.len(), signed)
                .unwrap_or_else(|e| panic!("decompress failed for signed={signed}: {e:?}"));
            assert_eq!(d, data, "roundtrip mismatch for signed={signed}");
        }
    }
}

// marker-test
