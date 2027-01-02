// SPDX-License-Identifier: AGPL-3.0-only
//
// Full-period cyclic delta table. Remove the cache whenever generator semantics change.
// SHA-256 detects accidental corruption, not a maliciously rewritten cache.
// The cache directory must already exist and be trusted. The lock file is never
// removed, so all processes keep locking the same inode. A failed initialization
// is retryable; the process-wide table uses the directory of the first success.

use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const CACHE_NAME: &str = "erdos_strauss_sieve.bin";
const LOCK_NAME: &str = "erdos_strauss_sieve.lock";
const ANCHOR_STRIDE: usize = 4096;
static TABLE: OnceLock<DeltaTable> = OnceLock::new();
static INIT: Mutex<()> = Mutex::new(());

pub(super) type SegmentGenerator = fn(u64, u64, &mut Vec<u32>, &mut Vec<bool>);
pub(super) type FirstCandidate = fn(u64) -> u64;

/// A delta at index i advances from candidate i to candidate (i + 1) modulo
/// the period. Anchors are absolute residues at indices 0, 4096, 8192, ... .
pub(super) struct DeltaTable {
    period: u64,
    deltas: Vec<u16>,
    large: Vec<(usize, u32)>,
    anchors: Vec<u64>,
}

impl DeltaTable {
    #[cfg(test)]
    pub(super) fn period(&self) -> u64 {
        self.period
    }
    pub(super) fn len(&self) -> usize {
        self.deltas.len()
    }
    pub(super) fn delta(&self, index: usize) -> u32 {
        let delta = self.deltas[index];
        if delta != u16::MAX {
            delta as u32
        } else {
            self.large[self
                .large
                .binary_search_by_key(&index, |&(i, _)| i)
                .expect("validated escape")]
            .1
        }
    }
    #[cfg(test)]
    pub(super) fn anchors(&self) -> &[u64] {
        &self.anchors
    }

    /// First candidate at or after residue, wrapping to the next period.
    /// The returned residue is always in [0, period); index addresses delta().
    pub(super) fn locate(&self, residue: u64) -> (usize, u64) {
        let residue = residue % self.period;
        let block = self
            .anchors
            .partition_point(|&value| value <= residue)
            .saturating_sub(1);
        let mut index = block * ANCHOR_STRIDE;
        let mut value = self.anchors[block];
        while value < residue && index + 1 < self.deltas.len() {
            value += self.delta(index) as u64;
            index += 1;
        }
        if value < residue {
            (0, self.anchors[0])
        } else {
            (index, value)
        }
    }
}

/// Production singleton. The parent supplies its existing functions explicitly.
pub(super) fn table(
    cache_dir: &Path,
    generate: SegmentGenerator,
    first: FirstCandidate,
) -> io::Result<&'static DeltaTable> {
    if let Some(table) = TABLE.get() {
        return Ok(table);
    }
    let _guard = INIT
        .lock()
        .map_err(|_| io::Error::other("sieve initialization lock poisoned"))?;
    if let Some(table) = TABLE.get() {
        return Ok(table);
    }
    let built = load_or_build(cache_dir, super::MODULUS, super::SEG_LEN, generate, first)?;
    let _ = TABLE.set(built);
    Ok(TABLE.get().expect("sieve initialized"))
}

/// Independent parameterized instance, useful for small-period tests. Callbacks
/// must describe a periodic candidate set and overwrite the segment delta buffer.
/// Each nonempty segment ends with the delta to the first later candidate; at
/// period end it must point to period + first(0). Empty segments yield no deltas.
/// All gaps must fit in u32. Use a separate cache directory for different generators:
/// the callback identity is not serialized. segment_len must fit in u32.
pub(super) fn load_or_build(
    cache_dir: &Path,
    period: u64,
    segment_len: u64,
    generate: SegmentGenerator,
    first: FirstCandidate,
) -> io::Result<DeltaTable> {
    if period == 0 || segment_len == 0 || segment_len > u32::MAX as u64 {
        return Err(invalid("invalid period or segment length"));
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(cache_dir.join(LOCK_NAME))?;
    lock.lock_exclusive()?;
    let path = cache_dir.join(CACHE_NAME);
    let result = match read_cache(&path, period) {
        Ok(table) => Ok(table),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
            ) =>
        {
            let table = build(period, segment_len, generate, first)?;
            write_cache(&path, &table)?;
            Ok(table)
        }
        Err(e) => Err(e),
    };
    // Dropping the file also releases the lock on early return or panic.
    drop(lock);
    result
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn build(
    period: u64,
    segment_len: u64,
    generate: SegmentGenerator,
    first: FirstCandidate,
) -> io::Result<DeltaTable> {
    let initial = first(0);
    if initial >= period {
        return Err(invalid("period has no candidates"));
    }
    let mut deltas = Vec::new();
    let mut large = Vec::new();
    let mut segment = Vec::new();
    let mut keep = Vec::new();
    let mut start = 0u64;
    let mut expected = initial as u128;
    while start < period {
        let len = segment_len.min(period - start);
        segment.clear();
        generate(start, len, &mut segment, &mut keep);
        let candidate = first(start);
        if segment.is_empty() {
            if candidate < start + len {
                return Err(invalid("missing segment candidates"));
            }
        } else {
            if candidate < start || candidate >= start + len || candidate as u128 != expected {
                return Err(invalid("inconsistent segment boundary"));
            }
            for (i, &delta) in segment.iter().enumerate() {
                if delta == 0 || expected >= (start + len) as u128 {
                    return Err(invalid("invalid segment delta"));
                }
                expected += delta as u128;
                if i + 1 < segment.len() && expected >= (start + len) as u128 {
                    return Err(invalid("segment delta crosses boundary early"));
                }
                if delta >= u16::MAX as u32 {
                    large.push((deltas.len(), delta));
                    deltas.push(u16::MAX);
                } else {
                    deltas.push(delta as u16);
                }
            }
        }
        start += len;
    }
    assemble_compact(period, initial, deltas, large)
}

#[cfg(test)]
fn assemble(period: u64, initial: u64, deltas: Vec<u32>) -> io::Result<DeltaTable> {
    let mut compact = Vec::with_capacity(deltas.len());
    let mut large = Vec::new();
    for (index, delta) in deltas.into_iter().enumerate() {
        if delta >= u16::MAX as u32 {
            compact.push(u16::MAX);
            large.push((index, delta));
        } else {
            compact.push(delta as u16);
        }
    }
    assemble_compact(period, initial, compact, large)
}

fn assemble_compact(
    period: u64,
    initial: u64,
    deltas: Vec<u16>,
    large: Vec<(usize, u32)>,
) -> io::Result<DeltaTable> {
    if period == 0
        || deltas.is_empty()
        || deltas.len() as u128 > period as u128
        || initial >= period
    {
        return Err(invalid("invalid candidate count or first candidate"));
    }
    let mut anchors = Vec::new();
    let mut candidate = initial as u128;
    let mut escapes = large.iter();
    for (i, &small) in deltas.iter().enumerate() {
        let delta = if small == u16::MAX {
            match escapes.next() {
                Some(&(index, delta)) if index == i && delta >= u16::MAX as u32 => delta,
                _ => return Err(invalid("invalid escape table")),
            }
        } else {
            small as u32
        };
        if candidate >= period as u128 || delta == 0 {
            return Err(invalid("invalid delta sequence"));
        }
        if i % ANCHOR_STRIDE == 0 {
            anchors.push(candidate as u64);
        }
        candidate += delta as u128;
    }
    if escapes.next().is_some() || candidate != initial as u128 + period as u128 {
        return Err(invalid("delta sequence does not span period"));
    }
    Ok(DeltaTable {
        period,
        deltas,
        large,
        anchors,
    })
}

// Header: period, count, first candidate, escape count (LE u64).
// Payload: count LE u16 values, escape count pairs
// of LE u64 index and LE u32 delta, then SHA-256 of header and payload.
fn read_cache(path: &Path, period: u64) -> io::Result<DeltaTable> {
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut input = BufReader::new(file);
    let mut header = [0u8; 32];
    input.read_exact(&mut header)?;
    let number = |i| u64::from_le_bytes(header[i..i + 8].try_into().unwrap());
    let count = number(8);
    let large_count = number(24);
    if number(0) != period
        || count == 0
        || count > period
        || count > usize::MAX as u64
        || large_count > count
        || count
            .checked_mul(2)
            .and_then(|n| large_count.checked_mul(12).and_then(|m| n.checked_add(m)))
            .and_then(|n| n.checked_add(64))
            != Some(file_len)
    {
        return Err(invalid("invalid cache header or length"));
    }
    let mut deltas = Vec::new();
    deltas
        .try_reserve_exact(count as usize)
        .map_err(|_| invalid("cache too large"))?;
    let mut hash = Sha256::new();
    hash.update(header);
    let mut buf = [0u8; 16384];
    let mut remaining = count;
    while remaining > 0 {
        let n = remaining.min((buf.len() / 2) as u64) as usize;
        input.read_exact(&mut buf[..n * 2])?;
        hash.update(&buf[..n * 2]);
        deltas.extend(
            buf[..n * 2]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&b| u16::from_le_bytes(b)),
        );
        remaining -= n as u64;
    }
    let mut large = Vec::new();
    large
        .try_reserve_exact(large_count as usize)
        .map_err(|_| invalid("cache too large"))?;
    for _ in 0..large_count {
        let mut entry = [0u8; 12];
        input.read_exact(&mut entry)?;
        hash.update(entry);
        let index = u64::from_le_bytes(entry[..8].try_into().unwrap());
        if index >= count {
            return Err(invalid("invalid escape index"));
        }
        large.push((
            index as usize,
            u32::from_le_bytes(entry[8..].try_into().unwrap()),
        ));
    }
    let mut digest = [0u8; 32];
    input.read_exact(&mut digest)?;
    if hash.finalize().as_slice() != digest {
        return Err(invalid("cache checksum mismatch"));
    }
    assemble_compact(period, number(16), deltas, large)
}

fn write_cache(path: &Path, table: &DeltaTable) -> io::Result<()> {
    // create_new avoids collisions between processes and stale temporary files.
    let mut attempt = 0u64;
    let (temp, file) = loop {
        let temp: PathBuf = path.with_extension(format!("tmp.{}.{}", std::process::id(), attempt));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => break (temp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                attempt = attempt
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("temporary name exhaustion"))?;
            }
            Err(e) => return Err(e),
        }
    };
    let result = (|| {
        let mut output = BufWriter::new(file);
        let mut hash = Sha256::new();
        let mut header = Vec::with_capacity(32);
        for n in [
            table.period,
            table.deltas.len() as u64,
            table.anchors[0],
            table.large.len() as u64,
        ] {
            header.extend_from_slice(&n.to_le_bytes());
        }
        output.write_all(&header)?;
        hash.update(&header);
        let mut buf = [0u8; 16384];
        for chunk in table.deltas.chunks(buf.len() / 2) {
            for (bytes, &delta) in buf.as_chunks_mut::<2>().0.iter_mut().zip(chunk) {
                bytes.copy_from_slice(&delta.to_le_bytes());
            }
            let bytes = &buf[..chunk.len() * 2];
            output.write_all(bytes)?;
            hash.update(bytes);
        }
        for &(index, delta) in &table.large {
            let index = (index as u64).to_le_bytes();
            let delta = delta.to_le_bytes();
            output.write_all(&index)?;
            output.write_all(&delta)?;
            hash.update(index);
            hash.update(delta);
        }
        output.write_all(&hash.finalize())?;
        output.flush()?;
        output.get_ref().sync_all()?;
        drop(output);
        fs::rename(&temp, path)?;
        File::open(path.parent().unwrap_or_else(|| Path::new(".")))?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const PERIOD: u64 = 10_003;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    fn values(table: &DeltaTable) -> Vec<u32> {
        (0..table.len()).map(|i| table.delta(i)).collect()
    }
    fn first(start: u64) -> u64 {
        start + (3 - start % 3) % 3
    }
    fn generate(start: u64, len: u64, out: &mut Vec<u32>, _: &mut Vec<bool>) {
        out.clear();
        let mut x = first(start);
        while x < start + len {
            let next = if x + 3 < PERIOD { x + 3 } else { PERIOD };
            out.push((next - x) as u32);
            x = next;
        }
    }
    fn directory() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "es-sieve-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        path
    }
    fn no_generate(_: u64, _: u64, _: &mut Vec<u32>, _: &mut Vec<bool>) {
        panic!("cache was not used");
    }

    #[test]
    fn cache_roundtrip_and_lookup() {
        let dir = directory();
        let t = load_or_build(&dir, PERIOD, 17, generate, first).unwrap();
        assert_eq!(t.len(), 3335);
        for r in 0..PERIOD {
            let (index, candidate) = t.locate(r);
            assert_eq!(candidate, if first(r) >= PERIOD { 0 } else { first(r) });
            assert!(index < t.len());
        }
        let cached = load_or_build(&dir, PERIOD, 17, no_generate, first).unwrap();
        assert_eq!(values(&cached), values(&t));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corruption_and_truncation_are_rebuilt() {
        let dir = directory();
        let expected = load_or_build(&dir, PERIOD, 19, generate, first).unwrap();
        let path = dir.join(CACHE_NAME);
        for offset in [0, 8, 16, 24, 32, 48] {
            let mut bytes = fs::read(&path).unwrap();
            bytes[offset] ^= 1;
            fs::write(&path, bytes).unwrap();
            assert_eq!(
                load_or_build(&dir, PERIOD, 19, generate, first)
                    .unwrap()
                    .deltas,
                expected.deltas
            );
        }
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            load_or_build(&dir, PERIOD, 19, generate, first)
                .unwrap()
                .deltas,
            expected.deltas
        );
        let mut bytes = fs::read(&path).unwrap();
        bytes.pop();
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            load_or_build(&dir, PERIOD, 19, generate, first)
                .unwrap()
                .deltas,
            expected.deltas
        );
        let mut bytes = fs::read(&path).unwrap();
        bytes.push(0);
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            load_or_build(&dir, PERIOD, 19, generate, first)
                .unwrap()
                .deltas,
            expected.deltas
        );
        fs::write(&path, b"short").unwrap();
        assert_eq!(
            load_or_build(&dir, PERIOD, 19, generate, first)
                .unwrap()
                .deltas,
            expected.deltas
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn anchors_and_wrap() {
        fn every(start: u64) -> u64 {
            start
        }
        fn all(start: u64, len: u64, out: &mut Vec<u32>, _: &mut Vec<bool>) {
            let _ = start;
            out.clear();
            out.resize(len as usize, 1);
        }
        let table = build(10_000, 137, all, every).unwrap();
        assert_eq!(table.anchors(), &[0, 4096, 8192]);
        for r in 0..10_010 {
            assert_eq!(table.locate(r), ((r % 10_000) as usize, r % 10_000));
        }
    }

    #[test]
    fn nonzero_first_candidate_wraps_and_uses_anchors() {
        let table = assemble(10_004, 2, {
            let mut deltas = vec![2; 5000];
            deltas.push(4);
            deltas
        })
        .unwrap();
        assert_eq!(table.anchors(), &[2, 8194]);
        for r in 0..20_008 {
            let residue = r % table.period();
            let expected = if residue <= 2 || residue > 10_002 {
                2
            } else {
                (residue + 1) & !1
            };
            let (index, candidate) = table.locate(r);
            assert_eq!(candidate, expected);
            assert_eq!(
                index,
                if expected == 2 {
                    0
                } else {
                    ((expected - 2) / 2) as usize
                }
            );
        }
    }

    #[test]
    fn large_deltas_roundtrip() {
        fn first(start: u64) -> u64 {
            if start == 0 { 0 } else { u32::MAX as u64 }
        }
        fn gap(start: u64, _: u64, out: &mut Vec<u32>, _: &mut Vec<bool>) {
            out.clear();
            if start == 0 {
                out.push(u32::MAX);
            }
        }
        let dir = directory();
        let period = u32::MAX as u64;
        let table = load_or_build(&dir, period, period, gap, first).unwrap();
        assert_eq!(values(&table), &[u32::MAX]);
        assert_eq!(table.locate(period - 1), (0, 0));
        let bytes = fs::read(dir.join(CACHE_NAME)).unwrap();
        assert_eq!(bytes.len(), 32 + 2 + 12 + 32);
        assert_eq!(&bytes[..8], &period.to_le_bytes());
        assert_eq!(&bytes[8..16], &1u64.to_le_bytes());
        assert_eq!(&bytes[16..24], &0u64.to_le_bytes());
        assert_eq!(&bytes[24..32], &1u64.to_le_bytes());
        assert_eq!(&bytes[32..34], &u16::MAX.to_le_bytes());
        assert_eq!(&bytes[34..42], &0u64.to_le_bytes());
        assert_eq!(&bytes[42..46], &u32::MAX.to_le_bytes());
        assert_eq!(&bytes[46..], Sha256::digest(&bytes[..46]).as_slice());
        let cached = load_or_build(&dir, period, period, no_generate, first).unwrap();
        assert_eq!(values(&cached), values(&table));
        assert!(assemble(1, 0, vec![0]).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn build_compacts_boundary_deltas_across_segments() {
        const PERIOD: u64 = 196_607;
        const CANDIDATES: [u64; 4] = [0, 65_534, 131_069, 196_605];
        fn first(start: u64) -> u64 {
            let base = start / PERIOD * PERIOD;
            CANDIDATES
                .iter()
                .map(|&candidate| base + candidate)
                .find(|&candidate| candidate >= start)
                .unwrap_or(base + PERIOD)
        }
        fn generate(start: u64, len: u64, out: &mut Vec<u32>, _: &mut Vec<bool>) {
            out.clear();
            let mut candidate = first(start);
            while candidate < start + len {
                let next = first(candidate + 1);
                out.push((next - candidate) as u32);
                candidate = next;
            }
        }

        let table = build(PERIOD, 40_000, generate, first).unwrap();
        assert_eq!(table.deltas, [65_534, u16::MAX, u16::MAX, 2]);
        assert_eq!(table.large, [(1, 65_535), (2, 65_536)]);
        assert_eq!(values(&table), [65_534, 65_535, 65_536, 2]);
        for (index, &candidate) in CANDIDATES.iter().enumerate() {
            assert_eq!(table.locate(candidate), (index, candidate));
        }
        assert_eq!(table.locate(PERIOD - 1), (0, 0));
    }

    #[test]
    fn escape_boundaries_anchors_and_semantic_corruption() {
        let dir = directory();
        let path = dir.join(CACHE_NAME);
        let mut deltas = vec![1; 8194];
        deltas[0] = 65_534;
        deltas[4095] = 65_535;
        deltas[4096] = 65_536;
        deltas[8193] = 1_000_000;
        let period: u64 = deltas.iter().map(|&d| d as u64).sum();
        let table = assemble(period, 0, deltas.clone()).unwrap();
        write_cache(&path, &table).unwrap();
        let loaded = read_cache(&path, period).unwrap();
        assert_eq!(values(&loaded), deltas);
        assert_eq!(loaded.anchors(), table.anchors());
        for &index in &[0, 1, 4095, 4096, 4097, 8192, 8193] {
            let residue: u64 = deltas[..index].iter().map(|&d| d as u64).sum();
            assert_eq!(loaded.locate(residue), (index, residue));
            if index > 0 && deltas[index - 1] > 1 {
                assert_eq!(loaded.locate(residue - 1), (index, residue));
            }
        }
        let original = fs::read(&path).unwrap();
        let escape_offset = 32 + deltas.len() * 2;
        for (offset, replacement) in [(escape_offset, 0u8), (escape_offset + 8, 0u8), (32, 0u8)] {
            let mut bytes = original.clone();
            bytes[offset] = replacement;
            let digest_offset = bytes.len() - 32;
            let digest = Sha256::digest(&bytes[..digest_offset]);
            bytes[digest_offset..].copy_from_slice(&digest);
            fs::write(&path, bytes).unwrap();
            assert!(read_cache(&path, period).is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
