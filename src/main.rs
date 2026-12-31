// SPDX-License-Identifier: AGPL-3.0-only

use fs2::FileExt;
use pbkdf2::pbkdf2_hmac;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tiny_http::{Header, Response, Server, StatusCode};

mod collatz;
use collatz::{
    ArithmeticError, BigUint, CYCLE_DETECTION_AFTER, MAX_LIMBS, SIEVE_SIZE, SieveCursor,
    collatz_converges, process_batch,
};
#[cfg(test)]
use collatz::{
    POW3, SIEVE_BITS, SIEVE_CACHE_HEADER_SIZE, advance_calendar, generate_sieve_candidates,
    load_sieve_cache, save_sieve_cache_atomic, sieve_candidates, sieve_precomputation, step,
};

const STATE_FILE: &str = "eternity_state.bin";
const TEMP_FILE: &str = "eternity_state.tmp";
const STATE_MARKER: [u8; 16] = [0xff; 16];
const STATE_VERSION: u8 = 1;
static COMMENT_ID: AtomicU64 = AtomicU64::new(0);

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

type SavedState = ([u128; 8], u128, BigUint, u128);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn security_helpers_reject_wrong_credentials_and_foreign_origin() {
        let salt = [7u8; 16];
        let expected = password_hash("correct horse", &salt);
        assert!(password_matches("correct horse", &salt, &expected));
        assert!(!password_matches("wrong horse", &salt, &expected));

        let host = Header::from_bytes("Host", "calendar.test").unwrap();
        let same_origin = Header::from_bytes("Origin", "https://calendar.test").unwrap();
        let foreign_origin = Header::from_bytes("Origin", "https://attacker.test").unwrap();
        assert!(origin_matches_host(&[host.clone(), same_origin]));
        assert!(!origin_matches_host(&[host.clone(), foreign_origin]));
        assert!(!origin_matches_host(&[host]));
    }

    #[test]
    fn guest_comment_limit_is_reserved_before_insert() {
        let db = Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open_in_memory().unwrap(),
        ));
        db.lock()
            .unwrap()
            .execute_batch(
                "CREATE TABLE guest_comments (ip TEXT NOT NULL, created_at INTEGER NOT NULL);",
            )
            .unwrap();
        for n in 0..10 {
            assert!(reserve_guest_comment(&db, "192.0.2.1", 1000 + n));
        }
        assert!(!reserve_guest_comment(&db, "192.0.2.1", 1010));
        assert!(reserve_guest_comment(&db, "192.0.2.2", 1010));
        assert!(reserve_guest_comment(&db, "192.0.2.1", 4601));
    }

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
    fn sieve_jump_matches_32_classic_steps() {
        const TEST_BITS: usize = 32;
        let candidates = sieve_candidates();
        for index in (0..candidates.len()).step_by(4093) {
            let residue = candidates.residues[index] as usize;
            let (odd_steps, value) = candidates.precomputed(index);
            let multiplier = POW3[odd_steps as usize];
            for quotient in [0u128, 1, 7, u64::MAX as u128] {
                let start = BigUint::from_u128((quotient << TEST_BITS) | residue as u128);
                let mut jumped = BigUint::from_limbs(start.as_slice());
                jumped.shr(TEST_BITS as u32);
                jumped.mul_add_small(multiplier, value).unwrap();
                let mut classic = BigUint::from_limbs(start.as_slice());
                for _ in 0..TEST_BITS {
                    if classic.is_even() {
                        classic.div_by_2();
                    } else {
                        classic.mul_3_add_1().unwrap();
                        classic.div_by_2();
                    }
                }
                assert_eq!(jumped, classic, "residue={residue}, quotient={quotient}");
            }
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
                    sieve_precomputation((n as usize) & (SIEVE_SIZE - 1)),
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
                    let (count, tick) = process_batch(
                        &mut cal,
                        &mut iter,
                        &mut current,
                        &mut sieve,
                        |n, precalc| {
                            collatz_converges(
                                n,
                                precalc,
                                &mut checkpoint,
                                &mut hare,
                                CYCLE_DETECTION_AFTER,
                            )
                        },
                    )
                    .unwrap()
                    .unwrap();
                    let mut ref_tick = false;
                    for _ in 0..count {
                        assert!(
                            collatz_converges(
                                &reference,
                                sieve_precomputation(
                                    (reference.limbs[0] as usize) & (SIEVE_SIZE - 1)
                                ),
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
                if value < residue as u128
                    && (POW3[odd_steps as usize] as u128) < (1u128 << (step_index + 1))
                {
                    covered = true;
                    break;
                }
            }
            assert_eq!(
                candidates.residues.binary_search(&(residue as u32)).is_ok(),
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
        let candidates = generate_sieve_candidates(8);

        save_sieve_cache_atomic(&path, &temp_path, 8, &candidates).unwrap();
        assert_eq!(load_sieve_cache(&path, 8).as_ref(), Some(&candidates));
        assert!(load_sieve_cache(&path, 7).is_none());

        let mut bad_precomputation = fs::read(&path).unwrap();
        bad_precomputation[SIEVE_CACHE_HEADER_SIZE as usize + 4] ^= 1;
        fs::write(&path, bad_precomputation).unwrap();
        assert!(load_sieve_cache(&path, 8).is_none());

        fs::write(&path, b"ETRSIEVE\x01").unwrap();
        assert!(load_sieve_cache(&path, 8).is_none());

        let _ = fs::remove_file(path);
        let _ = fs::remove_file(temp_path);
    }

    #[test]
    fn candidate_cursor_matches_candidate_distances() {
        let candidates = sieve_candidates();
        for index in 0..candidates.len() {
            let residue = candidates.residues[index] as usize;
            let mut cursor = SieveCursor { candidates, index };
            assert_eq!(cursor.distance(residue), 0);
            cursor.advance();
            let next_residue = candidates.residues[cursor.index] as usize;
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
                let result =
                    process_batch(&mut cal, &mut iter, &mut current, &mut sieve, |n, _| {
                        Ok(n.limbs[0] != 7)
                    })
                    .unwrap();
                let loaded_result = process_batch(
                    &mut loaded_cal,
                    &mut loaded_iter,
                    &mut loaded_current,
                    &mut loaded_sieve,
                    |n, _| Ok(n.limbs[0] != 7),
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
        let result = process_batch(&mut cal, &mut iter, &mut current, &mut sieve, |_, _| {
            Ok(true)
        });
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
        let comments = Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open_in_memory().unwrap(),
        ));
        comments.lock().unwrap().execute_batch("CREATE TABLE comments (id TEXT PRIMARY KEY, parent_id TEXT, nickname TEXT NOT NULL, message TEXT NOT NULL, eternity_date TEXT NOT NULL, utc_date TEXT NOT NULL, owner_account_id INTEGER); CREATE TABLE comment_votes (comment_id TEXT NOT NULL, voter_key TEXT NOT NULL, direction INTEGER NOT NULL, PRIMARY KEY(comment_id, voter_key)); CREATE TABLE accounts (id INTEGER PRIMARY KEY, nickname TEXT NOT NULL, password_salt TEXT NOT NULL, password_hash TEXT NOT NULL); CREATE TABLE account_sessions (token_hash TEXT PRIMARY KEY, account_id INTEGER NOT NULL, expires_at INTEGER NOT NULL); CREATE TABLE guest_comments (ip TEXT NOT NULL, created_at INTEGER NOT NULL);").unwrap();
        let (status, _, body) = response("/api/state", &shared, &conn, &comments, &uptime);
        assert_eq!(status, 200);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["current_number"], "1");
        assert_eq!(value["total_uptime_seconds"], "9007199254740993");
        assert_eq!(value["calendar"].as_array().unwrap().len(), 8);
        assert!(value["unix_seconds"].is_number());
        assert!(value["utc"].as_str().unwrap().ends_with('Z'));
        let (_, _, body) = response("/api/events", &shared, &conn, &comments, &uptime);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value[0]["title"], "title");
        assert_eq!(
            response("/api/unknown", &shared, &conn, &comments, &uptime).0,
            404
        );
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
    let len = current.len() as u64;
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

#[derive(Clone, Serialize, Deserialize)]
struct Snapshot {
    instance_id: String,
    sequence: u64,
    current_number: String,
    calendar: [String; 8],
    progress: String,
    speed: f64,
    running: bool,
}

#[derive(Serialize, Deserialize)]
struct CheckerUpdate {
    snapshot: Snapshot,
    uptime_nanos: u128,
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

#[derive(Clone, Serialize, Deserialize)]
struct Comment {
    id: String,
    parent_id: Option<String>,
    nickname: String,
    message: String,
    eternity_date: String,
    utc_date: String,
    upvotes: i64,
    downvotes: i64,
    #[serde(skip)]
    owner_account_id: Option<i64>,
}

#[derive(Deserialize)]
struct CommentInput {
    parent_id: Option<String>,
    message: String,
}

#[derive(Deserialize)]
struct AccountInput {
    nickname: String,
    password: String,
}

#[derive(Deserialize)]
struct PasswordInput {
    password: String,
}

#[derive(Deserialize)]
struct ChangePasswordInput {
    current_password: String,
    new_password: String,
}

fn random_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn password_hash(password: &str, salt: &[u8]) -> String {
    let mut hash = [0u8; 32];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, 210_000, &mut hash);
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn password_matches(password: &str, salt: &[u8], expected: &str) -> bool {
    let actual = password_hash(password, salt);
    actual.as_bytes().ct_eq(expected.as_bytes()).into()
}

fn origin_matches_host(headers: &[tiny_http::Header]) -> bool {
    let origin = headers
        .iter()
        .find(|header| header.field.equiv("Origin"))
        .map(|header| header.value.as_str());
    let Some(origin) = origin else { return false };
    let Some(host) = headers
        .iter()
        .find(|header| header.field.equiv("Host"))
        .map(|header| header.value.as_str())
    else {
        return false;
    };
    origin
        .split_once("://")
        .is_some_and(|(_, authority)| authority.trim_end_matches('/').eq_ignore_ascii_case(host))
}

fn check_account_attempt(db: &Arc<std::sync::Mutex<rusqlite::Connection>>, ip: &str) -> bool {
    let now = chrono::Utc::now().timestamp();
    let Ok(conn) = db.lock() else {
        return false;
    };
    let _ = conn.execute(
        "DELETE FROM account_attempts WHERE attempted_at <= ?1",
        [now - 3600],
    );
    let count = conn
        .query_row(
            "SELECT COUNT(*) FROM account_attempts WHERE ip = ?1 AND attempted_at > ?2",
            rusqlite::params![ip, now - 3600],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(100);
    if count >= 20 {
        return false;
    }
    conn.execute(
        "INSERT INTO account_attempts (ip, attempted_at) VALUES (?1, ?2)",
        rusqlite::params![ip, now],
    )
    .is_ok()
}

fn reserve_guest_comment(
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    ip: &str,
    now: i64,
) -> bool {
    let Ok(conn) = db.lock() else {
        return false;
    };
    if conn
        .execute(
            "DELETE FROM guest_comments WHERE created_at <= ?1",
            [now - 3600],
        )
        .is_err()
    {
        return false;
    }
    let count = conn
        .query_row(
            "SELECT COUNT(*) FROM guest_comments WHERE ip = ?1 AND created_at > ?2",
            rusqlite::params![ip, now - 3600],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(10);
    if count >= 10 {
        return false;
    }
    conn.execute(
        "INSERT INTO guest_comments (ip, created_at) VALUES (?1, ?2)",
        rusqlite::params![ip, now],
    )
    .is_ok()
}

fn cookie_value(headers: &[tiny_http::Header], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|header| header.field.equiv("Cookie"))?
        .value
        .as_str()
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then(|| value.to_string()))
}

fn session_account(
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    headers: &[tiny_http::Header],
) -> rusqlite::Result<Option<(i64, String)>> {
    let Some(token) = cookie_value(headers, "eternity_session") else {
        return Ok(None);
    };
    let token_hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    let conn = db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
    conn.query_row(
        "SELECT a.id, a.nickname FROM account_sessions s JOIN accounts a ON a.id = s.account_id WHERE s.token_hash = ?1 AND s.expires_at > ?2",
        rusqlite::params![token_hash, chrono::Utc::now().timestamp()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

fn create_session(
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    account_id: i64,
) -> rusqlite::Result<String> {
    let token = random_token().map_err(|_| rusqlite::Error::InvalidQuery)?;
    let token_hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    let conn = db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
    conn.execute(
        "INSERT INTO account_sessions (token_hash, account_id, expires_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![
            token_hash,
            account_id,
            chrono::Utc::now().timestamp() + 60 * 60 * 24 * 30
        ],
    )?;
    Ok(token)
}

fn session_cookie(token: &str, max_age: i64) -> String {
    let secure = if std::env::var("SECURE_COOKIES").as_deref() == Ok("0") {
        ""
    } else {
        "; Secure"
    };
    format!("eternity_session={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}")
}

#[derive(Deserialize)]
struct VoteInput {
    comment_id: String,
    #[serde(default)]
    voter_key: String,
    direction: i8,
}

fn list_comments(
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
) -> rusqlite::Result<Vec<Comment>> {
    let conn = db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
    let mut stmt = conn.prepare("SELECT c.id, c.parent_id, c.nickname, c.message, c.eternity_date, c.utc_date, COUNT(CASE WHEN v.direction = 1 THEN 1 END), COUNT(CASE WHEN v.direction = -1 THEN 1 END), c.owner_account_id FROM comments c LEFT JOIN comment_votes v ON v.comment_id = c.id GROUP BY c.id ORDER BY c.id")?;
    let rows = stmt.query_map([], |row| {
        Ok(Comment {
            id: row.get(0)?,
            parent_id: row.get(1)?,
            nickname: row.get(2)?,
            message: row.get(3)?,
            eternity_date: row.get(4)?,
            utc_date: row.get(5)?,
            upvotes: row.get(6)?,
            downvotes: row.get(7)?,
            owner_account_id: row.get(8)?,
        })
    })?;
    rows.collect()
}

fn save_vote(
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    vote: &VoteInput,
) -> rusqlite::Result<()> {
    let conn = db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
    conn.execute("INSERT INTO comment_votes (comment_id, voter_key, direction) VALUES (?1, ?2, ?3) ON CONFLICT(comment_id, voter_key) DO UPDATE SET direction = excluded.direction", rusqlite::params![vote.comment_id, vote.voter_key, vote.direction])?;
    Ok(())
}

fn save_comment(
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    comment: &Comment,
) -> rusqlite::Result<()> {
    let conn = db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
    conn.execute(
        "INSERT INTO comments (id, parent_id, nickname, message, eternity_date, utc_date, owner_account_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![comment.id, comment.parent_id, comment.nickname, comment.message, comment.eternity_date, comment.utc_date, comment.owner_account_id],
    )?;
    Ok(())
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
    comments_db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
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
        "/api/comments" => match list_comments(comments_db) {
            Ok(items) => json(serde_json::to_value(items).unwrap()),
            Err(error) => {
                eprintln!("[ERROR] Comments SQLite: {error}");
                (500, "text/plain; charset=utf-8", b"Database error".to_vec())
            }
        },
        path if path.starts_with("/api/comments/") && path.ends_with("/vote") => (
            405,
            "text/plain; charset=utf-8",
            b"Method not allowed".to_vec(),
        ),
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
    comments_db: Arc<std::sync::Mutex<rusqlite::Connection>>,
    uptime: Arc<Uptime>,
) {
    let (sender, receiver) = std::sync::mpsc::sync_channel(64);
    let acceptor = std::thread::spawn(move || {
        for request in server.incoming_requests() {
            if sender.send(request).is_err() {
                break;
            }
        }
    });
    let requests = Arc::new(std::sync::Mutex::new(receiver));
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4)
        .clamp(4, 32);
    let mut threads = Vec::with_capacity(workers);
    for _ in 0..workers {
        let requests = Arc::clone(&requests);
        let snapshot = Arc::clone(&snapshot);
        let db = Arc::clone(&db);
        let comments_db = Arc::clone(&comments_db);
        let uptime = Arc::clone(&uptime);
        threads.push(std::thread::spawn(move || loop {
            let request = requests.lock().unwrap().recv();
            let Ok(request) = request else { break };
            handle_request(request, &snapshot, &db, &comments_db, &uptime);
        }));
    }
    for thread in threads {
        let _ = thread.join();
    }
    let _ = acceptor.join();
}

fn handle_request(
    mut request: tiny_http::Request,
    snapshot: &Arc<RwLock<Snapshot>>,
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    comments_db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    uptime: &Uptime,
) {
        let method = request.method().clone();
        let url = request.url().to_string();
        let account = session_account(&comments_db, request.headers())
            .ok()
            .flatten();
        let mut set_cookie = None;
        let (status, content_type, body) = if method == tiny_http::Method::Get {
            if url.split('?').next() == Some("/api/account") {
                (200, "application/json; charset=utf-8", serde_json::to_vec(&serde_json::json!({"nickname": account.as_ref().map(|(_, nickname)| nickname)})).unwrap())
            } else {
                response(&url, &snapshot, &db, &comments_db, &uptime)
            }
        } else if method == tiny_http::Method::Post
            && (url == "/api/account/register" || url == "/api/account/login")
        {
            let ip = request
                .remote_addr()
                .map(|addr| addr.ip().to_string())
                .unwrap_or_else(|| "unknown".into());
            if !origin_matches_host(request.headers()) {
                (
                    403,
                    "application/json; charset=utf-8",
                    b"{\"error\":\"invalid_origin\"}".to_vec(),
                )
            } else if !check_account_attempt(&comments_db, &ip) {
                (
                    429,
                    "application/json; charset=utf-8",
                    b"{\"error\":\"too_many_attempts\"}".to_vec(),
                )
            } else {
                let mut raw = Vec::new();
                let parsed = request
                    .as_reader()
                    .take(2048)
                    .read_to_end(&mut raw)
                    .is_ok()
                    .then(|| serde_json::from_slice::<AccountInput>(&raw).ok())
                    .flatten();
                match parsed {
                    Some(input)
                        if input.nickname.trim().chars().count() >= 3
                            && input.nickname.trim().chars().count() <= 24
                            && input
                                .nickname
                                .trim()
                                .chars()
                                .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
                            && input.password.chars().count() >= 10
                            && input.password.len() <= 256 =>
                    {
                        let nickname = input.nickname.trim();
                        let result: rusqlite::Result<Option<i64>> = (|| {
                            let conn = comments_db
                                .lock()
                                .map_err(|_| rusqlite::Error::InvalidQuery)?;
                            if url.ends_with("register") {
                                let mut salt = [0u8; 16];
                                getrandom::fill(&mut salt)
                                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                                let salt_hex: String =
                                    salt.iter().map(|b| format!("{b:02x}")).collect();
                                let hash = password_hash(&input.password, &salt);
                                match conn.execute("INSERT INTO accounts (nickname, password_salt, password_hash) VALUES (?1, ?2, ?3)", rusqlite::params![nickname, salt_hex, hash]) {
                                Ok(_) => Ok(Some(conn.last_insert_rowid())),
                                Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::ConstraintViolation => Ok(None),
                                Err(error) => Err(error),
                            }
                            } else {
                                let found = conn.query_row("SELECT id, password_salt, password_hash FROM accounts WHERE nickname = ?1 COLLATE NOCASE", [nickname], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))).optional()?;
                                Ok(found.and_then(|(id, salt_hex, expected)| {
                                    let salt: Vec<u8> = salt_hex
                                        .as_bytes()
                                        .chunks_exact(2)
                                        .filter_map(|pair| {
                                            std::str::from_utf8(pair)
                                                .ok()
                                                .and_then(|s| u8::from_str_radix(s, 16).ok())
                                        })
                                        .collect();
                                    password_matches(&input.password, &salt, &expected)
                                        .then_some(id)
                                }))
                            }
                        })();
                        match result {
                            Ok(Some(account_id)) => {
                                match create_session(&comments_db, account_id) {
                                    Ok(token) => {
                                        set_cookie =
                                            Some(session_cookie(&token, 60 * 60 * 24 * 30));
                                        (
                                            200,
                                            "application/json; charset=utf-8",
                                            b"{\"ok\":true}".to_vec(),
                                        )
                                    }
                                    Err(_) => (
                                        500,
                                        "application/json; charset=utf-8",
                                        b"{\"error\":\"session_failed\"}".to_vec(),
                                    ),
                                }
                            }
                            Ok(None) => (
                                400,
                                "application/json; charset=utf-8",
                                b"{\"error\":\"account_unavailable\"}".to_vec(),
                            ),
                            Err(error) => {
                                eprintln!("[ERROR] Account SQLite: {error}");
                                (
                                    500,
                                    "application/json; charset=utf-8",
                                    b"{\"error\":\"account_failed\"}".to_vec(),
                                )
                            }
                        }
                    }
                    _ => (
                        400,
                        "application/json; charset=utf-8",
                        b"{\"error\":\"invalid_account\"}".to_vec(),
                    ),
                }
            }
        } else if method == tiny_http::Method::Post && url == "/api/account/logout" {
            if !origin_matches_host(request.headers()) {
                (
                    403,
                    "application/json; charset=utf-8",
                    b"{\"error\":\"invalid_origin\"}".to_vec(),
                )
            } else {
                if let Some(token) = cookie_value(request.headers(), "eternity_session") {
                    if let Ok(conn) = comments_db.lock() {
                        let token_hash = format!("{:x}", Sha256::digest(token.as_bytes()));
                        let _ = conn.execute(
                            "DELETE FROM account_sessions WHERE token_hash = ?1",
                            [token_hash],
                        );
                    }
                }
                set_cookie = Some(session_cookie("", 0));
                (
                    200,
                    "application/json; charset=utf-8",
                    b"{\"ok\":true}".to_vec(),
                )
            }
        } else if method == tiny_http::Method::Post && url == "/api/account/password" {
            let ip = request
                .remote_addr()
                .map(|addr| addr.ip().to_string())
                .unwrap_or_else(|| "unknown".into());
            if !origin_matches_host(request.headers()) {
                (
                    403,
                    "application/json; charset=utf-8",
                    b"{\"error\":\"invalid_origin\"}".to_vec(),
                )
            } else if !check_account_attempt(&comments_db, &ip) {
                (
                    429,
                    "application/json; charset=utf-8",
                    b"{\"error\":\"too_many_attempts\"}".to_vec(),
                )
            } else {
                let mut raw = Vec::new();
                let input = request
                    .as_reader()
                    .take(2048)
                    .read_to_end(&mut raw)
                    .is_ok()
                    .then(|| serde_json::from_slice::<ChangePasswordInput>(&raw).ok())
                    .flatten();
                match (account, input) {
                    (Some((account_id, _)), Some(input))
                        if input.new_password.chars().count() >= 10
                            && input.new_password.len() <= 256 =>
                    {
                        let updated = comments_db.lock().ok().is_some_and(|conn| {
                        let credentials = conn.query_row(
                            "SELECT password_salt, password_hash FROM accounts WHERE id = ?1",
                            [account_id],
                            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                        ).optional().ok().flatten();
                        let Some((salt_hex, expected)) = credentials else { return false; };
                        let salt: Vec<u8> = salt_hex.as_bytes().chunks_exact(2)
                            .filter_map(|pair| std::str::from_utf8(pair).ok().and_then(|s| u8::from_str_radix(s, 16).ok()))
                            .collect();
                        if !password_matches(&input.current_password, &salt, &expected) { return false; }
                        let mut new_salt = [0u8; 16];
                        if getrandom::fill(&mut new_salt).is_err() { return false; }
                        let new_salt_hex: String = new_salt.iter().map(|b| format!("{b:02x}")).collect();
                        let new_hash = password_hash(&input.new_password, &new_salt);
                        if conn.execute("UPDATE accounts SET password_salt = ?1, password_hash = ?2 WHERE id = ?3", rusqlite::params![new_salt_hex, new_hash, account_id]).is_err() { return false; }
                        if let Some(token) = cookie_value(request.headers(), "eternity_session") {
                            let token_hash = format!("{:x}", Sha256::digest(token.as_bytes()));
                            let _ = conn.execute("DELETE FROM account_sessions WHERE account_id = ?1 AND token_hash != ?2", rusqlite::params![account_id, token_hash]);
                        }
                        true
                    });
                        if updated {
                            (
                                200,
                                "application/json; charset=utf-8",
                                b"{\"ok\":true}".to_vec(),
                            )
                        } else {
                            (
                                403,
                                "application/json; charset=utf-8",
                                b"{\"error\":\"invalid_current_password\"}".to_vec(),
                            )
                        }
                    }
                    (None, _) => (
                        401,
                        "application/json; charset=utf-8",
                        b"{\"error\":\"login_required\"}".to_vec(),
                    ),
                    _ => (
                        400,
                        "application/json; charset=utf-8",
                        b"{\"error\":\"invalid_password\"}".to_vec(),
                    ),
                }
            }
        } else if method == tiny_http::Method::Post && url == "/api/account/delete" {
            let ip = request
                .remote_addr()
                .map(|addr| addr.ip().to_string())
                .unwrap_or_else(|| "unknown".into());
            if !origin_matches_host(request.headers()) {
                (
                    403,
                    "application/json; charset=utf-8",
                    b"{\"error\":\"invalid_origin\"}".to_vec(),
                )
            } else if !check_account_attempt(&comments_db, &ip) {
                (
                    429,
                    "application/json; charset=utf-8",
                    b"{\"error\":\"too_many_attempts\"}".to_vec(),
                )
            } else {
                match account {
                    Some((account_id, _)) => {
                        let mut raw = Vec::new();
                        let parsed = request
                            .as_reader()
                            .take(2048)
                            .read_to_end(&mut raw)
                            .is_ok()
                            .then(|| serde_json::from_slice::<PasswordInput>(&raw).ok())
                            .flatten();
                        let valid_password = parsed.is_some_and(|input| {
                        comments_db
                            .lock()
                            .ok()
                            .and_then(|conn| {
                                conn.query_row(
                                    "SELECT password_salt, password_hash FROM accounts WHERE id = ?1",
                                    [account_id],
                                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                                )
                                .optional()
                                .ok()
                                .flatten()
                            })
                            .is_some_and(|(salt_hex, expected)| {
                                let salt: Vec<u8> = salt_hex
                                    .as_bytes()
                                    .chunks_exact(2)
                                    .filter_map(|pair| {
                                        std::str::from_utf8(pair)
                                            .ok()
                                            .and_then(|s| u8::from_str_radix(s, 16).ok())
                                    })
                                    .collect();
                                password_matches(&input.password, &salt, &expected)
                            })
                    });
                        if !valid_password {
                            (
                                403,
                                "application/json; charset=utf-8",
                                b"{\"error\":\"invalid_password\"}".to_vec(),
                            )
                        } else {
                            let deleted = comments_db.lock().ok().is_some_and(|conn| {
                            let Ok(tx) = conn.unchecked_transaction() else {
                                return false;
                            };
                            let anon = format!("аноним-{}", account_id);
                            if tx.execute(
                                "UPDATE comments SET nickname = ?1, owner_account_id = NULL WHERE owner_account_id = ?2",
                                rusqlite::params![anon, account_id],
                            ).is_err() || tx.execute("DELETE FROM accounts WHERE id = ?1", [account_id]).is_err() {
                                return false;
                            }
                            tx.commit().is_ok()
                        });
                            if deleted {
                                set_cookie = Some(session_cookie("", 0));
                                (
                                    200,
                                    "application/json; charset=utf-8",
                                    b"{\"ok\":true}".to_vec(),
                                )
                            } else {
                                (
                                    500,
                                    "application/json; charset=utf-8",
                                    b"{\"error\":\"delete_failed\"}".to_vec(),
                                )
                            }
                        }
                    }
                    None => (
                        401,
                        "application/json; charset=utf-8",
                        b"{\"error\":\"login_required\"}".to_vec(),
                    ),
                }
            }
        } else if method == tiny_http::Method::Post && url == "/api/comments" {
            if !origin_matches_host(request.headers()) {
                (
                    403,
                    "application/json; charset=utf-8",
                    b"{\"error\":\"invalid_origin\"}".to_vec(),
                )
            } else {
                let mut raw = Vec::new();
                let parsed = request
                    .as_reader()
                    .take(16_384)
                    .read_to_end(&mut raw)
                    .is_ok()
                    .then(|| serde_json::from_slice::<CommentInput>(&raw).ok())
                    .flatten();
                let result = parsed.and_then(|input| {
                    (!input.message.trim().is_empty() && input.message.chars().count() <= 4000)
                        .then_some(input)
                });
                match result {
                    Some(input) => {
                        let parent = input.parent_id.as_deref();
                        let parent_valid = parent
                            .map(|id| {
                                id.len() <= 64
                                    && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                                    && list_comments(&comments_db)
                                        .map(|items| items.iter().any(|item| item.id == id))
                                        .unwrap_or(false)
                            })
                            .unwrap_or(true);
                        let ip = request
                            .remote_addr()
                            .map(|addr| addr.ip().to_string())
                            .unwrap_or_else(|| "unknown".into());
                        let now = chrono::Utc::now().timestamp();
                        let guest_allowed = account.is_some()
                            || (parent_valid && reserve_guest_comment(&comments_db, &ip, now));
                        if !parent_valid {
                            (
                                400,
                                "application/json; charset=utf-8",
                                b"{\"error\":\"invalid_parent\"}".to_vec(),
                            )
                        } else if !guest_allowed {
                            (
                                429,
                                "application/json; charset=utf-8",
                                b"{\"error\":\"guest_limit\"}".to_vec(),
                            )
                        } else {
                            let state = snapshot.read().unwrap().clone();
                            let comment = Comment {
                                id: format!(
                                    "{}-{:x}",
                                    now,
                                    COMMENT_ID.fetch_add(1, AtomicOrdering::Relaxed)
                                ),
                                parent_id: input.parent_id,
                                nickname: account
                                    .as_ref()
                                    .map(|(_, name)| name.clone())
                                    .unwrap_or_else(|| {
                                        let suffix = random_token().unwrap_or_default();
                                        format!("аноним-{}", &suffix[..8.min(suffix.len())])
                                    }),
                                message: input.message.trim().to_string(),
                                eternity_date: format!(
                                    "{}.{}.{}.{}.{}.{}.{}.{}:{}",
                                    state.calendar[7],
                                    state.calendar[6],
                                    state.calendar[5],
                                    state.calendar[4],
                                    state.calendar[3],
                                    state.calendar[2],
                                    state.calendar[1],
                                    state.calendar[0],
                                    state.current_number
                                ),
                                utc_date: chrono::Utc::now()
                                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                                upvotes: 0,
                                downvotes: 0,
                                owner_account_id: account.as_ref().map(|(id, _)| *id),
                            };
                            match save_comment(&comments_db, &comment) {
                                Ok(()) => (
                                    201,
                                    "application/json; charset=utf-8",
                                    serde_json::to_vec(&comment).unwrap(),
                                ),
                                Err(error) => {
                                    eprintln!("[ERROR] Comments SQLite: {error}");
                                    (500, "text/plain; charset=utf-8", b"Database error".to_vec())
                                }
                            }
                        }
                    }
                    None => (
                        400,
                        "application/json; charset=utf-8",
                        b"{\"error\":\"invalid_comment\"}".to_vec(),
                    ),
                }
            }
        } else if method == tiny_http::Method::Post && url == "/api/comments/vote" {
            if !origin_matches_host(request.headers()) {
                (
                    403,
                    "application/json; charset=utf-8",
                    b"{\"error\":\"invalid_origin\"}".to_vec(),
                )
            } else {
                let mut raw = Vec::new();
                let parsed = request
                    .as_reader()
                    .take(2048)
                    .read_to_end(&mut raw)
                    .is_ok()
                    .then(|| serde_json::from_slice::<VoteInput>(&raw).ok())
                    .flatten();
                match parsed {
                    Some(vote)
                        if vote.comment_id.len() <= 64
                            && vote
                                .comment_id
                                .bytes()
                                .all(|b| b.is_ascii_hexdigit() || b == b'-')
                            && (vote.direction == 1 || vote.direction == -1)
                            && list_comments(&comments_db)
                                .map(|items| {
                                    items.iter().any(|comment| comment.id == vote.comment_id)
                                })
                                .unwrap_or(false) =>
                    {
                        let vote_identity = account
                            .as_ref()
                            .map(|(id, _)| format!("account:{id}"))
                            .unwrap_or_else(|| {
                                request
                                    .remote_addr()
                                    .map(|addr| format!("ip:{}", addr.ip()))
                                    .unwrap_or_else(|| "ip:unknown".into())
                            });
                        let vote = VoteInput {
                            voter_key: vote_identity,
                            ..vote
                        };
                        match save_vote(&comments_db, &vote) {
                            Ok(()) => (
                                200,
                                "application/json; charset=utf-8",
                                b"{\"ok\":true}".to_vec(),
                            ),
                            Err(error) => {
                                eprintln!("[ERROR] Vote SQLite: {error}");
                                (
                                    404,
                                    "application/json; charset=utf-8",
                                    b"{\"error\":\"vote_failed\"}".to_vec(),
                                )
                            }
                        }
                    }
                    _ => (
                        400,
                        "application/json; charset=utf-8",
                        b"{\"error\":\"invalid_vote\"}".to_vec(),
                    ),
                }
            }
        } else {
            (405, "text/plain", b"Method not allowed".to_vec())
        };
        let header = Header::from_bytes("Content-Type", content_type).unwrap();
        let outgoing = Response::from_data(body)
            .with_status_code(StatusCode(status))
            .with_header(header);
        let outgoing = if let Some(cookie) = set_cookie {
            outgoing.with_header(Header::from_bytes("Set-Cookie", cookie).unwrap())
        } else {
            outgoing
        };
        let _ = request.respond(outgoing);
}

fn send_checker_update(stream: &mut TcpStream, snapshot: &Snapshot, uptime_nanos: u128) -> io::Result<()> {
    let payload = serde_json::to_vec(&CheckerUpdate {
        snapshot: snapshot.clone(),
        uptime_nanos,
    })
    .map_err(io::Error::other)?;
    let length = u32::try_from(payload.len()).map_err(io::Error::other)?;
    stream.write_all(&length.to_be_bytes())?;
    stream.write_all(&payload)?;
    stream.flush()
}

fn read_checker_update(stream: &mut TcpStream) -> io::Result<CheckerUpdate> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length > 64 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "checker update too large"));
    }
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload)?;
    serde_json::from_slice(&payload).map_err(io::Error::other)
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--checker")
        && let Some(address) = std::env::args().nth(2)
    {
        checker_process(&address);
        return;
    }

    http_process();
}

fn checker_process(address: &str) {
    pin_checker_to_cpu();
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

    let mut updates = loop {
        match TcpStream::connect(address) {
            Ok(stream) => break stream,
            Err(error) => {
                eprintln!("[ERROR] Connecting to HTTP process: {error}");
                std::process::exit(1);
            }
        }
    };

    let uptime = Arc::new(Uptime {
        previous_nanos,
        started,
    });
    let snapshot = Arc::new(RwLock::new(Snapshot::new(&cal, start_iter, &current)));
    send_checker_update(&mut updates, &snapshot.read().unwrap(), uptime.nanos().unwrap())
        .expect("Cannot publish initial checker state");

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
                if let Err(error) = send_checker_update(&mut updates, &snapshot.read().unwrap(), uptime.nanos().unwrap()) {
                    eprintln!("[ERROR] Publishing checker state: {error}");
                    break;
                }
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
            |number, precalc| {
                collatz_converges(
                    number,
                    precalc,
                    &mut checkpoint,
                    &mut hare,
                    CYCLE_DETECTION_AFTER,
                )
            },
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
                let _ = send_checker_update(&mut updates, &snapshot.read().unwrap(), uptime.nanos().unwrap());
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
                let _ = send_checker_update(&mut updates, &snapshot.read().unwrap(), uptime.nanos().unwrap());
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

#[cfg(target_os = "linux")]
fn pin_checker_to_cpu() {
    unsafe {
        let mut allowed: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut allowed) != 0 {
            eprintln!("[WARN] Cannot read CPU affinity; checker may use any available CPU");
            return;
        }
        let cpu = (0..libc::CPU_SETSIZE as usize).find(|&cpu| libc::CPU_ISSET(cpu, &allowed));
        let Some(cpu) = cpu else {
            eprintln!("[WARN] No allowed CPU found for checker affinity");
            return;
        };
        let mut selected: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut selected);
        libc::CPU_SET(cpu, &mut selected);
        if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &selected) != 0 {
            eprintln!("[WARN] Cannot pin checker to CPU {cpu}");
        } else {
            eprintln!("[INFO] Checker pinned to CPU {cpu}");
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn pin_checker_to_cpu() {}

fn http_process() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("Cannot open checker IPC listener");
    let ipc_address = listener.local_addr().unwrap().to_string();
    let mut child = std::process::Command::new(std::env::current_exe().expect("Cannot locate executable"))
        .arg("--checker")
        .arg(&ipc_address)
        .spawn()
        .expect("Cannot start checker process");
    let (mut stream, _) = listener.accept().expect("Checker did not connect");
    let initial = read_checker_update(&mut stream).expect("Cannot receive checker startup state");
    let started = Instant::now();
    let uptime = Arc::new(Uptime {
        previous_nanos: initial.uptime_nanos,
        started,
    });
    let snapshot = Arc::new(RwLock::new(initial.snapshot));
    let receiver_snapshot = Arc::clone(&snapshot);
    std::thread::spawn(move || loop {
        match read_checker_update(&mut stream) {
            Ok(update) => *receiver_snapshot.write().unwrap() = update.snapshot,
            Err(error) => {
                eprintln!("[ERROR] Checker IPC closed: {error}");
                break;
            }
        }
    });

    let db_path = std::env::var("DATABASE_PATH").unwrap_or_else(|_| "eternity_events.sqlite3".into());
    init_db(&db_path).expect("Cannot initialize SQLite database");
    let db = Arc::new(std::sync::Mutex::new(
        rusqlite::Connection::open(&db_path).expect("Cannot open SQLite database"),
    ));
    let comments_path = std::env::var("COMMENTS_DATABASE_PATH")
        .unwrap_or_else(|_| "eternity_comments.sqlite3".into());
    let comments_connection = rusqlite::Connection::open(&comments_path)
        .expect("Cannot open comments SQLite database");
    comments_connection.execute_batch("CREATE TABLE IF NOT EXISTS comments (id TEXT PRIMARY KEY, parent_id TEXT, nickname TEXT NOT NULL, message TEXT NOT NULL, eternity_date TEXT NOT NULL, utc_date TEXT NOT NULL); CREATE TABLE IF NOT EXISTS comment_votes (comment_id TEXT NOT NULL, voter_key TEXT NOT NULL, direction INTEGER NOT NULL CHECK(direction IN (-1, 1)), PRIMARY KEY(comment_id, voter_key), FOREIGN KEY(comment_id) REFERENCES comments(id));")
        .expect("Cannot initialize comments SQLite database");
    let has_owner = {
        let mut stmt = comments_connection.prepare("PRAGMA table_info(comments)").unwrap();
        stmt.query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .any(|name| name == "owner_account_id")
    };
    if !has_owner {
        comments_connection
            .execute("ALTER TABLE comments ADD COLUMN owner_account_id INTEGER", [])
            .expect("Cannot migrate comments table");
    }
    comments_connection.execute_batch("CREATE TABLE IF NOT EXISTS accounts (id INTEGER PRIMARY KEY, nickname TEXT NOT NULL COLLATE NOCASE UNIQUE, password_salt TEXT NOT NULL, password_hash TEXT NOT NULL); CREATE TABLE IF NOT EXISTS account_sessions (token_hash TEXT PRIMARY KEY, account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, expires_at INTEGER NOT NULL); CREATE TABLE IF NOT EXISTS guest_comments (ip TEXT NOT NULL, created_at INTEGER NOT NULL); CREATE INDEX IF NOT EXISTS guest_comments_ip_time ON guest_comments(ip, created_at); CREATE TABLE IF NOT EXISTS account_attempts (ip TEXT NOT NULL, attempted_at INTEGER NOT NULL); CREATE INDEX IF NOT EXISTS account_attempts_ip_time ON account_attempts(ip, attempted_at); DELETE FROM guest_comments WHERE created_at < unixepoch() - 3600; DELETE FROM account_attempts WHERE attempted_at < unixepoch() - 3600;")
        .expect("Cannot initialize account tables");
    let comments_db = Arc::new(std::sync::Mutex::new(comments_connection));
    let address = std::env::var("LISTEN_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let server = Server::http(&address).unwrap_or_else(|e| panic!("Cannot listen on {address}: {e}"));
    println!("[INFO] HTTP: http://{address}");
    serve(server, snapshot, db, comments_db, uptime);
    let _ = child.wait();
}
