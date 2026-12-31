// SPDX-License-Identifier: AGPL-3.0-only

use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::OnceLock;

pub(super) const CYCLE_DETECTION_AFTER: u64 = 10_000_000_000;
pub(super) const MAX_LIMBS: usize = 32;
pub(super) const SIEVE_BITS: usize = 32;
pub(super) const SIEVE_SIZE: usize = 1 << SIEVE_BITS;
pub(super) const CALENDAR_DIGITS: usize = 7;
const SIEVE_CACHE_FILE: &str = "sieve_cache.bin";
const SIEVE_CACHE_TEMP_FILE: &str = "sieve_cache.tmp";
const SIEVE_CACHE_LOCK_FILE: &str = "sieve_cache.lock";
const SIEVE_CACHE_MAGIC: [u8; 8] = *b"ETRSIEVE";
const SIEVE_CACHE_VERSION: u32 = 4;
const SIEVE_ANCHOR_INTERVAL: usize = 256;
const SIEVE_CACHE_CHECKSUM_SIZE: u64 = 32;
pub(super) const SIEVE_CACHE_HEADER_SIZE: u64 = 24;
pub(super) const POW3: [u64; 33] = [
    1,
    3,
    9,
    27,
    81,
    243,
    729,
    2187,
    6561,
    19683,
    59049,
    177147,
    531441,
    1594323,
    4782969,
    14348907,
    43046721,
    129140163,
    387420489,
    1162261467,
    3486784401,
    10460353203,
    31381059609,
    94143178827,
    282429536481,
    847288609443,
    2541865828329,
    7625597484987,
    22876792454961,
    68630377364883,
    205891132094649,
    617673396283947,
    1853020188851841,
];

static SIEVE_CANDIDATES: OnceLock<SieveTable> = OnceLock::new();

#[derive(Debug, PartialEq, Eq)]
pub(super) struct SieveTable {
    deltas: Box<[u16]>,
    pub(super) anchors: Box<[u32]>,
    pub(super) packed: Box<[u64]>,
}

impl SieveTable {
    fn from_parts(residues: Vec<u32>, packed: Vec<u64>) -> Self {
        assert_eq!(residues.len(), packed.len());
        let mut deltas = Vec::with_capacity(residues.len());
        let mut anchors = Vec::with_capacity(residues.len().div_ceil(SIEVE_ANCHOR_INTERVAL));
        for (index, &residue) in residues.iter().enumerate() {
            let block_start = index / SIEVE_ANCHOR_INTERVAL * SIEVE_ANCHOR_INTERVAL;
            if index == block_start {
                anchors.push(residue);
                deltas.push(0);
            } else {
                let gap = residue - residues[index - 1];
                deltas.push(u16::try_from(gap).expect("sieve candidate gap exceeds u16"));
            }
        }
        Self {
            deltas: deltas.into_boxed_slice(),
            anchors: anchors.into_boxed_slice(),
            packed: packed.into_boxed_slice(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.deltas.len()
    }

    pub(super) fn residue(&self, index: usize) -> u32 {
        let block_start = index / SIEVE_ANCHOR_INTERVAL * SIEVE_ANCHOR_INTERVAL;
        self.deltas[block_start + 1..index + 1].iter().fold(
            self.anchors[index / SIEVE_ANCHOR_INTERVAL],
            |residue, &gap| residue + gap as u32,
        )
    }

    pub(super) fn find_index(&self, residue: usize) -> usize {
        let block = self
            .anchors
            .partition_point(|&anchor| anchor as usize <= residue)
            .saturating_sub(1);
        let start = block * SIEVE_ANCHOR_INTERVAL;
        let end = (start + SIEVE_ANCHOR_INTERVAL).min(self.len());
        let mut candidate = self.anchors[block];
        if candidate as usize >= residue {
            return start;
        }
        for index in start + 1..end {
            candidate += self.deltas[index] as u32;
            if candidate as usize >= residue {
                return index;
            }
        }
        end
    }

    pub(super) fn precomputed(&self, index: usize) -> (u32, u64) {
        let packed = self.packed[index];
        ((packed & 0x3f) as u32, packed >> 6)
    }
}

pub(super) struct SieveCursor {
    pub(super) candidates: &'static SieveTable,
    pub(super) index: usize,
    pub(super) residue: u32,
}

impl SieveCursor {
    pub(super) fn new(residue: usize) -> Self {
        let candidates = sieve_candidates();
        let index = candidates.find_index(residue);
        Self {
            candidates,
            index: if index == candidates.len() { 0 } else { index },
            residue: if index == candidates.len() {
                candidates.residue(0)
            } else {
                candidates.residue(index)
            },
        }
    }

    pub(super) fn distance(&self, residue: usize) -> usize {
        let candidate = self.residue as usize;
        if candidate >= residue {
            candidate - residue
        } else {
            SIEVE_SIZE - residue + candidate
        }
    }

    pub(super) fn advance(&mut self) {
        self.index += 1;
        if self.index == self.candidates.len() {
            self.index = 0;
            self.residue = self.candidates.residue(0);
        } else if self.index % SIEVE_ANCHOR_INTERVAL == 0 {
            self.residue = self.candidates.anchors[self.index / SIEVE_ANCHOR_INTERVAL];
        } else {
            self.residue += self.candidates.deltas[self.index] as u32;
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct BigUintN<const LIMBS: usize> {
    pub(super) limbs: [u64; LIMBS],
    pub(super) len: usize,
}
impl<const LIMBS: usize> PartialEq for BigUintN<LIMBS> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}
impl<const LIMBS: usize> Eq for BigUintN<LIMBS> {}
pub(super) type BigUint = BigUintN<MAX_LIMBS>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ArithmeticError {
    Overflow,
    SearchLimit,
    Interrupted,
}

impl<const LIMBS: usize> Ord for BigUintN<LIMBS> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.len.cmp(&other.len).then_with(|| {
            self.as_slice()
                .iter()
                .rev()
                .cmp(other.as_slice().iter().rev())
        })
    }
}

impl<const LIMBS: usize> PartialOrd for BigUintN<LIMBS> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<const LIMBS: usize> BigUintN<LIMBS> {
    pub(super) fn from_limbs(values: &[u64]) -> Self {
        assert!(!values.is_empty() && values.len() <= LIMBS);
        let mut limbs = [0; LIMBS];
        limbs[..values.len()].copy_from_slice(values);
        Self {
            limbs,
            len: values.len(),
        }
    }

    pub(super) fn as_slice(&self) -> &[u64] {
        &self.limbs[..self.len]
    }
    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn rem_u64(&self, divisor: u64) -> u64 {
        let mut rem = 0u128;
        for &limb in self.as_slice().iter().rev() {
            rem = ((rem << 64) | limb as u128) % divisor as u128;
        }
        rem as u64
    }

    pub(super) fn div_small(&mut self, divisor: u64) {
        let mut rem = 0u128;
        for limb in self.limbs[..self.len].iter_mut().rev() {
            let value = (rem << 64) | *limb as u128;
            *limb = (value / divisor as u128) as u64;
            rem = value % divisor as u128;
        }
        while self.len > 1 && self.limbs[self.len - 1] == 0 {
            self.len -= 1;
        }
    }

    pub(super) fn sub_assign(&mut self, other: &Self) {
        let mut borrow = 0u128;
        for i in 0..self.len {
            let rhs = other.as_slice().get(i).copied().unwrap_or(0) as u128 + borrow;
            let lhs = self.limbs[i] as u128;
            self.limbs[i] = lhs.wrapping_sub(rhs) as u64;
            borrow = u128::from(lhs < rhs);
        }
        while self.len > 1 && self.limbs[self.len - 1] == 0 {
            self.len -= 1;
        }
    }

    fn copy_from(&mut self, other: &Self) {
        self.limbs[..other.len].copy_from_slice(other.as_slice());
        self.len = other.len;
    }

    pub(super) fn from_u128(val: u128) -> Self {
        let high = (val >> 64) as u64;
        if high == 0 {
            Self::from_limbs(&[val as u64])
        } else {
            Self::from_limbs(&[val as u64, high])
        }
    }

    #[inline(always)]
    fn is_one(&self) -> bool {
        self.len == 1 && self.limbs[0] == 1
    }

    #[inline(always)]
    fn is_known_cycle(&self) -> bool {
        self.len == 1 && matches!(self.limbs[0], 1 | 2 | 4)
    }

    #[inline(always)]
    pub(super) fn is_even(&self) -> bool {
        self.limbs[0] & 1 == 0
    }

    pub(super) fn trailing_zeros(&self) -> u32 {
        let mut zeros = 0;
        for &limb in self.as_slice() {
            if limb == 0 {
                zeros += 64;
            } else {
                return zeros + limb.trailing_zeros();
            }
        }
        zeros
    }

    #[cfg(test)]
    pub(super) fn increment(&mut self) {
        for limb in &mut self.limbs[..self.len] {
            let (next, overflow) = limb.overflowing_add(1);
            *limb = next;
            if !overflow {
                return;
            }
        }
        if self.len < LIMBS {
            self.limbs[self.len] = 1;
            self.len += 1;
        }
    }

    pub(super) fn add_small(&mut self, value: u128) -> Result<(), ArithmeticError> {
        if self.len == LIMBS {
            let mut add = value;
            for &limb in self.as_slice() {
                let (_, carry) = limb.overflowing_add(add as u64);
                add = (add >> 64) + u64::from(carry) as u128;
            }
            if add != 0 {
                return Err(ArithmeticError::Overflow);
            }
        }
        let mut add = value;
        for limb in &mut self.limbs[..self.len] {
            if add == 0 {
                return Ok(());
            }
            let (next, carry) = limb.overflowing_add(add as u64);
            *limb = next;
            add = (add >> 64) + u64::from(carry) as u128;
        }
        while add != 0 && self.len < LIMBS {
            self.limbs[self.len] = add as u64;
            self.len += 1;
            add >>= 64;
        }
        debug_assert_eq!(add, 0);
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn div_by_2(&mut self) {
        let mut carry = 0u64;
        for limb in self.limbs[..self.len].iter_mut().rev() {
            let next_carry = *limb & 1;
            *limb = (*limb >> 1) | (carry << 63);
            carry = next_carry;
        }
        while self.len > 1 && self.limbs[self.len - 1] == 0 {
            self.len -= 1;
        }
    }

    pub(super) fn shr(&mut self, bits: u32) {
        let words = (bits / 64) as usize;
        let shift = bits % 64;
        if words > 0 {
            self.limbs.copy_within(words..self.len, 0);
            self.len -= words;
        }
        if shift > 0 {
            let mut carry = 0u64;
            for limb in self.limbs[..self.len].iter_mut().rev() {
                let next_carry = *limb << (64 - shift);
                *limb = (*limb >> shift) | carry;
                carry = next_carry;
            }
        }
        while self.len > 1 && self.limbs[self.len - 1] == 0 {
            self.len -= 1;
        }
    }

    pub(super) fn mul_3_add_1(&mut self) -> Result<(), ArithmeticError> {
        let mut carry = 1u128;
        for limb in &mut self.limbs[..self.len] {
            let value = *limb as u128 * 3 + carry;
            *limb = value as u64;
            carry = value >> 64;
        }
        if carry > 0 {
            if self.len == LIMBS {
                return Err(ArithmeticError::Overflow);
            }
            self.limbs[self.len] = carry as u64;
            self.len += 1;
        }
        Ok(())
    }

    pub(super) fn mul_add_small(&mut self, mul: u64, add: u64) -> Result<(), ArithmeticError> {
        let mut carry = add as u128;
        for limb in &mut self.limbs[..self.len] {
            let value = *limb as u128 * mul as u128 + carry;
            *limb = value as u64;
            carry = value >> 64;
        }
        if carry != 0 {
            if self.len == LIMBS {
                return Err(ArithmeticError::Overflow);
            }
            self.limbs[self.len] = carry as u64;
            self.len += 1;
        }
        Ok(())
    }

    pub(super) fn display(&self) -> String {
        let mut words = self.as_slice().to_vec();
        let mut digits = Vec::new();
        while words.iter().any(|&word| word != 0) {
            let mut remainder = 0u128;
            for word in words.iter_mut().rev() {
                let value = (remainder << 64) | *word as u128;
                *word = (value / 10) as u64;
                remainder = value % 10;
            }
            digits.push(b'0' + remainder as u8);
        }
        if digits.is_empty() {
            digits.push(b'0');
        }
        digits.reverse();
        String::from_utf8(digits).unwrap()
    }
}

pub(super) fn sieve_candidates() -> &'static SieveTable {
    SIEVE_CANDIDATES.get_or_init(load_or_generate_sieve_candidates)
}

#[cfg(test)]
pub(super) fn sieve_precomputation(residue: usize) -> Option<(u32, u64)> {
    let candidates = sieve_candidates();
    let index = candidates.find_index(residue);
    if index == candidates.len() || candidates.residue(index) as usize != residue {
        return None;
    }
    Some(candidates.precomputed(index))
}

fn load_or_generate_sieve_candidates() -> SieveTable {
    let lock = match File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(SIEVE_CACHE_LOCK_FILE)
    {
        Ok(file) => match file.lock_exclusive() {
            Ok(()) => Some(file),
            Err(error) => {
                eprintln!("Warning: cannot lock sieve cache: {error}");
                None
            }
        },
        Err(error) => {
            eprintln!("Warning: cannot open sieve cache lock: {error}");
            None
        }
    };
    let cache_path = Path::new(SIEVE_CACHE_FILE);
    if cache_path.exists() {
        println!("[INFO] Loading sieve...");
    } else {
        println!("[INFO] Building sieve...");
    }
    if let Some(candidates) = load_sieve_cache(cache_path, SIEVE_BITS) {
        return candidates;
    }
    if cache_path.exists() {
        println!("[INFO] Building sieve...");
    }
    let candidates = generate_sieve_candidates(SIEVE_BITS);
    if lock.is_some() {
        if let Err(error) = save_sieve_cache_atomic(
            cache_path,
            Path::new(SIEVE_CACHE_TEMP_FILE),
            SIEVE_BITS,
            &candidates,
        ) {
            eprintln!("Warning: cannot save sieve cache: {error}");
        }
    }
    candidates
}

pub(super) fn generate_sieve_candidates(sieve_bits: usize) -> SieveTable {
    let sieve_size = 1usize << sieve_bits;
    let mut residues = Vec::with_capacity(sieve_size / 16);
    let mut packed = Vec::with_capacity(sieve_size / 16);
    for residue in (3..sieve_size).step_by(4) {
        let mut value = residue as u128;
        let mut odd_steps = 0u32;
        let mut is_candidate = true;
        for step_index in 0..sieve_bits {
            if value & 1 == 0 {
                value /= 2;
            } else {
                value = (3 * value).div_ceil(2);
                odd_steps += 1;
            }
            if value < residue as u128
                && (POW3[odd_steps as usize] as u128) < (1u128 << (step_index + 1))
            {
                is_candidate = false;
                break;
            }
        }
        if is_candidate {
            debug_assert!(odd_steps <= 32 && value < (1u128 << 51));
            residues.push(residue as u32);
            packed.push(((value as u64) << 6) | odd_steps as u64);
        }
    }
    assert!(!residues.is_empty());
    SieveTable::from_parts(residues, packed)
}

pub(super) fn load_sieve_cache(path: &Path, sieve_bits: usize) -> Option<SieveTable> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            eprintln!(
                "Warning: cannot read sieve cache {}: {error}",
                path.display()
            );
            return None;
        }
    };
    let file_len = match file.metadata() {
        Ok(metadata) => metadata.len(),
        Err(error) => {
            eprintln!(
                "Warning: cannot inspect sieve cache {}: {error}",
                path.display()
            );
            return None;
        }
    };
    let mut reader = BufReader::new(file);
    let mut header = [0u8; SIEVE_CACHE_HEADER_SIZE as usize];
    if let Err(error) = reader.read_exact(&mut header) {
        eprintln!("Warning: invalid sieve cache {}: {error}", path.display());
        return None;
    }
    let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
    let cached_bits = u32::from_le_bytes(header[12..16].try_into().unwrap());
    let count = u64::from_le_bytes(header[16..24].try_into().unwrap());
    let anchor_count = count.div_ceil(SIEVE_ANCHOR_INTERVAL as u64);
    let Some(expected_len) = count
        .checked_mul(10)
        .and_then(|size| size.checked_add(anchor_count.checked_mul(4)?))
        .and_then(|size| size.checked_add(SIEVE_CACHE_HEADER_SIZE))
        .and_then(|size| size.checked_add(SIEVE_CACHE_CHECKSUM_SIZE))
    else {
        eprintln!(
            "Warning: invalid sieve cache {}: element count overflows",
            path.display()
        );
        return None;
    };
    if header[..8] != SIEVE_CACHE_MAGIC
        || version != SIEVE_CACHE_VERSION
        || cached_bits != sieve_bits as u32
        || expected_len != file_len
        || count > usize::MAX as u64
    {
        eprintln!(
            "Warning: invalid sieve cache {}, rebuilding",
            path.display()
        );
        return None;
    }
    let mut anchors = Vec::with_capacity(anchor_count as usize);
    let mut packed = Vec::with_capacity(count as usize);
    let mut chunk = [0u8; 16 * 1024];
    let mut checksum = Sha256::new();
    checksum.update(header);
    let mut anchors_remaining = anchor_count;
    while anchors_remaining > 0 {
        let values = anchors_remaining.min((chunk.len() / 4) as u64) as usize;
        if let Err(error) = reader.read_exact(&mut chunk[..values * 4]) {
            eprintln!(
                "Warning: cannot read sieve cache {}: {error}",
                path.display()
            );
            return None;
        }
        checksum.update(&chunk[..values * 4]);
        anchors.extend(
            chunk[..values * 4]
                .chunks_exact(4)
                .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap())),
        );
        anchors_remaining -= values as u64;
    }
    let mut deltas = Vec::with_capacity(count as usize);
    let mut remaining = count;
    while remaining > 0 {
        let values = remaining.min((chunk.len() / 10) as u64) as usize;
        if let Err(error) = reader.read_exact(&mut chunk[..values * 10]) {
            eprintln!(
                "Warning: cannot read sieve cache {}: {error}",
                path.display()
            );
            return None;
        }
        checksum.update(&chunk[..values * 10]);
        for bytes in chunk[..values * 10].chunks_exact(10) {
            deltas.push(u16::from_le_bytes(bytes[..2].try_into().unwrap()));
            packed.push(u64::from_le_bytes(bytes[2..].try_into().unwrap()));
        }
        remaining -= values as u64;
    }
    let mut stored_checksum = [0u8; SIEVE_CACHE_CHECKSUM_SIZE as usize];
    if reader.read_exact(&mut stored_checksum).is_err()
        || checksum.finalize().as_slice() != stored_checksum
    {
        eprintln!(
            "Warning: invalid sieve cache {}, rebuilding",
            path.display()
        );
        return None;
    }
    let sieve_size = 1u64 << sieve_bits;
    let candidates = SieveTable {
        deltas: deltas.into_boxed_slice(),
        anchors: anchors.into_boxed_slice(),
        packed: packed.into_boxed_slice(),
    };
    if candidates.len() == 0
        || candidates.anchors.len() != anchor_count as usize
        || candidates.anchors.windows(2).any(|pair| pair[0] >= pair[1])
        || (0..candidates.len()).any(|index| {
            let block_start = index / SIEVE_ANCHOR_INTERVAL * SIEVE_ANCHOR_INTERVAL;
            (index == block_start && candidates.deltas[index] != 0)
                || (index != block_start && candidates.deltas[index] == 0)
                || (index == block_start
                    && candidates.anchors[index / SIEVE_ANCHOR_INTERVAL] as u64 >= sieve_size)
        })
        || {
            let mut residue = 0u32;
            (0..candidates.len()).any(|index| {
                let block_start = index / SIEVE_ANCHOR_INTERVAL * SIEVE_ANCHOR_INTERVAL;
                if index == block_start {
                    residue = candidates.anchors[index / SIEVE_ANCHOR_INTERVAL];
                } else {
                    residue = residue.saturating_add(candidates.deltas[index] as u32);
                }
                let packed = candidates.packed[index];
                let odd_steps = (packed & 0x3f) as u32;
                let value = packed >> 6;
                let mut trajectory = residue as u128;
                let mut actual_odd_steps = 0;
                for _ in 0..sieve_bits {
                    if trajectory & 1 == 0 {
                        trajectory /= 2;
                    } else {
                        trajectory = (3 * trajectory).div_ceil(2);
                        actual_odd_steps += 1;
                    }
                }
                residue as u64 >= sieve_size
                    || residue & 3 != 3
                    || odd_steps != actual_odd_steps
                    || value as u128 != trajectory
                    || value >= (1u64 << 51)
                    || odd_steps > 32
                    || value >= POW3[odd_steps as usize]
            })
        }
    {
        eprintln!(
            "Warning: invalid sieve cache {}, rebuilding",
            path.display()
        );
        return None;
    }
    Some(candidates)
}

pub(super) fn save_sieve_cache_atomic(
    path: &Path,
    temp_path: &Path,
    sieve_bits: usize,
    candidates: &SieveTable,
) -> io::Result<()> {
    let mut file = File::create(temp_path)?;
    let mut header = Vec::with_capacity(SIEVE_CACHE_HEADER_SIZE as usize);
    header.extend_from_slice(&SIEVE_CACHE_MAGIC);
    header.extend_from_slice(&SIEVE_CACHE_VERSION.to_le_bytes());
    header.extend_from_slice(&(sieve_bits as u32).to_le_bytes());
    header.extend_from_slice(&(candidates.len() as u64).to_le_bytes());
    file.write_all(&header)?;
    let mut checksum = Sha256::new();
    checksum.update(&header);
    let mut chunk = Vec::with_capacity(16 * 1024);
    for start in (0..candidates.anchors.len()).step_by(4 * 1024) {
        chunk.clear();
        let end = (start + 4 * 1024).min(candidates.anchors.len());
        for &anchor in &candidates.anchors[start..end] {
            chunk.extend_from_slice(&anchor.to_le_bytes());
        }
        checksum.update(&chunk);
        file.write_all(&chunk)?;
    }
    for start in (0..candidates.len()).step_by(4 * 1024) {
        chunk.clear();
        let end = (start + 4 * 1024).min(candidates.len());
        for index in start..end {
            chunk.extend_from_slice(&candidates.deltas[index].to_le_bytes());
            chunk.extend_from_slice(&candidates.packed[index].to_le_bytes());
        }
        checksum.update(&chunk);
        file.write_all(&chunk)?;
    }
    file.write_all(&checksum.finalize())?;
    file.sync_all()?;
    std::fs::rename(temp_path, path)
}

// Even numbers reach n/2; 4k+1 > 1 reaches 3k+1 < 4k+1.
// Both therefore depend only on previously processed positive numbers.
pub(super) fn process_batch(
    cal: &mut [u128; CALENDAR_DIGITS],
    iter: &mut u128,
    current: &mut BigUint,
    sieve: &mut SieveCursor,
    mut check: impl FnMut(&BigUint, Option<(u32, u64)>) -> Result<bool, ArithmeticError>,
) -> Result<Option<(u128, bool)>, ArithmeticError> {
    let residue = (current.limbs[0] as usize) & (SIEVE_SIZE - 1);
    let distance = sieve.distance(residue);
    let count = if distance > 0 {
        distance as u128
    } else {
        debug_assert_eq!(residue & 3, 3);
        let precomputed = Some(sieve.candidates.precomputed(sieve.index));
        if !check(current, precomputed)? {
            return Ok(None);
        }
        sieve.advance();
        sieve.distance(residue) as u128
    };
    let count = count.min(u128::MAX - *iter);
    current.add_small(count)?;
    *iter += count;
    let tick = *iter == u128::MAX;
    if tick {
        *iter = 0;
        for level in cal {
            if *level < u128::MAX - 1 {
                *level += 1;
                break;
            }
            *level = 0;
        }
    }
    Ok(Some((count, tick)))
}

#[cfg(test)]
pub(super) fn advance_calendar(cal: &mut [u128; CALENDAR_DIGITS]) {
    for level in cal {
        if *level < u128::MAX - 1 {
            *level += 1;
            break;
        }
        *level = 0;
    }
}

#[inline(always)]
pub(super) fn step(n: &mut BigUint) -> Result<u32, ArithmeticError> {
    if n.is_even() {
        let zeros = n.trailing_zeros();
        n.shr(zeros);
        Ok(zeros)
    } else {
        n.mul_3_add_1()?;
        let zeros = n.trailing_zeros();
        n.shr(zeros);
        Ok(zeros + 1)
    }
}

#[cfg(test)]
pub(super) fn collatz_converges(
    start: &BigUint,
    precomputed: Option<(u32, u64)>,
    checkpoint: &mut BigUint,
    hare: &mut BigUint,
    detection_after: u64,
) -> Result<bool, ArithmeticError> {
    collatz_converges_interruptible(
        start,
        precomputed,
        checkpoint,
        hare,
        detection_after,
        || false,
    )
}

pub(super) fn collatz_converges_interruptible(
    start: &BigUint,
    precomputed: Option<(u32, u64)>,
    checkpoint: &mut BigUint,
    hare: &mut BigUint,
    detection_after: u64,
    interrupt: impl FnMut() -> bool,
) -> Result<bool, ArithmeticError> {
    collatz_converges_with_poll_interval(
        start,
        precomputed,
        checkpoint,
        hare,
        detection_after,
        4096,
        interrupt,
    )
}

fn collatz_converges_with_poll_interval(
    start: &BigUint,
    precomputed: Option<(u32, u64)>,
    checkpoint: &mut BigUint,
    hare: &mut BigUint,
    detection_after: u64,
    poll_interval: u16,
    mut interrupt: impl FnMut() -> bool,
) -> Result<bool, ArithmeticError> {
    if start.is_one() || start.is_even() {
        return Ok(true);
    }

    hare.copy_from(start);
    let mut classical_steps = 0u64;
    if let Some((odd_steps, value)) = precomputed {
        hare.shr(32);
        let multiplier = POW3[odd_steps as usize];
        hare.mul_add_small(multiplier, value)?;
        classical_steps = 32 + odd_steps as u64;
        if hare.is_one() || *hare < *start {
            return Ok(true);
        }
    }
    let mut power = 1u64;
    let mut cycle_length = 0u64;
    let mut detecting = false;
    loop {
        if interrupt() {
            return Err(ArithmeticError::Interrupted);
        }
        for _ in 0..poll_interval {
            let consumed_steps = step(hare).map_err(|_| ArithmeticError::Overflow)? as u64;
            classical_steps = classical_steps.saturating_add(consumed_steps.max(1));
            if hare.is_one() || *hare < *start {
                return Ok(true);
            }

            if classical_steps < detection_after {
                continue;
            }
            if !detecting {
                checkpoint.copy_from(hare);
                detecting = true;
                power = 1;
                cycle_length = 0;
                continue;
            }
            cycle_length += 1;
            if checkpoint == hare && !checkpoint.is_known_cycle() {
                return Ok(false);
            }
            if cycle_length == power {
                checkpoint.copy_from(hare);
                power = power.saturating_mul(2);
                cycle_length = 0;
            }
        }
    }
}

#[cfg(test)]
mod interrupt_tests {
    use super::*;

    #[test]
    #[ignore]
    fn benchmark_interruptible_candidates() {
        let candidates = sieve_candidates();
        let mut checkpoint = BigUint::from_u128(1);
        let mut hare = checkpoint;
        let start = std::time::Instant::now();
        let mut polls = 0u64;
        let mut checked = 0u64;
        for _ in 0..8 {
            for index in (0..candidates.len()).step_by(101).take(100_000) {
                let n = BigUint::from_u128((1u128 << 40) + candidates.residue(index) as u128);
                let result = collatz_converges_interruptible(
                    &n,
                    Some(candidates.precomputed(index)),
                    &mut checkpoint,
                    &mut hare,
                    CYCLE_DETECTION_AFTER,
                    || {
                        polls += 1;
                        std::hint::black_box(start.elapsed());
                        false
                    },
                )
                .unwrap();
                std::hint::black_box(result);
                checked += 1;
            }
        }
        eprintln!(
            "candidates={checked} polls={polls} elapsed={:?}",
            start.elapsed()
        );
    }

    #[test]
    fn interrupted_candidate_does_not_advance_progress() {
        let table = Box::leak(Box::new(generate_sieve_candidates(8)));
        let residue = table.residue(0);
        let mut sieve = SieveCursor {
            candidates: table,
            index: 0,
            residue: table.residue(0),
        };
        let mut current = BigUint::from_u128(residue as u128);
        let original = current;
        let mut cal = [0; CALENDAR_DIGITS];
        let mut iter = 0;
        let mut checkpoint = BigUint::from_u128(1);
        let mut hare = checkpoint;
        let result = process_batch(
            &mut cal,
            &mut iter,
            &mut current,
            &mut sieve,
            |number, _| {
                collatz_converges_with_poll_interval(
                    number,
                    None,
                    &mut checkpoint,
                    &mut hare,
                    0,
                    1,
                    || true,
                )
            },
        );
        assert_eq!(result, Err(ArithmeticError::Interrupted));
        assert_eq!(current, original);
        assert_eq!(iter, 0);
        assert_eq!(cal, [0; CALENDAR_DIGITS]);
        assert_eq!(sieve.index, 0);
    }
}
