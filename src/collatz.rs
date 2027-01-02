// SPDX-License-Identifier: AGPL-3.0-only

use crate::engine_common::{ArithmeticError, CALENDAR_DIGITS, MAX_NUMBER_LIMBS};
pub(super) use crate::engine_common::{BigUint, BigUintN};
use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::OnceLock;

pub(super) const CYCLE_DETECTION_AFTER: u64 = 10_000_000_000;
pub(super) const MAX_LIMBS: usize = MAX_NUMBER_LIMBS;
pub(super) const SIEVE_BITS: usize = 32;
pub(super) const SIEVE_SIZE: usize = 1 << SIEVE_BITS;
const SIEVE_CACHE_FILE: &str = "sieve_cache_packed64.bin";
const SIEVE_CACHE_TEMP_FILE: &str = "sieve_cache_packed64.tmp";
const SIEVE_CACHE_LOCK_FILE: &str = "sieve_cache_packed64.lock";
const SIEVE_CACHE_MAGIC: [u8; 8] = *b"ETRSIEVE";
const SIEVE_CACHE_VERSION: u32 = 7;
const SIEVE_ANCHOR_INTERVAL: usize = 256;
const MAX_SIEVE_CANDIDATES: usize = 41_347_483;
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
    // Blocks contain one anchor followed by up to 256 packed entries.
    // Each entry contains gap/4 (9 bits), odd count minus 21 (4), and value (51).
    data: Vec<u64>,
    count: usize,
    odd_offset: u32,
}

impl SieveTable {
    pub(super) fn len(&self) -> usize {
        self.count
    }

    fn anchor(&self, block: usize) -> u64 {
        self.data[block * (SIEVE_ANCHOR_INTERVAL + 1)]
    }

    fn entry(&self, index: usize) -> u64 {
        self.data[index + index / SIEVE_ANCHOR_INTERVAL + 1]
    }

    fn gap(&self, index: usize) -> u64 {
        (self.entry(index) & 511) * 4
    }

    pub(super) fn residue(&self, index: usize) -> u64 {
        let block_start = index / SIEVE_ANCHOR_INTERVAL * SIEVE_ANCHOR_INTERVAL;
        (block_start + 1..index + 1).fold(self.anchor(index / SIEVE_ANCHOR_INTERVAL), |r, i| {
            r + self.gap(i)
        })
    }

    pub(super) fn find_index(&self, residue: usize) -> usize {
        let blocks = self.len().div_ceil(SIEVE_ANCHOR_INTERVAL);
        let mut lo = 0;
        let mut hi = blocks;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.anchor(mid) as usize <= residue {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let block = lo.saturating_sub(1);
        let start = block * SIEVE_ANCHOR_INTERVAL;
        let end = (start + SIEVE_ANCHOR_INTERVAL).min(self.len());
        let mut candidate = self.anchor(block);
        if candidate as usize >= residue {
            return start;
        }
        for index in start + 1..end {
            candidate += self.gap(index);
            if candidate as usize >= residue {
                return index;
            }
        }
        end
    }

    pub(super) fn precomputed(&self, index: usize) -> (u32, u64) {
        let packed = self.entry(index);
        (self.odd_offset + ((packed >> 9) & 15) as u32, packed >> 13)
    }
}

pub(super) struct SieveCursor {
    pub(super) candidates: &'static SieveTable,
    pub(super) index: usize,
    pub(super) residue: u64,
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
        } else if self.index.is_multiple_of(SIEVE_ANCHOR_INTERVAL) {
            self.residue = self.candidates.anchor(self.index / SIEVE_ANCHOR_INTERVAL);
        } else {
            self.residue += self.candidates.gap(self.index);
        }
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

    #[cfg(test)]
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
    if lock.is_some()
        && let Err(error) = save_sieve_cache_atomic(
            cache_path,
            Path::new(SIEVE_CACHE_TEMP_FILE),
            SIEVE_BITS,
            &candidates,
        )
    {
        eprintln!("Warning: cannot save sieve cache: {error}");
    }
    candidates
}

pub(super) fn generate_sieve_candidates(sieve_bits: usize) -> SieveTable {
    assert!(sieve_bits <= SIEVE_BITS);
    let sieve_size = 1usize << sieve_bits;
    let capacity = (sieve_size / 4).min(MAX_SIEVE_CANDIDATES);
    let mut data = Vec::with_capacity(capacity + capacity.div_ceil(SIEVE_ANCHOR_INTERVAL));
    let odd_offset = if sieve_bits == SIEVE_BITS {
        21
    } else {
        sieve_bits.saturating_sub(15) as u32
    };
    let mut count = 0;
    let mut previous = 0u64;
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
            assert!(count < capacity, "sieve exceeds memory budget");
            let residue = residue as u64;
            let gap = if count % SIEVE_ANCHOR_INTERVAL == 0 {
                data.push(residue);
                0
            } else {
                let gap = residue - previous;
                assert!(
                    gap.is_multiple_of(4) && gap / 4 <= 511,
                    "sieve candidate gap exceeds encoding"
                );
                gap / 4
            };
            previous = residue;
            assert!(
                odd_steps >= odd_offset && odd_steps - odd_offset <= 15,
                "sieve odd count exceeds encoding"
            );
            assert!(value < (1u128 << 51), "sieve trajectory exceeds encoding");
            let packed = gap | (((odd_steps - odd_offset) as u64) << 9) | ((value as u64) << 13);
            data.push(packed);
            count += 1;
        }
    }
    assert!(count > 0);
    SieveTable {
        data,
        count,
        odd_offset,
    }
}

fn trajectory(residue: u64, bits: usize) -> (u32, u64) {
    let mut value = residue as u128;
    let mut odds = 0;
    for _ in 0..bits {
        if value & 1 == 0 {
            value /= 2;
        } else {
            value = (3 * value).div_ceil(2);
            odds += 1;
        }
    }
    (odds, value as u64)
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
        .checked_add(anchor_count)
        .and_then(|size| size.checked_mul(8))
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
        || count > MAX_SIEVE_CANDIDATES as u64
        || count > usize::MAX as u64
    {
        eprintln!(
            "Warning: invalid sieve cache {}, rebuilding",
            path.display()
        );
        return None;
    }
    let word_count = usize::try_from(count.checked_add(anchor_count)?).ok()?;
    let mut data = Vec::with_capacity(word_count);
    let mut checksum = Sha256::new();
    checksum.update(header);
    let mut buffer = [0u8; 16384];
    while data.len() < word_count {
        let n = (word_count - data.len()).min(buffer.len() / 8);
        let bytes = &mut buffer[..n * 8];
        if reader.read_exact(bytes).is_err() {
            return None;
        }
        checksum.update(&*bytes);
        data.extend(
            bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|&word| u64::from_le_bytes(word)),
        );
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
        data,
        count: count as usize,
        odd_offset: if sieve_bits == SIEVE_BITS {
            21
        } else {
            sieve_bits.saturating_sub(15) as u32
        },
    };
    if candidates.len() == 0 || {
        let mut residue = 0u64;
        (0..candidates.len()).any(|index| {
            let prev = residue;
            let gap = candidates.gap(index);
            if index % SIEVE_ANCHOR_INTERVAL == 0 {
                residue = candidates.anchor(index / SIEVE_ANCHOR_INTERVAL);
            } else {
                residue = residue.saturating_add(gap);
            }
            let encoded = candidates.entry(index);
            let actual = trajectory(residue, sieve_bits);
            let expected = (
                candidates.odd_offset + ((encoded >> 9) & 15) as u32,
                encoded >> 13,
            );
            (index % SIEVE_ANCHOR_INTERVAL == 0 && gap != 0)
                || (index % SIEVE_ANCHOR_INTERVAL != 0 && gap == 0)
                || (index != 0 && residue <= prev)
                || residue >= sieve_size
                || residue & 3 != 3
                || expected != actual
        })
    } {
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
    let mut chunk = Vec::with_capacity(16384);
    for words in candidates.data.chunks(2048) {
        chunk.clear();
        for &word in words {
            chunk.extend_from_slice(&word.to_le_bytes());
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

impl<const LIMBS: usize> BigUintN<LIMBS> {
    /// Быстрый сдвиг на 1..63 бита (самый частый случай: 99.999% итераций)
    #[inline(always)]
    pub(super) fn shr_small(&mut self, shift: u32) {
        debug_assert!(shift > 0 && shift < 64);
        let mut carry = 0u64;
        for limb in self.limbs[..self.len].iter_mut().rev() {
            let next_carry = *limb << (64 - shift);
            *limb = (*limb >> shift) | carry;
            carry = next_carry;
        }
        if self.len > 1 && self.limbs[self.len - 1] == 0 {
            self.len -= 1;
        }
    }

    /// Холодная ветка для редкого случая, когда нулей >= 64
    #[cold]
    #[inline(never)]
    fn shr_large(&mut self, bits: u32) {
        self.shr(bits);
    }
}

/// Горячий шаг для гарантированно нечетного числа — ноль лишних проверок четности
#[inline(always)]
pub(super) fn step_odd(n: &mut BigUint) -> Result<u32, ArithmeticError> {
    n.mul_3_add_1()?;
    // После 3n+1 число гарантированно четное, значит trailing_zeros >= 1
    let zeros = n.trailing_zeros();
    if zeros < 64 {
        n.shr_small(zeros);
    } else {
        n.shr_large(zeros);
    }
    Ok(zeros + 1)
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
        hare.shr(SIEVE_BITS as u32);
        let multiplier = POW3[odd_steps as usize];
        hare.mul_add_small(multiplier, value)?;
        classical_steps = SIEVE_BITS as u64 + odd_steps as u64;
        if *hare < *start {
            return Ok(true);
        }
        // Гарантируем, что в горячий цикл hare зайдёт строго нечётным
        if hare.is_even() {
            let zeros = hare.trailing_zeros();
            hare.shr(zeros);
            classical_steps = classical_steps.saturating_add(zeros as u64);
            if *hare < *start {
                return Ok(true);
            }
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
            let consumed_steps = step_odd(hare).map_err(|_| ArithmeticError::Overflow)? as u64;
            classical_steps = classical_steps.saturating_add(consumed_steps);
            if *hare < *start {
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
    fn cursor_handles_residue_boundary_and_wraparound() {
        let data = vec![u32::MAX as u64 - 4, 0, 1];
        let table = Box::leak(Box::new(SieveTable {
            data,
            count: 2,
            odd_offset: 21,
        }));
        let mut cursor = SieveCursor {
            candidates: table,
            index: 0,
            residue: table.residue(0),
        };
        assert_eq!(table.find_index(u32::MAX as usize - 3), 1);
        assert_eq!(cursor.distance(u32::MAX as usize - 8), 4);
        cursor.advance();
        assert_eq!(cursor.residue, u32::MAX as u64);
        cursor.advance();
        assert_eq!(cursor.residue, u32::MAX as u64 - 4);
        assert_eq!(cursor.distance(SIEVE_SIZE - 1), SIEVE_SIZE - 4);
    }

    #[test]
    fn maximum_packed_value_cache_round_trips() {
        let path = std::env::temp_dir().join(format!("sieve-wide-{}.bin", std::process::id()));
        let temp = path.with_extension("tmp");
        let data = vec![u32::MAX as u64, ((POW3[32] - 1) << 13) | (11 << 9)];
        let table = SieveTable {
            data,
            count: 1,
            odd_offset: 21,
        };
        assert_eq!(table.precomputed(0), (32, POW3[32] - 1));
        save_sieve_cache_atomic(&path, &temp, SIEVE_BITS, &table).unwrap();
        assert_eq!(load_sieve_cache(&path, SIEVE_BITS), Some(table));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn compact_blocks_match_small_reference() {
        let bits = 16;
        let table = generate_sieve_candidates(bits);
        let mut residues = Vec::new();
        for residue in (3..1u64 << bits).step_by(4) {
            let mut value = residue as u128;
            let mut odds = 0;
            let mut covered = false;
            for step in 0..bits {
                if value & 1 == 0 {
                    value /= 2;
                } else {
                    value = (3 * value).div_ceil(2);
                    odds += 1;
                }
                if value < residue as u128 && (POW3[odds] as u128) < (1u128 << (step + 1)) {
                    covered = true;
                    break;
                }
            }
            if !covered {
                residues.push(residue);
            }
        }
        assert_eq!(table.len(), residues.len());
        assert!(table.len() > SIEVE_ANCHOR_INTERVAL);
        for (index, &residue) in residues.iter().enumerate() {
            assert_eq!(table.residue(index), residue);
            assert_eq!(table.find_index(residue as usize), index);
            assert_eq!(table.find_index(residue as usize - 1), index);
        }
        assert_eq!(table.find_index(1usize << bits), table.len());
    }

    #[test]
    fn packed_cache_rejects_semantic_corruption() {
        let path = std::env::temp_dir().join(format!("sieve-semantic-{}.bin", std::process::id()));
        let temp = path.with_extension("tmp");
        let mut table = generate_sieve_candidates(8);
        table.data[1] ^= 1 << 13;
        save_sieve_cache_atomic(&path, &temp, 8, &table).unwrap();
        assert!(load_sieve_cache(&path, 8).is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore]
    fn benchmark_batch_throughput() {
        let mut current = BigUint::from_u128(1u128 << 40);
        let mut sieve = SieveCursor::new(current.limbs[0] as usize & (SIEVE_SIZE - 1));
        let mut calendar = [0; CALENDAR_DIGITS];
        let mut iter = 0;
        let mut checkpoint = BigUint::from_u128(1);
        let mut hare = checkpoint;
        let start = std::time::Instant::now();
        for _ in 0..5_000_000 {
            process_batch(
                &mut calendar,
                &mut iter,
                &mut current,
                &mut sieve,
                |number, precalc| {
                    collatz_converges(
                        number,
                        precalc,
                        &mut checkpoint,
                        &mut hare,
                        CYCLE_DETECTION_AFTER,
                    )
                },
            )
            .unwrap()
            .unwrap();
        }
        eprintln!("range={iter} elapsed={:?}", start.elapsed());
        std::hint::black_box(current);
    }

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
