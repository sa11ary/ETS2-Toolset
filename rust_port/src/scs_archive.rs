//! Minimal, read-only SCS HashFS v2 archive reader.
//!
//! Ported from `src/scs_archive.py`.  The game keeps its truck definitions in
//! `.scs` archives: since 1.50 these are HashFS v2 containers with a
//! CityHash64 index and zlib-compressed payloads.  Only path resolution and
//! small-file reads are implemented here.  Nothing in this module ever opens
//! an archive for writing.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MASK64: u64 = u64::MAX;
const K0: u64 = 0xC3A5_C85C_97CB_3127;
const K1: u64 = 0xB492_B66F_BE98_F273;
const K2: u64 = 0x9AE1_6A3B_2F90_404F;
const K3: u64 = 0xC949_D7C7_509E_6557;
const K_MUL: u64 = 0x9DDF_EA08_EB38_2D69;

const MAX_INDEX_BYTES: u64 = 256 * 1024 * 1024;
const HEADER_SIZE: u64 = 0x34;

const DEFAULT_ROOTS: &[&str] = &[
    "",
    "asset",
    "automat",
    "contentbrowser",
    "custom",
    "def",
    "dlc",
    "effect",
    "font",
    "locale",
    "map",
    "material",
    "matrix",
    "model",
    "model2",
    "offline_radio",
    "prefab",
    "prefab2",
    "preview_config",
    "replay",
    "road_template",
    "sound",
    "system",
    "truck",
    "ui",
    "umatlib",
    "unit",
    "vehicle",
    "video",
    "world",
    "sky",
    "autoexec.cfg",
    "autoexec_ds.cfg",
    "manifest.sii",
    "version.txt",
    "mod_workshop_package.sii",
    "mod_description.txt",
    "mod_icon.jpg",
    "locale.sii",
];

const KNOWN_FILES: &[&str] = &[
    "def/online_data.sii",
    "def/mod_manager_data.sii",
    "def/online_economy_data.sii",
];

/// One resolved archive entry.  `offset` is the raw (on-disk) byte offset and
/// `size` is the uncompressed size, matching Python's `entry["size"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub path: String,
    pub offset: u64,
    pub size: u64,
}

// ── CityHash64 (the 2011 city.cc variant used by SCS) ───────────────────────

fn fetch64(data: &[u8], pos: usize) -> u64 {
    let mut value = 0_u64;
    for index in 0..8 {
        if let Some(byte) = data.get(pos + index) {
            value |= (*byte as u64) << (8 * index);
        }
    }
    value
}

fn fetch32(data: &[u8], pos: usize) -> u32 {
    let mut value = 0_u32;
    for index in 0..4 {
        if let Some(byte) = data.get(pos + index) {
            value |= (*byte as u32) << (8 * index);
        }
    }
    value
}

fn rotate(value: u64, shift: u32) -> u64 {
    if shift == 0 {
        value & MASK64
    } else {
        value.rotate_right(shift)
    }
}

fn shift_mix(value: u64) -> u64 {
    value ^ (value >> 47)
}

fn hash128to64(low: u64, high: u64) -> u64 {
    let mut a = (low ^ high).wrapping_mul(K_MUL);
    a ^= a >> 47;
    let mut b = (high ^ a).wrapping_mul(K_MUL);
    b ^= b >> 47;
    b.wrapping_mul(K_MUL)
}

fn hash_len0to16(data: &[u8]) -> u64 {
    let length = data.len();
    if length > 8 {
        let a = fetch64(data, 0);
        let b = fetch64(data, length - 8);
        return hash128to64(a, rotate(b.wrapping_add(length as u64), length as u32)) ^ b;
    }
    if length >= 4 {
        let a = fetch32(data, 0) as u64;
        return hash128to64(
            (length as u64).wrapping_add(a << 3),
            fetch32(data, length - 4) as u64,
        );
    }
    if length > 0 {
        let a = data[0] as u64;
        let b = data[length >> 1] as u64;
        let c = data[length - 1] as u64;
        let y = a.wrapping_add(b << 8);
        let z = (length as u64).wrapping_add(c << 2);
        return shift_mix(y.wrapping_mul(K2) ^ z.wrapping_mul(K3)).wrapping_mul(K2);
    }
    K2
}

fn hash_len17to32(data: &[u8]) -> u64 {
    let length = data.len();
    let a = fetch64(data, 0).wrapping_mul(K1);
    let b = fetch64(data, 8);
    let c = fetch64(data, length - 8).wrapping_mul(K2);
    let d = fetch64(data, length - 16).wrapping_mul(K0);
    let low = rotate(a.wrapping_sub(b), 43)
        .wrapping_add(rotate(c, 30))
        .wrapping_add(d);
    let high = a
        .wrapping_add(rotate(b ^ K3, 20))
        .wrapping_sub(c)
        .wrapping_add(length as u64);
    hash128to64(low, high)
}

fn weak_hash_raw(w: u64, x: u64, y: u64, z: u64, a: u64, b: u64) -> (u64, u64) {
    let a1 = a.wrapping_add(w);
    let b1 = rotate(b.wrapping_add(a1).wrapping_add(z), 21);
    let c = a1;
    let a2 = a1.wrapping_add(x).wrapping_add(y);
    let b2 = b1.wrapping_add(rotate(a2, 44));
    (a2.wrapping_add(z), b2.wrapping_add(c))
}

fn weak_hash(data: &[u8], off: usize, a: u64, b: u64) -> (u64, u64) {
    weak_hash_raw(
        fetch64(data, off),
        fetch64(data, off + 8),
        fetch64(data, off + 16),
        fetch64(data, off + 24),
        a,
        b,
    )
}

fn hash_len33to64(data: &[u8]) -> u64 {
    let length = data.len();
    let z = fetch64(data, 24);
    let a = fetch64(data, 0).wrapping_add(
        (length as u64)
            .wrapping_add(fetch64(data, length - 16))
            .wrapping_mul(K0),
    );
    let b = rotate(a.wrapping_add(z), 52);
    let c = rotate(a, 37);
    let a = a.wrapping_add(fetch64(data, 8));
    let c = c.wrapping_add(rotate(a, 7));
    let a = a.wrapping_add(fetch64(data, 16));
    let vf = a.wrapping_add(z);
    let vs = b.wrapping_add(rotate(a, 31)).wrapping_add(c);

    let a = fetch64(data, 16).wrapping_add(fetch64(data, length - 32));
    let z = fetch64(data, length - 8);
    let b = rotate(a.wrapping_add(z), 52);
    let c = rotate(a, 37);
    let a = a.wrapping_add(fetch64(data, length - 24));
    let c = c.wrapping_add(rotate(a, 7));
    let a = a.wrapping_add(fetch64(data, length - 16));
    let wf = a.wrapping_add(z);
    let ws = b.wrapping_add(rotate(a, 31)).wrapping_add(c);

    let r = shift_mix(
        vf.wrapping_add(ws)
            .wrapping_mul(K2)
            .wrapping_add(wf.wrapping_add(vs).wrapping_mul(K0)),
    );
    shift_mix(r.wrapping_mul(K0).wrapping_add(vs)).wrapping_mul(K2)
}

/// The CityHash64 variant used by SCS HashFS archives.
pub fn cityhash64(data: &[u8]) -> u64 {
    let length = data.len();
    if length <= 32 {
        return if length <= 16 {
            hash_len0to16(data)
        } else {
            hash_len17to32(data)
        };
    }
    if length <= 64 {
        return hash_len33to64(data);
    }

    let mut off = 0_usize;
    let mut x = fetch64(data, length - 40);
    let mut y = fetch64(data, length - 16).wrapping_add(fetch64(data, length - 56));
    let mut z = hash128to64(
        fetch64(data, length - 48).wrapping_add(length as u64),
        fetch64(data, length - 24),
    );
    let mut v = weak_hash(data, length - 64, length as u64, z);
    let mut w = weak_hash(data, length - 32, y.wrapping_add(K1), x);
    x = x.wrapping_mul(K1).wrapping_add(fetch64(data, 0));

    let mut remaining = (length - 1) & !63;
    loop {
        x = rotate(
            x.wrapping_add(y)
                .wrapping_add(v.0)
                .wrapping_add(fetch64(data, off + 8)),
            37,
        )
        .wrapping_mul(K1);
        y = rotate(
            y.wrapping_add(v.1).wrapping_add(fetch64(data, off + 48)),
            42,
        )
        .wrapping_mul(K1);
        x ^= w.1;
        y = y.wrapping_add(v.0).wrapping_add(fetch64(data, off + 40));
        z = rotate(z.wrapping_add(w.0), 33).wrapping_mul(K1);
        v = weak_hash(data, off, v.1.wrapping_mul(K1), x.wrapping_add(w.0));
        w = weak_hash(
            data,
            off + 32,
            z.wrapping_add(w.1),
            y.wrapping_add(fetch64(data, off + 16)),
        );
        std::mem::swap(&mut z, &mut x);
        off += 64;
        remaining -= 64;
        if remaining == 0 {
            break;
        }
    }

    hash128to64(
        hash128to64(v.0, w.0)
            .wrapping_add(shift_mix(y).wrapping_mul(K1))
            .wrapping_add(z),
        hash128to64(v.1, w.1).wrapping_add(x),
    )
}

// ── zlib helpers ────────────────────────────────────────────────────────────
// The game index is a standard zlib stream. Use the same RFC 1950 decoder as
// Python's `zlib.decompress`; the hand-written inflater could not decode the
// dynamic Huffman blocks shipped in the real .scs archives.
#[cfg(test)]
fn adler32(data: &[u8]) -> u32 {
    let mut a = 1_u32;
    let mut b = 0_u32;
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            a += byte as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

/// Inflate one zlib stream (RFC 1950), matching `zlib.decompress`.
fn inflate_zlib(raw: &[u8]) -> Result<Vec<u8>, String> {
    if raw.len() < 2 {
        return Err("cannot inflate archive index: missing zlib header".into());
    }
    let mut output = Vec::new();
    flate2::read::ZlibDecoder::new(raw)
        .read_to_end(&mut output)
        .map_err(|error| format!("cannot inflate archive index: {error}"))?;
    if output.len() > MAX_INDEX_BYTES as usize {
        return Err("deflate: inflated data too large".into());
    }
    Ok(output)
}

fn inflate_checked(raw: &[u8], expected: Option<u64>) -> Result<Vec<u8>, String> {
    let data = inflate_zlib(raw)?;
    if let Some(expected) = expected {
        if data.len() as u64 != expected {
            return Err("archive index has an unexpected size".into());
        }
    }
    Ok(data)
}

// ── HashFS v2 layout ────────────────────────────────────────────────────────

#[derive(Debug)]
struct Header {
    entry_count: u32,
    entry_size: u64,
    meta_words: u32,
    meta_size: u64,
    entry_offset: u64,
    meta_offset: u64,
}

fn u16_at(data: &[u8], offset: usize) -> Result<u16, String> {
    let bytes = data
        .get(offset..offset + 2)
        .ok_or_else(|| format!("short read at {:#x}", offset))?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(data: &[u8], offset: usize) -> Result<u32, String> {
    let bytes = data
        .get(offset..offset + 4)
        .ok_or_else(|| format!("short read at {:#x}", offset))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn u64_at(data: &[u8], offset: usize) -> Result<u64, String> {
    let bytes = data
        .get(offset..offset + 8)
        .ok_or_else(|| format!("short read at {:#x}", offset))?;
    Ok(u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

fn read_at(file: &mut File, offset: u64, size: u64) -> Result<Vec<u8>, String> {
    if size > MAX_INDEX_BYTES {
        return Err(format!("short read at {:#x}", offset));
    }
    let length = usize::try_from(size).map_err(|_| format!("short read at {:#x}", offset))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|exc| format!("cannot seek to {:#x}: {}", offset, exc))?;
    let mut buffer = vec![0_u8; length];
    file.read_exact(&mut buffer)
        .map_err(|_| format!("short read at {:#x}", offset))?;
    Ok(buffer)
}

fn parse_header(head: &[u8]) -> Result<Header, String> {
    if head.len() < HEADER_SIZE as usize {
        return Err("short read at 0x0".into());
    }
    if &head[0..4] != b"SCS#" {
        return Err("not an SCS archive".into());
    }
    if u16_at(head, 4)? != 2 {
        return Err("unsupported SCS archive version".into());
    }
    if u16_at(head, 6)? != 0 {
        return Err("unsupported SCS hash salt".into());
    }
    if &head[8..12] != b"CITY" {
        return Err("unsupported SCS hash method".into());
    }
    Ok(Header {
        entry_count: u32_at(head, 0x0C)?,
        entry_size: u32_at(head, 0x10)? as u64,
        meta_words: u32_at(head, 0x14)?,
        meta_size: u32_at(head, 0x18)? as u64,
        entry_offset: u64_at(head, 0x1C)?,
        meta_offset: u64_at(head, 0x24)?,
    })
}

#[derive(Debug, Clone, Copy)]
struct RawEntry {
    is_dir: bool,
    offset: u64,
    zsize: u64,
    size: u64,
    compression: u8,
}

fn load_entries(file: &mut File, header: &Header) -> Result<HashMap<u64, RawEntry>, String> {
    let raw1 = read_at(file, header.entry_offset, header.entry_size)?;
    let index1 = inflate_checked(&raw1, Some(header.entry_count as u64 * 0x10))?;
    let raw2 = read_at(file, header.meta_offset, header.meta_size)?;
    let index2 = inflate_checked(&raw2, Some(header.meta_words as u64 * 4))?;

    let mut entries = HashMap::new();
    for index in 0..header.entry_count as usize {
        let at = index
            .checked_mul(0x10)
            .ok_or_else(|| "archive index is too large".to_string())?;
        let hash = u64_at(&index1, at)?;
        let meta_index = u32_at(&index1, at + 8)? as u64;
        let part_count = u16_at(&index1, at + 12)? as u64;
        let flags1 = u16_at(&index1, at + 14)?;

        let mut data_header: Option<Vec<u8>> = None;
        for part in 0..part_count {
            let pos = (meta_index + part)
                .checked_mul(4)
                .ok_or_else(|| "archive metadata index overflow".to_string())?;
            if pos + 4 > index2.len() as u64 {
                break;
            }
            let pos = pos as usize;
            let off_low = u16_at(&index2, pos)? as u64;
            let off_high = index2[pos + 2] as u64;
            let kind = index2[pos + 3];
            let header_size = if kind & 0x80 != 0 {
                16_u64
            } else if kind == 1 {
                8_u64
            } else if kind == 2 {
                4_u64
            } else {
                0_u64
            };
            let start = (off_low | (off_high << 16))
                .checked_mul(4)
                .ok_or_else(|| "archive metadata offset overflow".to_string())?;
            if kind & 0x80 != 0
                && header_size != 0
                && start
                    .checked_add(16)
                    .map(|end| end <= index2.len() as u64)
                    .unwrap_or(false)
            {
                data_header = Some(index2[start as usize..(start + 16) as usize].to_vec());
            }
        }

        let (offset, zsize, size, compression) = match data_header {
            Some(header_bytes) => {
                let zsize = u16_at(&header_bytes, 0)? as u64 | ((header_bytes[2] as u64) << 16);
                let compression = header_bytes[3] & 0xF0;
                let size = u16_at(&header_bytes, 4)? as u64 | ((header_bytes[6] as u64) << 16);
                let block = u32_at(&header_bytes, 12)? as u64;
                (block * 0x10, zsize, size, compression)
            }
            None => (0, 0, 0, 0),
        };

        entries.insert(
            hash,
            RawEntry {
                is_dir: flags1 & 1 != 0,
                offset,
                zsize,
                size,
                compression,
            },
        );
    }
    Ok(entries)
}

fn read_raw(file: &mut File, entry: &RawEntry) -> Result<Vec<u8>, String> {
    if entry.zsize == 0 {
        return Ok(Vec::new());
    }
    let raw = read_at(file, entry.offset, entry.zsize)?;
    let data = match entry.compression {
        0x00 => raw,
        0x10 => inflate_checked(&raw, Some(entry.size))?,
        other => {
            return Err(format!("unsupported compression {:#x} in archive", other));
        }
    };
    if entry.size != 0 && data.len() as u64 != entry.size {
        return Err("archive entry size mismatch".into());
    }
    Ok(data)
}

fn parse_listing(data: &[u8]) -> Result<(Vec<String>, Vec<String>), String> {
    if data.len() < 4 {
        return Err("bad directory listing".into());
    }
    let count = u32_at(data, 0)? as usize;
    if 4 + count > data.len() {
        return Err("bad directory listing".into());
    }
    let sizes = &data[4..4 + count];
    let mut pos = 4 + count;
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for &size in sizes {
        let end = pos
            .checked_add(size as usize)
            .ok_or_else(|| "bad directory listing".to_string())?;
        if end > data.len() {
            return Err("bad directory listing".into());
        }
        let name = String::from_utf8_lossy(&data[pos..end]).into_owned();
        pos = end;
        if let Some(rest) = name.strip_prefix('/') {
            dirs.push(rest.to_string());
        } else {
            files.push(name);
        }
    }
    Ok((dirs, files))
}

fn build_paths(
    entries: &HashMap<u64, RawEntry>,
    file: &mut File,
    stem: &str,
) -> Result<Vec<String>, String> {
    let mut roots: Vec<String> = DEFAULT_ROOTS
        .iter()
        .map(|value| (*value).to_string())
        .collect();
    let variant = stem.rsplit_once('_').map(|(_, tail)| tail).unwrap_or(stem);
    for candidate in [stem, variant] {
        if !candidate.is_empty() && !roots.iter().any(|root| root == candidate) {
            roots.push(candidate.to_string());
        }
    }

    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = Vec::new();
    for path in roots {
        let hash = cityhash64(path.as_bytes());
        if entries
            .get(&hash)
            .map(|entry| entry.is_dir)
            .unwrap_or(false)
            && !visited.contains(&path)
        {
            visited.insert(path.clone());
            queue.push(path);
        }
    }

    let mut found: Vec<String> = Vec::new();
    let mut index = 0_usize;
    while index < queue.len() {
        let path = queue[index].clone();
        index += 1;
        let hash = cityhash64(path.as_bytes());
        let entry = match entries.get(&hash) {
            Some(entry) => *entry,
            None => continue,
        };
        let data = match read_raw(file, &entry) {
            Ok(data) => data,
            Err(_) => continue,
        };
        let (dirs, files) = match parse_listing(&data) {
            Ok(listing) => listing,
            Err(_) => continue,
        };
        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("{}/", path)
        };
        for name in dirs {
            let child = format!("{}{}", prefix, name);
            let child_hash = cityhash64(child.as_bytes());
            if entries
                .get(&child_hash)
                .map(|entry| entry.is_dir)
                .unwrap_or(false)
                && visited.insert(child.clone())
            {
                queue.push(child);
            }
        }
        for name in files {
            found.push(format!("{}{}", prefix, name));
        }
    }

    for known in KNOWN_FILES {
        let hash = cityhash64(known.as_bytes());
        if entries.contains_key(&hash) && !found.iter().any(|path| path == known) {
            found.push((*known).to_string());
        }
    }
    Ok(found)
}

fn open_index(path: &Path) -> Result<(File, HashMap<u64, RawEntry>), String> {
    let mut file =
        File::open(path).map_err(|exc| format!("cannot open {}: {}", path.display(), exc))?;
    let head = read_at(&mut file, 0, HEADER_SIZE)?;
    let header = parse_header(&head)?;
    let entries = load_entries(&mut file, &header)?;
    Ok((file, entries))
}

/// Resolve every discoverable path in a HashFS v2 archive.
///
/// The index stores only hashes, so names are recovered by walking the
/// archive's own directory listings, exactly like `ScsArchive.paths` in the
/// Python source.
pub fn list_entries(path: &Path) -> Result<Vec<ArchiveEntry>, String> {
    let (mut file, entries) = open_index(path)?;
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    let mut found = build_paths(&entries, &mut file, stem)?;
    found.sort();
    found.dedup();

    let mut result = Vec::with_capacity(found.len());
    for entry_path in found {
        let hash = cityhash64(entry_path.trim_start_matches('/').as_bytes());
        if let Some(raw) = entries.get(&hash) {
            result.push(ArchiveEntry {
                path: entry_path,
                offset: raw.offset,
                size: raw.size,
            });
        }
    }
    Ok(result)
}

/// Read one entry by hash, using a path resolved through [`list_entries`].
/// Compression other than stored/zlib is rejected; archives are never written.
pub fn read_entry(path: &Path, entry: &ArchiveEntry) -> Result<Vec<u8>, String> {
    let (mut file, entries) = open_index(path)?;
    let hash = cityhash64(entry.path.trim_start_matches('/').as_bytes());
    let raw = entries
        .get(&hash)
        .ok_or_else(|| format!("archive entry {} not found", entry.path))?;
    if raw.offset != entry.offset || raw.size != entry.size {
        return Err(format!(
            "archive entry {} does not match this archive",
            entry.path
        ));
    }
    read_raw(&mut file, raw)
}

/// A reusable read-only handle for one archive.
///
/// The HashFS index is expensive to decompress (and large for base game
/// archives).  Reading thousands of definition files through [`read_entry`]
/// would rebuild that index for every single file, so catalog construction
/// opens one `ArchiveReader` per archive and reuses it for all its entries.
pub struct ArchiveReader {
    file: File,
    entries: HashMap<u64, RawEntry>,
}

impl ArchiveReader {
    /// Open an archive and decompress its index once.
    pub fn open(path: &Path) -> Result<Self, String> {
        let (file, entries) = open_index(path)?;
        Ok(Self { file, entries })
    }

    /// Resolve every discoverable path in this archive, like [`list_entries`].
    pub fn paths(&mut self, stem: &str) -> Result<Vec<String>, String> {
        let mut found = build_paths(&self.entries, &mut self.file, stem)?;
        found.sort();
        found.dedup();
        Ok(found)
    }

    /// Read one entry by its archive path (leading `/` is accepted).
    pub fn read(&mut self, path: &str) -> Result<Vec<u8>, String> {
        let key = path.trim_start_matches('/');
        let raw = *self
            .entries
            .get(&cityhash64(key.as_bytes()))
            .ok_or_else(|| format!("archive entry {} not found", path))?;
        read_raw(&mut self.file, &raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::ZlibEncoder, Compression};
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ets2-archive-test-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Minimal zlib stream: RFC1950 header + stored DEFLATE blocks + Adler32.
    fn zlib_stored(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        let chunks: Vec<&[u8]> = data.chunks(0xffff).collect();
        for (index, chunk) in chunks.iter().enumerate() {
            let length = chunk.len() as u16;
            out.push(if index + 1 == chunks.len() { 1 } else { 0 });
            out.extend_from_slice(&length.to_le_bytes());
            out.extend_from_slice(&(!length).to_le_bytes());
            out.extend_from_slice(chunk);
        }
        out.extend_from_slice(&adler32(data).to_be_bytes());
        out
    }

    fn listing_bytes(dirs: &[&str], files: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&((dirs.len() + files.len()) as u32).to_le_bytes());
        for name in dirs {
            out.push((name.len() + 1) as u8); // leading '/' marks a directory
        }
        for name in files {
            out.push(name.len() as u8);
        }
        for name in dirs {
            out.extend_from_slice(format!("/{}", name).as_bytes());
        }
        for name in files {
            out.extend_from_slice(name.as_bytes());
        }
        out
    }

    struct SyntheticEntry {
        path: &'static str,
        data: Vec<u8>,
        is_dir: bool,
    }

    /// Build a complete HashFS v2 archive from the given entries.
    /// All payloads are stored uncompressed (compression nibble 0x00), with
    /// compressed index blocks, so the reader exercises both inflate paths.
    fn build_archive(entries: &[SyntheticEntry]) -> Vec<u8> {
        let records: Vec<(u64, bool, Vec<u8>)> = entries
            .iter()
            .map(|entry| {
                (
                    cityhash64(entry.path.as_bytes()),
                    entry.is_dir,
                    entry.data.clone(),
                )
            })
            .collect();
        let count = records.len();

        let mut index1 = Vec::with_capacity(count * 16);
        for (index, (hash, is_dir, _)) in records.iter().enumerate() {
            index1.extend_from_slice(&hash.to_le_bytes());
            index1.extend_from_slice(&(index as u32).to_le_bytes()); // meta_index
            index1.extend_from_slice(&1_u16.to_le_bytes()); // part_count
            index1.extend_from_slice(&(if *is_dir { 1_u16 } else { 0_u16 }).to_le_bytes());
        }

        let mut index2 = vec![0_u8; count * 4];
        let mut headers = Vec::new();
        for (index, (_, _, data)) in records.iter().enumerate() {
            let word = ((count * 4 + headers.len()) / 4) as u32;
            index2[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
            // Kind 0x80 means "a 16-byte data header follows"; this byte lives
            // in the metadata word, not in the data header itself.
            index2[index * 4 + 3] = 0x80;
            let mut header = vec![0_u8; 16];
            header[0..2].copy_from_slice(&(data.len() as u16).to_le_bytes());
            header[2] = ((data.len() >> 16) & 0xff) as u8;
            header[3] = 0x00; // stored payload
            header[4..6].copy_from_slice(&(data.len() as u16).to_le_bytes());
            header[6] = ((data.len() >> 16) & 0xff) as u8;
            headers.extend_from_slice(&header);
        }
        index2.extend_from_slice(&headers);

        let compressed1 = zlib_stored(&index1);
        let placeholder2 = zlib_stored(&index2);

        let entry_offset = 0x40_u64;
        let meta_offset = (entry_offset + compressed1.len() as u64 + 15) & !15;
        let payload_offset = (meta_offset + placeholder2.len() as u64 + 15) & !15;

        // Patch each 16-byte data header with the block number of its payload.
        // Stored zlib blocks keep the same length after patching.
        let mut cursor = payload_offset as usize;
        for (index, (_, _, data)) in records.iter().enumerate() {
            let block = (cursor as u32) / 0x10;
            let header_start = count * 4 + index * 16;
            index2[header_start + 12..header_start + 16].copy_from_slice(&block.to_le_bytes());
            cursor = (cursor + data.len() + 15) & !15;
        }
        let compressed2 = zlib_stored(&index2);
        assert_eq!(compressed2.len(), placeholder2.len());

        let mut out = vec![0_u8; payload_offset as usize];
        out[0..4].copy_from_slice(b"SCS#");
        out[4..6].copy_from_slice(&2_u16.to_le_bytes());
        out[6..8].copy_from_slice(&0_u16.to_le_bytes());
        out[8..12].copy_from_slice(b"CITY");
        out[12..16].copy_from_slice(&(count as u32).to_le_bytes());
        out[16..20].copy_from_slice(&(compressed1.len() as u32).to_le_bytes());
        out[20..24].copy_from_slice(&((index2.len() / 4) as u32).to_le_bytes());
        out[24..28].copy_from_slice(&(compressed2.len() as u32).to_le_bytes());
        out[28..36].copy_from_slice(&entry_offset.to_le_bytes());
        out[36..44].copy_from_slice(&meta_offset.to_le_bytes());
        out[entry_offset as usize..entry_offset as usize + compressed1.len()]
            .copy_from_slice(&compressed1);
        out[meta_offset as usize..meta_offset as usize + compressed2.len()]
            .copy_from_slice(&compressed2);

        let mut cursor = payload_offset as usize;
        for (_, _, data) in records.iter() {
            let end = cursor + data.len();
            out.resize(end, 0);
            out[cursor..end].copy_from_slice(data);
            cursor = (end + 15) & !15;
        }
        out.resize(cursor, 0);
        out
    }

    fn write_archive(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        let mut file = File::create(&path).expect("create archive");
        file.write_all(bytes).expect("write archive");
        path
    }

    #[test]
    fn cityhash64_matches_python_vectors() {
        let vectors: &[(&[u8], u64)] = &[
            (b"", 11160318154034397263),
            (b"a", 2603192927274642682),
            (b"abc", 4220206313085259313),
            (b"hello world", 12386028635079221413),
            (b"def/vehicle/truck/scania/data.sii", 14004312661391596071),
            (b"0123456789abcdef", 692747204941329175),
            (
                b"0123456789abcdefghijklmnopqrstuvwxyz",
                13536496065176104744,
            ),
            (&[b'x'; 100], 8303281212501037101),
        ];
        for (input, expected) in vectors {
            assert_eq!(cityhash64(input), *expected, "input: {:?}", input);
        }
    }

    #[test]
    fn inflate_handles_stored_fixed_and_dynamic_streams() {
        let stored = zlib_stored(b"archive index");
        assert_eq!(inflate_zlib(&stored).unwrap(), b"archive index");

        // zlib.compress(b"hello world") -- fixed Huffman block.
        let fixed = [
            0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0x28, 0xcf, 0x2f, 0xca, 0x49, 0x01,
            0x00, 0x1a, 0x0b, 0x04, 0x5d,
        ];
        assert_eq!(inflate_zlib(&fixed).unwrap(), b"hello world");

        // zlib.compress(b"abc" * 40) -- fixed Huffman with back-references.
        let repeated = [
            0x78, 0x9c, 0x4b, 0x4c, 0x4a, 0x4e, 0x1c, 0x08, 0x04, 0x00, 0xdb, 0xf6, 0x2d, 0xf1,
        ];
        assert_eq!(inflate_zlib(&repeated).unwrap(), b"abc".repeat(40));

        // zlib.compress(long repeated sentence) -- dynamic Huffman block.
        let dynamic = [
            0x78, 0x9c, 0x0b, 0xc9, 0x48, 0x55, 0x28, 0x2c, 0xcd, 0x4c, 0xce, 0x56, 0x48, 0x2a,
            0xca, 0x2f, 0xcf, 0x53, 0x48, 0xcb, 0xaf, 0x50, 0xc8, 0x2a, 0xcd, 0x2d, 0x28, 0x56,
            0xc8, 0x2f, 0x4b, 0x2d, 0x52, 0x28, 0xc9, 0x48, 0x55, 0xc8, 0x49, 0xac, 0xaa, 0x54,
            0x48, 0xc9, 0x4f, 0xd7, 0x53, 0x08, 0x19, 0x1c, 0x8a, 0x01, 0xfa, 0x60, 0x40, 0x9d,
        ];
        let expected = "The quick brown fox jumps over the lazy dog. ".repeat(4);
        assert_eq!(inflate_zlib(&dynamic).unwrap(), expected.as_bytes());
    }

    #[test]
    fn inflate_handles_encoded_dynamic_huffman_stream() {
        // Regression for the real-archive failure "deflate: oversubscribed
        // huffman tree": the index of an installed game is a normal zlib
        // stream with dynamic Huffman blocks, produced here by flate2 itself.
        let data = "SCS# def/vehicle/truck/data.sii \u{0042}\n".repeat(4096);
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(data.as_bytes())
            .expect("encode zlib stream");
        let compressed = encoder.finish().expect("finish zlib stream");
        assert!(compressed.len() < data.len(), "stream did not compress");
        assert_eq!(inflate_zlib(&compressed).unwrap(), data.as_bytes());
    }

    #[test]
    fn synthetic_archive_round_trip() {
        let dir = temp_dir("roundtrip");
        let entries = vec![
            SyntheticEntry {
                path: "",
                data: listing_bytes(&["def"], &["version.txt"]),
                is_dir: true,
            },
            SyntheticEntry {
                path: "version.txt",
                data: b"1.50\n".to_vec(),
                is_dir: false,
            },
            SyntheticEntry {
                path: "def",
                data: listing_bytes(&["vehicle"], &[]),
                is_dir: true,
            },
            SyntheticEntry {
                path: "def/vehicle",
                data: listing_bytes(&["truck"], &[]),
                is_dir: true,
            },
            SyntheticEntry {
                path: "def/vehicle/truck",
                data: listing_bytes(&["demo"], &[]),
                is_dir: true,
            },
            SyntheticEntry {
                path: "def/vehicle/truck/demo",
                data: listing_bytes(&[], &["data.sii"]),
                is_dir: true,
            },
            SyntheticEntry {
                path: "def/vehicle/truck/demo/data.sii",
                data: b"SiiNunit\n{\n}\n".to_vec(),
                is_dir: false,
            },
        ];
        let archive = write_archive(&dir, "base.scs", &build_archive(&entries));

        let listed = list_entries(&archive).expect("list entries");
        let data = listed
            .iter()
            .find(|entry| entry.path == "def/vehicle/truck/demo/data.sii")
            .expect("data.sii is listed");
        assert_eq!(data.size, 13);
        assert_eq!(read_entry(&archive, data).unwrap(), b"SiiNunit\n{\n}\n");

        let version = listed
            .iter()
            .find(|entry| entry.path == "version.txt")
            .expect("version.txt is listed");
        assert_eq!(read_entry(&archive, version).unwrap(), b"1.50\n");
        // Directory nodes are used for traversal but are not part of `.paths`.
        assert!(!listed.iter().any(|entry| entry.path == "def/vehicle/truck"));

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn corrupt_headers_are_rejected_without_panicking() {
        let dir = temp_dir("corrupt");
        let cases: &[(&str, Vec<u8>)] = &[
            ("not-scs", b"NOPE".to_vec()),
            ("bad-version", {
                let mut data = vec![0_u8; 0x40];
                data[0..4].copy_from_slice(b"SCS#");
                data[4..6].copy_from_slice(&3_u16.to_le_bytes());
                data
            }),
            ("bad-salt", {
                let mut data = vec![0_u8; 0x40];
                data[0..4].copy_from_slice(b"SCS#");
                data[4..6].copy_from_slice(&2_u16.to_le_bytes());
                data[6..8].copy_from_slice(&7_u16.to_le_bytes());
                data
            }),
            ("bad-method", {
                let mut data = vec![0_u8; 0x40];
                data[0..4].copy_from_slice(b"SCS#");
                data[4..6].copy_from_slice(&2_u16.to_le_bytes());
                data[8..12].copy_from_slice(b"MD5!");
                data
            }),
            ("short", vec![0x01, 0x02, 0x03]),
            ("empty", Vec::new()),
        ];
        for (name, bytes) in cases {
            let path = write_archive(&dir, name, bytes);
            assert!(list_entries(&path).is_err(), "case: {}", name);
        }

        // A valid header whose index offsets point past EOF must also fail.
        let mut data = vec![0_u8; 0x40];
        data[0..4].copy_from_slice(b"SCS#");
        data[4..6].copy_from_slice(&2_u16.to_le_bytes());
        data[8..12].copy_from_slice(b"CITY");
        data[12..16].copy_from_slice(&1_u32.to_le_bytes());
        data[16..20].copy_from_slice(&16_u32.to_le_bytes());
        data[20..24].copy_from_slice(&1_u32.to_le_bytes());
        data[24..28].copy_from_slice(&4_u32.to_le_bytes());
        data[28..36].copy_from_slice(&0x1000_u64.to_le_bytes());
        data[36..44].copy_from_slice(&0x2000_u64.to_le_bytes());
        let path = write_archive(&dir, "truncated-index.scs", &data);
        assert!(list_entries(&path).is_err());
        assert!(read_entry(
            &path,
            &ArchiveEntry {
                path: "x".into(),
                offset: 0,
                size: 0
            }
        )
        .is_err());

        fs::remove_dir_all(&dir).ok();
    }
}
