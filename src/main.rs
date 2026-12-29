use fs2::FileExt;
use serde::Serialize;
use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path};
use std::sync::OnceLock;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tiny_http::{Header, Response, Server, StatusCode};

const STATE_FILE: &str = "eternity_state.bin";
const TEMP_FILE: &str = "eternity_state.tmp";
const STATE_MARKER: [u8; 16] = [0xff; 16];
const STATE_VERSION: u8 = 1;
const CYCLE_DETECTION_AFTER: u64 = 10_000_000_000;
const MAX_LIMBS: usize = 32;
const SIEVE_BITS: usize = 32;
const SIEVE_SIZE: usize = 1 << SIEVE_BITS;
const SIEVE_CACHE_FILE: &str = "sieve_cache.bin";
const SIEVE_CACHE_TEMP_FILE: &str = "sieve_cache.tmp";
const SIEVE_CACHE_LOCK_FILE: &str = "sieve_cache.lock";
const SIEVE_CACHE_MAGIC: [u8; 8] = *b"ETRSIEVE";
const SIEVE_CACHE_VERSION: u32 = 1;
const SIEVE_CACHE_HEADER_SIZE: u64 = 24;
static SIEVE_CANDIDATES: OnceLock<Box<[u32]>> = OnceLock::new();

struct SieveCursor {
    index: usize,
}

impl SieveCursor {
    fn new(residue: usize) -> Self {
        let candidates = sieve_candidates();
        let index = candidates.partition_point(|&candidate| (candidate as usize) < residue);
        Self {
            index: if index == candidates.len() { 0 } else { index },
        }
    }

    fn distance(&self, residue: usize) -> usize {
        let candidate = sieve_candidates()[self.index] as usize;
        if candidate >= residue {
            candidate - residue
        } else {
            SIEVE_SIZE - residue + candidate
        }
    }

    fn advance(&mut self) {
        self.index += 1;
        if self.index == sieve_candidates().len() {
            self.index = 0;
        }
    }
}

struct Uptime {
    previous_nanos: u128,
    started: Instant,
}

impl Uptime {
    fn nanos(&self) -> io::Result<u128> {
        self.previous_nanos
            .checked_add(self.started.elapsed().as_nanos())
            .ok_or_else(|| io::Error::other("Uptime overflow"))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct BigUint {
    limbs: [u64; MAX_LIMBS],
    len: usize,
}

type SavedState = ([u128; 8], u128, BigUint, u128);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArithmeticError {
    Overflow,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn big_integer_arithmetic_and_decimal() {
        let mut n = BigUint::from_u128(u128::MAX);
        n.increment();
        assert_eq!(n.display(), "340282366920938463463374607431768211456");
        n.mul_3_add_1().unwrap();
        assert_eq!(n.display(), "1020847100762815390390123822295304634369");
        n.div_by_2();
        assert_eq!(n.display(), "510423550381407695195061911147652317184");
        assert_eq!(BigUint::from_u128(0).display(), "0");
        let mut inline = BigUint::from_limbs(&[u64::MAX; MAX_LIMBS]);
        assert_eq!(inline.mul_3_add_1(), Err(ArithmeticError::Overflow));
        assert_eq!(
            BigUint::from_limbs(&[0, 0, 0, 0, 1]).display(),
            "115792089237316195423570985008687907853269984665640564039457584007913129639936"
        );
    }

    #[test]
    fn fused_odd_step_matches_two_classic_steps() {
        for value in (1..=100_000).step_by(2) {
            let mut fused = BigUint::from_u128(value);
            let mut classic = BigUint::from_u128(value);
            step(&mut fused).unwrap();
            classic.mul_3_add_1().unwrap();
            while classic.is_even() {
                classic.div_by_2();
            }
            assert_eq!(fused, classic, "{value}");
        }
    }

    #[test]
    fn trailing_zero_shift_matches_repeated_division() {
        for value in 1..=100_000u128 {
            let mut shifted = BigUint::from_u128(value);
            let mut divided = BigUint::from_u128(value);
            let zeros = shifted.trailing_zeros();
            shifted.shr(zeros);
            for _ in 0..zeros {
                divided.div_by_2();
            }
            assert_eq!(shifted, divided, "{value}");
        }
    }

    #[test]
    fn calendar_carry() {
        let mut cal = [0; 8];
        cal[0] = u128::MAX - 1;
        advance_calendar(&mut cal);
        assert_eq!(cal[0], 0);
        assert_eq!(cal[1], 1);
        let mut full = [u128::MAX - 1; 8];
        full[7] = 4;
        advance_calendar(&mut full);
        assert_eq!(full, [0, 0, 0, 0, 0, 0, 0, 5]);
        let mut full = [u128::MAX - 1; 8];
        advance_calendar(&mut full);
        assert_eq!(full, [0; 8]);
    }

    #[test]
    fn versioned_state_round_trip_and_validation() {
        let cal = [1, 2, 3, 4, 5, 6, 7, u128::MAX - 1];
        let current = BigUint::from_limbs(&[0, 3]);
        let mut bytes = Vec::new();
        write_state(&mut bytes, &cal, 17, &current, u128::MAX - 1).unwrap();
        let (loaded, iter, number, uptime) = read_state(&bytes[..], bytes.len() as u64).unwrap();
        assert_eq!(uptime, u128::MAX - 1);
        assert_eq!(loaded, cal);
        assert_eq!(iter, 17);
        assert!(number == current);
        assert!(read_state(&[0u8; 160][..], 160).is_err());
        let mut bad_version = bytes.clone();
        bad_version[16] = STATE_VERSION + 1;
        assert!(read_state(&bad_version[..], bad_version.len() as u64).is_err());
        bytes.push(0);
        assert!(read_state(&bytes[..], bytes.len() as u64).is_err());
    }

    #[test]
    fn collatz_known_values() {
        let mut checkpoint = BigUint::from_u128(0);
        let mut hare = BigUint::from_u128(1);
        for n in 1..=10000 {
            assert!(
                collatz_converges(
                    &BigUint::from_u128(n),
                    &mut checkpoint,
                    &mut hare,
                    CYCLE_DETECTION_AFTER
                )
                .unwrap(),
                "{n}"
            );
        }
    }

    #[test]
    fn batches_match_sequential_reference_at_boundaries() {
        for start in [1, 2, 3, 4, u128::MAX - 3, u128::MAX - 1, u128::MAX] {
            for initial_iter in [0, u128::MAX - 3, u128::MAX - 2, u128::MAX - 1] {
                let mut cal = [u128::MAX - 1; 8];
                let mut iter = initial_iter;
                let mut current = BigUint::from_u128(start);
                let mut reference = BigUint::from_limbs(current.as_slice());
                let mut ref_cal = cal;
                let mut ref_iter = iter;
                let mut checkpoint = BigUint::from_u128(1);
                let mut hare = BigUint::from_u128(1);
                let mut sieve = SieveCursor::new((start as usize) & (SIEVE_SIZE - 1));
                for _ in 0..20 {
                    let (count, tick) =
                        process_batch(&mut cal, &mut iter, &mut current, &mut sieve, |n| {
                            collatz_converges(n, &mut checkpoint, &mut hare, CYCLE_DETECTION_AFTER)
                        })
                        .unwrap()
                        .unwrap();
                    let mut ref_tick = false;
                    for _ in 0..count {
                        assert!(
                            collatz_converges(
                                &reference,
                                &mut checkpoint,
                                &mut hare,
                                CYCLE_DETECTION_AFTER,
                            )
                            .unwrap()
                        );
                        reference.increment();
                        ref_iter += 1;
                        if ref_iter == u128::MAX {
                            ref_iter = 0;
                            advance_calendar(&mut ref_cal);
                            ref_tick = true;
                        }
                    }
                    assert_eq!(tick, ref_tick);
                    assert!(current == reference);
                    assert_eq!(iter, ref_iter);
                    assert_eq!(cal, ref_cal);
                }
            }
        }
    }

    #[test]
    fn residue_sieve_only_skips_proven_classes() {
        let candidates = sieve_candidates();
        let mut uncovered = 0;
        for residue in 0..SIEVE_SIZE {
            if residue & 3 != 3 {
                continue;
            }
            let mut value = residue as u128;
            let mut covered = false;
            let mut odd_steps = 0u32;
            for step_index in 0..SIEVE_BITS {
                if value & 1 == 0 {
                    value /= 2;
                } else {
                    value = (3 * value).div_ceil(2);
                    odd_steps += 1;
                }
                if value < residue as u128 && 3u128.pow(odd_steps) < (1u128 << (step_index + 1)) {
                    covered = true;
                    break;
                }
            }
            assert_eq!(
                candidates.binary_search(&(residue as u32)).is_ok(),
                !covered,
                "residue={residue}"
            );
            uncovered += usize::from(!covered);
        }
        assert!(uncovered < SIEVE_SIZE / 8);
    }

    #[test]
    fn sieve_cache_round_trips_and_rejects_corruption() {
        let unique = format!(
            "eternity-sieve-cache-test-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        );
        let path = std::env::temp_dir().join(format!("{unique}.bin"));
        let temp_path = std::env::temp_dir().join(format!("{unique}.tmp"));
        let candidates = generate_sieve_candidates(8).into_boxed_slice();

        save_sieve_cache_atomic(&path, &temp_path, 8, &candidates).unwrap();
        assert_eq!(
            load_sieve_cache(&path, 8).as_deref(),
            Some(candidates.as_ref())
        );
        assert!(load_sieve_cache(&path, 7).is_none());

        fs::write(&path, b"ETRSIEVE\x01").unwrap();
        assert!(load_sieve_cache(&path, 8).is_none());

        let _ = fs::remove_file(path);
        let _ = fs::remove_file(temp_path);
    }

    #[test]
    fn candidate_cursor_matches_candidate_distances() {
        let candidates = sieve_candidates();
        for index in 0..candidates.len() {
            let residue = candidates[index] as usize;
            let mut cursor = SieveCursor { index };
            assert_eq!(cursor.distance(residue), 0);
            cursor.advance();
            let next_residue = candidates[cursor.index] as usize;
            let expected = (next_residue + SIEVE_SIZE - residue) & (SIEVE_SIZE - 1);
            assert_eq!(cursor.distance(next_residue), 0);
            assert_eq!(expected > 0, candidates.len() > 1);
        }
    }

    #[test]
    fn interrupted_states_resume_and_counterexample_is_not_counted() {
        for start in 1..=12 {
            let mut cal = [0; 8];
            let mut iter = u128::MAX - 2;
            let mut current = BigUint::from_u128(start);
            let mut bytes = Vec::new();
            write_state(&mut bytes, &cal, iter, &current, 123).unwrap();
            let (loaded_cal, loaded_iter, mut loaded_current, uptime) =
                read_state(&bytes[..], bytes.len() as u64).unwrap();
            let mut loaded_cal = loaded_cal;
            let mut loaded_iter = loaded_iter;
            let mut sieve = SieveCursor::new(start as usize & (SIEVE_SIZE - 1));
            let mut loaded_sieve = SieveCursor::new(start as usize & (SIEVE_SIZE - 1));
            assert_eq!(uptime, 123);
            for _ in 0..8 {
                let result = process_batch(&mut cal, &mut iter, &mut current, &mut sieve, |n| {
                    Ok(n.limbs[0] != 7)
                })
                .unwrap();
                let loaded_result = process_batch(
                    &mut loaded_cal,
                    &mut loaded_iter,
                    &mut loaded_current,
                    &mut loaded_sieve,
                    |n| Ok(n.limbs[0] != 7),
                )
                .unwrap();
                assert_eq!(result, loaded_result);
                assert!(current == loaded_current);
                assert_eq!((cal, iter), (loaded_cal, loaded_iter));
                if result.is_none() {
                    assert_eq!(current.as_slice(), &[7]);
                    break;
                }
            }
        }
        let mut n = BigUint::from_limbs(&[u64::MAX, u64::MAX]);
        n.add_small(3).unwrap();
        assert_eq!(n.as_slice(), &[2, 0, 1]);
    }

    #[test]
    fn fixed_capacity_overflow_does_not_advance_batch() {
        let mut cal = [0; 8];
        let mut iter = 7;
        let mut current = BigUint::from_limbs(&[u64::MAX; MAX_LIMBS]);
        let mut sieve = SieveCursor::new(current.limbs[0] as usize & (SIEVE_SIZE - 1));
        let before = BigUint::from_limbs(current.as_slice());
        let result = process_batch(&mut cal, &mut iter, &mut current, &mut sieve, |_| Ok(true));
        assert_eq!(result, Err(ArithmeticError::Overflow));
        assert_eq!(current, before);
        assert_eq!(iter, 7);
        assert_eq!(cal, [0; 8]);
    }

    #[test]
    fn api_and_sqlite() {
        let path = std::env::temp_dir().join(format!(
            "eternity-test-{}-{}.sqlite3",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let db = path.to_str().unwrap();
        init_db(db).unwrap();
        let conn = Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open(db).unwrap(),
        ));
        assert!(events(&conn).unwrap().is_empty());
        conn.lock()
            .unwrap()
            .execute(
                "INSERT INTO events VALUES (1, 'title', 'description', 'start', 'end', 2)",
                [],
            )
            .unwrap();
        let shared = Arc::new(RwLock::new(Snapshot::new(
            &[0; 8],
            0,
            &BigUint::from_u128(1),
        )));
        let uptime = Uptime {
            previous_nanos: 9007199254740993000000000,
            started: Instant::now(),
        };
        let (status, _, body) = response("/api/state", &shared, &conn, &uptime);
        assert_eq!(status, 200);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["current_number"], "1");
        assert_eq!(value["total_uptime_seconds"], "9007199254740993");
        assert_eq!(value["calendar"].as_array().unwrap().len(), 8);
        assert!(value["unix_seconds"].is_number());
        assert!(value["utc"].as_str().unwrap().ends_with('Z'));
        let (_, _, body) = response("/api/events", &shared, &conn, &uptime);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value[0]["title"], "title");
        assert_eq!(response("/api/unknown", &shared, &conn, &uptime).0, 404);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn uptime_persistence_and_invalid_data() {
        let path = std::env::temp_dir().join(format!(
            "eternity-uptime-{}-{}.txt",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let temp = path.with_extension("tmp");
        let uptime = Uptime {
            previous_nanos: 123,
            started: Instant::now() - Duration::from_millis(1500),
        };
        let cal = [3; 8];
        let current = BigUint::from_u128(42);
        save_state_to(&path, &temp, &cal, 7, &current, &uptime).unwrap();
        let bytes = fs::read(&path).unwrap();
        let (loaded_cal, iter, loaded_current, saved) =
            read_state(&bytes[..], bytes.len() as u64).unwrap();
        assert_eq!(loaded_cal, cal);
        assert_eq!(iter, 7);
        assert!(loaded_current == current);
        assert!(saved >= 1_500_000_123);
        let restored = Uptime {
            previous_nanos: saved,
            started: Instant::now(),
        };
        save_state_to(&path, &temp, &cal, 7, &current, &restored).unwrap();
        let bytes = fs::read(&path).unwrap();
        let (_, _, _, saved_again) = read_state(&bytes[..], bytes.len() as u64).unwrap();
        assert!(saved_again >= saved);
        assert!(read_state(&bytes[..bytes.len() - 1], (bytes.len() - 1) as u64).is_err());
        fs::remove_file(path).unwrap();
    }
}

impl Ord for BigUint {
    fn cmp(&self, other: &Self) -> Ordering {
        self.len.cmp(&other.len).then_with(|| {
            self.as_slice()
                .iter()
                .rev()
                .cmp(other.as_slice().iter().rev())
        })
    }
}

impl PartialOrd for BigUint {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl BigUint {
    fn from_limbs(values: &[u64]) -> Self {
        assert!(!values.is_empty() && values.len() <= MAX_LIMBS);
        let mut limbs = [0; MAX_LIMBS];
        limbs[..values.len()].copy_from_slice(values);
        Self {
            limbs,
            len: values.len(),
        }
    }

    fn as_slice(&self) -> &[u64] {
        &self.limbs[..self.len]
    }

    fn copy_from(&mut self, other: &Self) {
        self.limbs[..other.len].copy_from_slice(other.as_slice());
        self.len = other.len;
    }

    fn from_u128(val: u128) -> Self {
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
    fn is_even(&self) -> bool {
        self.limbs[0] & 1 == 0
    }

    fn trailing_zeros(&self) -> u32 {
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
    fn increment(&mut self) {
        for limb in &mut self.limbs[..self.len] {
            let (next, overflow) = limb.overflowing_add(1);
            *limb = next;
            if !overflow {
                return;
            }
        }
        if self.len < MAX_LIMBS {
            self.limbs[self.len] = 1;
            self.len += 1;
        }
    }

    fn add_small(&mut self, value: u128) -> Result<(), ArithmeticError> {
        if self.len == MAX_LIMBS {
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
        while add != 0 && self.len < MAX_LIMBS {
            self.limbs[self.len] = add as u64;
            self.len += 1;
            add >>= 64;
        }
        debug_assert_eq!(add, 0);
        Ok(())
    }

    #[cfg(test)]
    fn div_by_2(&mut self) {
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

    fn shr(&mut self, bits: u32) {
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

    fn mul_3_add_1(&mut self) -> Result<(), ArithmeticError> {
        let mut carry = 1u128;
        for limb in &mut self.limbs[..self.len] {
            let value = *limb as u128 * 3 + carry;
            *limb = value as u64;
            carry = value >> 64;
        }
        if carry > 0 {
            if self.len == MAX_LIMBS {
                return Err(ArithmeticError::Overflow);
            }
            self.limbs[self.len] = carry as u64;
            self.len += 1;
        }
        Ok(())
    }

    fn display(&self) -> String {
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

#[inline(always)]
fn step(n: &mut BigUint) -> Result<u32, ArithmeticError> {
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

fn collatz_converges(
    start: &BigUint,
    checkpoint: &mut BigUint,
    hare: &mut BigUint,
    detection_after: u64,
) -> Result<bool, ArithmeticError> {
    if start.is_one() || start.is_even() {
        return Ok(true);
    }

    hare.copy_from(start);
    let mut power = 1u64;
    let mut cycle_length = 0u64;
    let mut detecting = false;
    let mut classical_steps = 0u64;

    loop {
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

fn advance_calendar(cal: &mut [u128; 8]) {
    for level in cal {
        if *level < u128::MAX - 1 {
            *level += 1;
            break;
        }
        *level = 0;
    }
}

fn sieve_candidates() -> &'static [u32] {
    SIEVE_CANDIDATES.get_or_init(|| load_or_generate_sieve_candidates())
}

fn load_or_generate_sieve_candidates() -> Box<[u32]> {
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
    let candidates = generate_sieve_candidates(SIEVE_BITS).into_boxed_slice();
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

fn generate_sieve_candidates(sieve_bits: usize) -> Vec<u32> {
    let sieve_size = 1usize << sieve_bits;
    let mut candidates = Vec::with_capacity(sieve_size / 16);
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
            if value < residue as u128 && 3u128.pow(odd_steps) < (1u128 << (step_index + 1)) {
                is_candidate = false;
                break;
            }
        }
        if is_candidate {
            candidates.push(residue as u32);
        }
    }
    assert!(!candidates.is_empty());
    candidates
}

fn load_sieve_cache(path: &Path, sieve_bits: usize) -> Option<Box<[u32]>> {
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
    let Some(expected_len) = count
        .checked_mul(4)
        .and_then(|size| size.checked_add(SIEVE_CACHE_HEADER_SIZE))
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

    let mut candidates = Vec::with_capacity(count as usize);
    let mut chunk = [0u8; 16 * 1024];
    let mut remaining = count;
    while remaining > 0 {
        let values = remaining.min((chunk.len() / 4) as u64) as usize;
        if let Err(error) = reader.read_exact(&mut chunk[..values * 4]) {
            eprintln!(
                "Warning: cannot read sieve cache {}: {error}",
                path.display()
            );
            return None;
        }
        for bytes in chunk[..values * 4].chunks_exact(4) {
            candidates.push(u32::from_le_bytes(bytes.try_into().unwrap()));
        }
        remaining -= values as u64;
    }
    let sieve_size = 1u64 << sieve_bits;
    if candidates.is_empty()
        || candidates.windows(2).any(|pair| pair[0] >= pair[1])
        || candidates
            .iter()
            .any(|&value| value as u64 >= sieve_size || value & 3 != 3)
    {
        eprintln!(
            "Warning: invalid sieve cache {}, rebuilding",
            path.display()
        );
        return None;
    }
    Some(candidates.into_boxed_slice())
}

fn save_sieve_cache_atomic(
    path: &Path,
    temp_path: &Path,
    sieve_bits: usize,
    candidates: &[u32],
) -> io::Result<()> {
    let mut file = File::create(temp_path)?;
    file.write_all(&SIEVE_CACHE_MAGIC)?;
    file.write_all(&SIEVE_CACHE_VERSION.to_le_bytes())?;
    file.write_all(&(sieve_bits as u32).to_le_bytes())?;
    file.write_all(&(candidates.len() as u64).to_le_bytes())?;
    let mut chunk = Vec::with_capacity(16 * 1024);
    for values in candidates.chunks(4 * 1024) {
        chunk.clear();
        for value in values {
            chunk.extend_from_slice(&value.to_le_bytes());
        }
        file.write_all(&chunk)?;
    }
    file.sync_all()?;
    fs::rename(temp_path, path)
}

// Even numbers reach n/2; 4k+1 > 1 reaches 3k+1 < 4k+1.
// Both therefore depend only on previously processed positive numbers.
fn process_batch(
    cal: &mut [u128; 8],
    iter: &mut u128,
    current: &mut BigUint,
    sieve: &mut SieveCursor,
    mut check: impl FnMut(&BigUint) -> Result<bool, ArithmeticError>,
) -> Result<Option<(u128, bool)>, ArithmeticError> {
    let residue = (current.limbs[0] as usize) & (SIEVE_SIZE - 1);
    let distance = sieve.distance(residue);
    let count = if distance > 0 {
        distance as u128
    } else {
        sieve.advance();
        if residue & 3 == 3 && !check(current)? {
            return Ok(None);
        }
        1
    };
    let count = count.min(u128::MAX - *iter);
    current.add_small(count)?;
    *iter += count;
    let tick = *iter == u128::MAX;
    if tick {
        *iter = 0;
        advance_calendar(cal);
    }
    Ok(Some((count, tick)))
}

/// Atomically saves state to a binary file.
fn save_state(cal: &[u128; 8], iter: u128, current: &BigUint, uptime: &Uptime) -> io::Result<()> {
    save_state_to(
        Path::new(STATE_FILE),
        Path::new(TEMP_FILE),
        cal,
        iter,
        current,
        uptime,
    )
}

fn save_state_to(
    path: &Path,
    temp: &Path,
    cal: &[u128; 8],
    iter: u128,
    current: &BigUint,
    uptime: &Uptime,
) -> io::Result<()> {
    let nanos = uptime.nanos()?;
    let mut file = File::create(temp)?;
    write_state(&mut file, cal, iter, current, nanos)?;
    file.sync_all()?;
    fs::rename(temp, path)?;
    Ok(())
}

fn write_state(
    mut file: impl Write,
    cal: &[u128; 8],
    iter: u128,
    current: &BigUint,
    uptime_nanos: u128,
) -> io::Result<()> {
    file.write_all(&STATE_MARKER)?;
    file.write_all(&[STATE_VERSION])?;
    for &val in cal {
        file.write_all(&val.to_le_bytes())?;
    }
    // Save progress within the current second.
    file.write_all(&iter.to_le_bytes())?;

    // Save the BigUint limb count and limbs.
    let len = current.len as u64;
    file.write_all(&len.to_le_bytes())?;
    for &limb in current.as_slice() {
        file.write_all(&limb.to_le_bytes())?;
    }
    file.write_all(&uptime_nanos.to_le_bytes())?;

    Ok(())
}

/// Loads state from disk when the state file exists.
fn load_state() -> io::Result<Option<SavedState>> {
    let file = match File::open(STATE_FILE) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let size = file.metadata()?.len();
    read_state(file, size).map(Some)
}

fn read_state(mut file: impl Read, size: u64) -> io::Result<SavedState> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid saved state");
    let mut buf16 = [0u8; 16];
    let mut buf8 = [0u8; 8];

    file.read_exact(&mut buf16)?;
    if buf16 != STATE_MARKER {
        return Err(invalid());
    }
    let mut version = [0u8; 1];
    file.read_exact(&mut version)?;
    if version[0] != STATE_VERSION {
        return Err(invalid());
    }
    let mut cal = [0u128; 8];
    for item in &mut cal {
        file.read_exact(&mut buf16)?;
        *item = u128::from_le_bytes(buf16);
        if *item > u128::MAX - 1 {
            return Err(invalid());
        }
    }

    file.read_exact(&mut buf16)?;
    let iter = u128::from_le_bytes(buf16);

    file.read_exact(&mut buf8)?;
    let len = u64::from_le_bytes(buf8);
    if len == 0 {
        return Err(invalid());
    }

    let remaining = size
        .checked_sub(17 + 8 * 16 + 24 + 16)
        .ok_or_else(invalid)?;
    if remaining != len.checked_mul(8).ok_or_else(invalid)? || iter == u128::MAX {
        return Err(invalid());
    }
    let len = usize::try_from(len).map_err(|_| invalid())?;
    if len > MAX_LIMBS {
        return Err(invalid());
    }
    let mut limbs = [0; MAX_LIMBS];
    let mut limb_buf = [0u8; 8];
    for limb in &mut limbs[..len] {
        file.read_exact(&mut limb_buf)?;
        *limb = u64::from_le_bytes(limb_buf);
    }

    if limbs[len - 1] == 0 {
        return Err(invalid());
    }
    file.read_exact(&mut buf16)?;
    let uptime = u128::from_le_bytes(buf16);
    Ok((cal, iter, BigUint { limbs, len }, uptime))
}

#[derive(Clone, Serialize)]
struct Snapshot {
    instance_id: String,
    sequence: u64,
    current_number: String,
    calendar: [String; 8],
    progress: String,
    speed: f64,
    running: bool,
}

impl Snapshot {
    fn new(cal: &[u128; 8], iter: u128, current: &BigUint) -> Self {
        Self {
            instance_id: format!(
                "{}-{}",
                std::process::id(),
                chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
            ),
            sequence: 0,
            current_number: current.display(),
            calendar: cal.map(|n| n.to_string()),
            progress: iter.to_string(),
            speed: 0.0,
            running: true,
        }
    }
    fn update(
        &mut self,
        cal: &[u128; 8],
        iter: u128,
        current: &BigUint,
        speed: f64,
        running: bool,
    ) {
        self.sequence = self.sequence.wrapping_add(1);
        self.current_number = current.display();
        self.calendar = cal.map(|n| n.to_string());
        self.progress = iter.to_string();
        self.speed = speed;
        self.running = running;
    }
}

#[derive(Serialize)]
struct Event {
    id: i64,
    title: String,
    description: String,
    start_time: String,
    end_time: String,
    display_order: i64,
}

fn init_db(path: &str) -> rusqlite::Result<()> {
    rusqlite::Connection::open(path)?.execute_batch("CREATE TABLE IF NOT EXISTS events (id INTEGER PRIMARY KEY, title TEXT NOT NULL, description TEXT NOT NULL, start_time TEXT NOT NULL, end_time TEXT NOT NULL, display_order INTEGER NOT NULL);")
}

fn events(conn: &Arc<std::sync::Mutex<rusqlite::Connection>>) -> rusqlite::Result<Vec<Event>> {
    let conn = conn.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
    let mut stmt = conn.prepare("SELECT id, title, description, start_time, end_time, display_order FROM events ORDER BY display_order, id")?;
    let rows = stmt.query_map([], |r| {
        Ok(Event {
            id: r.get(0)?,
            title: r.get(1)?,
            description: r.get(2)?,
            start_time: r.get(3)?,
            end_time: r.get(4)?,
            display_order: r.get(5)?,
        })
    })?;
    rows.collect()
}

fn response(
    path: &str,
    snapshot: &Arc<RwLock<Snapshot>>,
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    uptime: &Uptime,
) -> (u16, &'static str, Vec<u8>) {
    let json = |value: serde_json::Value| {
        (
            200,
            "application/json; charset=utf-8",
            serde_json::to_vec(&value).unwrap(),
        )
    };
    match path.split('?').next().unwrap_or("") {
        "/api/state" => {
            let state = snapshot.read().unwrap().clone();
            let now = chrono::Utc::now();
            let mut value = serde_json::to_value(state).unwrap();
            let nanos = match uptime.nanos() {
                Ok(nanos) => nanos,
                Err(error) => {
                    eprintln!("[ERROR] Reading uptime: {error}");
                    return (500, "text/plain; charset=utf-8", b"Uptime error".to_vec());
                }
            };
            value["total_uptime_seconds"] = (nanos / 1_000_000_000).to_string().into();
            value["utc"] = now
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                .into();
            value["unix_seconds"] = now.timestamp().into();
            json(value)
        }
        "/api/events" => match events(db) {
            Ok(items) => json(serde_json::to_value(items).unwrap()),
            Err(error) => {
                eprintln!("[ERROR] SQLite: {error}");
                (500, "text/plain; charset=utf-8", b"Database error".to_vec())
            }
        },
        "/api/config" => json(
            serde_json::json!({"source_url": std::env::var("SOURCE_URL").unwrap_or_default(), "repository_url": std::env::var("REPOSITORY_URL").unwrap_or_default()}),
        ),
        path if path.starts_with("/api/") => {
            (404, "text/plain; charset=utf-8", b"Not found".to_vec())
        }
        path => {
            let relative = if path == "/" {
                Path::new("index.html").to_path_buf()
            } else {
                let request_path = path.strip_prefix('/').unwrap_or(path);
                let mut relative = Path::new("").to_path_buf();
                for component in Path::new(request_path).components() {
                    match component {
                        Component::Normal(part) => relative.push(part),
                        _ => return (404, "text/plain; charset=utf-8", b"Not found".to_vec()),
                    }
                }
                relative
            };
            if relative.as_os_str().is_empty() {
                return (404, "text/plain", b"Not found".to_vec());
            }
            let file = ["web/dist", "web"]
                .iter()
                .find_map(|root| fs::read(Path::new(root).join(&relative)).ok());
            match file {
                Some(data) => (
                    200,
                    match relative.extension().and_then(|s| s.to_str()).unwrap_or("") {
                        "html" => "text/html; charset=utf-8",
                        "js" => "text/javascript; charset=utf-8",
                        "css" => "text/css; charset=utf-8",
                        "svg" => "image/svg+xml",
                        "png" => "image/png",
                        "ico" => "image/x-icon",
                        "woff2" => "font/woff2",
                        _ => "application/octet-stream",
                    },
                    data,
                ),
                None => (404, "text/plain; charset=utf-8", b"Not found".to_vec()),
            }
        }
    }
}

fn serve(
    server: Server,
    snapshot: Arc<RwLock<Snapshot>>,
    db: Arc<std::sync::Mutex<rusqlite::Connection>>,
    uptime: Arc<Uptime>,
) {
    for request in server.incoming_requests() {
        let (status, content_type, body) = if request.method() == &tiny_http::Method::Get {
            response(request.url(), &snapshot, &db, &uptime)
        } else {
            (405, "text/plain", b"Method not allowed".to_vec())
        };
        let header = Header::from_bytes("Content-Type", content_type).unwrap();
        let _ = request.respond(
            Response::from_data(body)
                .with_status_code(StatusCode(status))
                .with_header(header),
        );
    }
}

fn main() {
    let started = Instant::now();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open("eternity_state.lock")
        .expect("Cannot open state lock");
    lock.try_lock_exclusive()
        .expect("Another process owns the state file");
    let db_path =
        std::env::var("DATABASE_PATH").unwrap_or_else(|_| "eternity_events.sqlite3".into());
    init_db(&db_path).expect("Cannot initialize SQLite database");
    let db = Arc::new(std::sync::Mutex::new(
        rusqlite::Connection::open(&db_path).expect("Cannot open SQLite database"),
    ));
    let address = std::env::var("LISTEN_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let server =
        Server::http(&address).unwrap_or_else(|e| panic!("Cannot listen on {address}: {e}"));
    let (mut cal, mut start_iter, mut current, previous_nanos) =
        match load_state().expect("Cannot safely load saved state") {
            Some(state) => {
                println!(
                    "[INFO] Loaded saved state at number: {}\n",
                    state.2.display()
                );
                state
            }
            None => {
                println!("[INFO] No save file found. Starting from the beginning.\n");
                ([0u128; 8], 0u128, BigUint::from_u128(1), 0)
            }
        };

    let uptime = Arc::new(Uptime {
        previous_nanos,
        started,
    });
    let snapshot = Arc::new(RwLock::new(Snapshot::new(&cal, start_iter, &current)));
    let server_snapshot = Arc::clone(&snapshot);
    let server_uptime = Arc::clone(&uptime);
    std::thread::spawn(move || serve(server, server_snapshot, db, server_uptime));
    println!("[INFO] HTTP: http://{address}");

    let mut checkpoint = BigUint::from_u128(1);
    let mut hare = BigUint::from_u128(1);
    let mut sieve = SieveCursor::new(current.limbs[0] as usize & (SIEVE_SIZE - 1));
    print!("[SPEED] 0 numbers/s");
    let _ = io::stdout().flush();

    let frame_duration = Duration::from_millis(100);
    let save_interval = Duration::from_secs(5);

    let mut last_frame = Instant::now();
    let mut last_save = Instant::now();
    let mut checks_since_frame: u128 = 0;
    let mut batches_since_poll = 0u16;

    loop {
        if batches_since_poll == 0 {
            let now = Instant::now();

            // Publish the snapshot and measured speed.
            let elapsed_frame = now.duration_since(last_frame);
            if elapsed_frame >= frame_duration {
                let speed = (checks_since_frame as f64 / elapsed_frame.as_secs_f64()) / 1_000_000.0;
                print!("\r[SPEED] {:.0} numbers/s", speed * 1_000_000.0);
                let _ = io::stdout().flush();
                snapshot.write().unwrap().update(
                    &cal,
                    start_iter,
                    &current,
                    speed * 1_000_000.0,
                    true,
                );
                last_frame = now;
                checks_since_frame = 0;
            }

            // Save state every five seconds.
            if now.duration_since(last_save) >= save_interval {
                if let Err(e) = save_state(&cal, start_iter, &current, &uptime) {
                    eprintln!("[ERROR] Saving state: {e}");
                }
                last_save = now;
            }
        }

        let result = process_batch(
            &mut cal,
            &mut start_iter,
            &mut current,
            &mut sieve,
            |number| collatz_converges(number, &mut checkpoint, &mut hare, CYCLE_DETECTION_AFTER),
        );
        let (processed, tick) = match result {
            Ok(Some(result)) => result,
            Err(ArithmeticError::Overflow) => {
                if let Err(e) = save_state(&cal, start_iter, &current, &uptime) {
                    eprintln!("[ERROR] Saving state: {e}");
                }
                snapshot
                    .write()
                    .unwrap()
                    .update(&cal, start_iter, &current, 0.0, false);
                println!(
                    "\n[STOP] NUMBER SIZE LIMIT EXCEEDED ({} BITS): {}",
                    MAX_LIMBS * 64,
                    current.display()
                );
                println!("\r[SPEED] 0 numbers/s");
                break;
            }
            Ok(None) => {
                if let Err(e) = save_state(&cal, start_iter, &current, &uptime) {
                    eprintln!("[ERROR] Saving state: {e}");
                }
                snapshot
                    .write()
                    .unwrap()
                    .update(&cal, start_iter, &current, 0.0, false);
                println!(
                    "\n[STOP] COUNTEREXAMPLE FOUND (NONTRIVIAL CYCLE): {}",
                    current.display()
                );
                println!("\r[SPEED] 0 numbers/s");
                break;
            }
        };
        checks_since_frame = checks_since_frame.saturating_add(processed);
        batches_since_poll = (batches_since_poll + 1) & 0xFFF;
        if tick && let Err(e) = save_state(&cal, start_iter, &current, &uptime) {
            eprintln!("[ERROR] Saving state: {e}");
        }
    }
}
