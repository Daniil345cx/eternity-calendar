use fs2::FileExt;
use serde::Serialize;
use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tiny_http::{Header, Response, Server, StatusCode};

const STATE_FILE: &str = "eternity_state.bin";
const TEMP_FILE: &str = "eternity_state.tmp";
const STATE_MARKER: [u8; 16] = [0xff; 16];
const STATE_VERSION: u8 = 2;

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

#[derive(Clone, PartialEq, Eq)]
struct BigUint {
    limbs: Vec<u128>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn big_integer_arithmetic_and_decimal() {
        let mut n = BigUint::from_u128(u128::MAX);
        n.increment();
        assert_eq!(n.display(), "340282366920938463463374607431768211456");
        n.mul_3_add_1();
        assert_eq!(n.display(), "1020847100762815390390123822295304634369");
        n.div_by_2();
        assert_eq!(n.display(), "510423550381407695195061911147652317184");
        assert_eq!(BigUint::from_u128(0).display(), "0");
        assert_eq!(
            BigUint {
                limbs: vec![0, 0, 1]
            }
            .display(),
            "115792089237316195423570985008687907853269984665640564039457584007913129639936"
        );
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
        let current = BigUint { limbs: vec![0, 3] };
        let mut bytes = Vec::new();
        write_state(&mut bytes, &cal, 17, &current, u128::MAX - 1).unwrap();
        let (loaded, iter, number, uptime) = read_state(&bytes[..], bytes.len() as u64).unwrap();
        assert_eq!(uptime, u128::MAX - 1);
        assert_eq!(loaded, cal);
        assert_eq!(iter, 17);
        assert!(number == current);
        let mut v1 = bytes.clone();
        v1[16] = 1;
        v1.truncate(v1.len() - 16);
        assert!(read_state(&v1[..], v1.len() as u64).is_err());
        assert!(read_state(&[0u8; 160][..], 160).is_err());
        let mut bad_version = bytes.clone();
        bad_version[16] = STATE_VERSION + 1;
        assert!(read_state(&bad_version[..], bad_version.len() as u64).is_err());
        bytes.push(0);
        assert!(read_state(&bytes[..], bytes.len() as u64).is_err());
    }

    #[test]
    fn collatz_known_values() {
        let mut tortoise = BigUint::from_u128(0);
        let mut hare = tortoise.clone();
        for n in 1..=10000 {
            assert!(
                collatz_converges(&BigUint::from_u128(n), &mut tortoise, &mut hare),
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
                let mut reference = current.clone();
                let mut ref_cal = cal;
                let mut ref_iter = iter;
                let mut tortoise = BigUint::from_u128(1);
                let mut hare = tortoise.clone();
                for _ in 0..20 {
                    let (count, tick) = process_batch(&mut cal, &mut iter, &mut current, |n| {
                        collatz_converges(n, &mut tortoise, &mut hare)
                    })
                    .unwrap();
                    let mut ref_tick = false;
                    for _ in 0..count {
                        assert!(collatz_converges(&reference, &mut tortoise, &mut hare));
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
            assert_eq!(uptime, 123);
            for _ in 0..8 {
                let result = process_batch(&mut cal, &mut iter, &mut current, |n| n.limbs[0] != 7);
                let loaded_result = process_batch(
                    &mut loaded_cal,
                    &mut loaded_iter,
                    &mut loaded_current,
                    |n| n.limbs[0] != 7,
                );
                assert_eq!(result, loaded_result);
                assert!(current == loaded_current);
                assert_eq!((cal, iter), (loaded_cal, loaded_iter));
                if result.is_none() {
                    assert_eq!(current.limbs, vec![7]);
                    break;
                }
            }
        }
        let mut n = BigUint {
            limbs: vec![u128::MAX, u128::MAX],
        };
        n.add_small(3);
        assert_eq!(n.limbs, vec![2, 0, 1]);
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
        assert!(events(db).unwrap().is_empty());
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute(
            "INSERT INTO events VALUES (1, 'title', 'description', 'start', 'end', 2)",
            [],
        )
        .unwrap();
        drop(conn);
        let shared = Arc::new(RwLock::new(Snapshot::new(
            &[0; 8],
            0,
            &BigUint::from_u128(1),
        )));
        let uptime = Uptime {
            previous_nanos: 9007199254740993000000000,
            started: Instant::now(),
        };
        let (status, _, body) = response("/api/state", &shared, db, &uptime);
        assert_eq!(status, 200);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["current_number"], "1");
        assert_eq!(value["total_uptime_seconds"], "9007199254740993");
        assert_eq!(value["calendar"].as_array().unwrap().len(), 8);
        assert!(value["unix_seconds"].is_number());
        assert!(value["utc"].as_str().unwrap().ends_with('Z'));
        let (_, _, body) = response("/api/events", &shared, db, &uptime);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value[0]["title"], "title");
        assert_eq!(response("/api/unknown", &shared, db, &uptime).0, 404);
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
        self.limbs
            .len()
            .cmp(&other.limbs.len())
            .then_with(|| self.limbs.iter().rev().cmp(other.limbs.iter().rev()))
    }
}

impl PartialOrd for BigUint {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl BigUint {
    fn from_u128(val: u128) -> Self {
        Self { limbs: vec![val] }
    }

    #[inline(always)]
    fn copy_from(&mut self, other: &Self) {
        self.limbs.clear();
        self.limbs.extend_from_slice(&other.limbs);
    }

    #[inline(always)]
    fn is_one(&self) -> bool {
        self.limbs.len() == 1 && self.limbs[0] == 1
    }

    #[inline(always)]
    fn is_known_cycle(&self) -> bool {
        self.limbs.len() == 1 && matches!(self.limbs[0], 1 | 2 | 4)
    }

    #[inline(always)]
    fn is_even(&self) -> bool {
        self.limbs[0] & 1 == 0
    }

    #[cfg(test)]
    fn increment(&mut self) {
        for limb in &mut self.limbs {
            let (next, overflow) = limb.overflowing_add(1);
            *limb = next;
            if !overflow {
                return;
            }
        }
        self.limbs.push(1);
    }

    fn add_small(&mut self, value: u128) {
        let (next, mut carry) = self.limbs[0].overflowing_add(value);
        self.limbs[0] = next;
        for limb in &mut self.limbs[1..] {
            if !carry {
                return;
            }
            (*limb, carry) = limb.overflowing_add(1);
        }
        if carry {
            self.limbs.push(1);
        }
    }

    fn div_by_2(&mut self) {
        let mut carry = 0u128;
        for limb in self.limbs.iter_mut().rev() {
            let next_carry = *limb & 1;
            *limb = (*limb >> 1) | (carry << 127);
            carry = next_carry;
        }
        while self.limbs.len() > 1 && *self.limbs.last().unwrap() == 0 {
            self.limbs.pop();
        }
    }

    fn mul_3_add_1(&mut self) {
        let mut carry = 1u128;
        for limb in &mut self.limbs {
            let lo = (*limb & 0xFFFF_FFFF_FFFF_FFFF) * 3 + carry;
            let hi = (*limb >> 64) * 3 + (lo >> 64);
            *limb = (lo & 0xFFFF_FFFF_FFFF_FFFF) | (hi << 64);
            carry = hi >> 64;
        }
        if carry > 0 {
            self.limbs.push(carry);
        }
    }

    fn display(&self) -> String {
        let mut words = Vec::with_capacity(self.limbs.len() * 2);
        for &limb in &self.limbs {
            words.push(limb as u64);
            words.push((limb >> 64) as u64);
        }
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
fn step(n: &mut BigUint) {
    if n.is_even() {
        n.div_by_2();
    } else {
        n.mul_3_add_1();
    }
}

fn collatz_converges(start: &BigUint, tortoise: &mut BigUint, hare: &mut BigUint) -> bool {
    if start.is_one() || start.is_even() {
        return true;
    }

    tortoise.copy_from(start);
    hare.copy_from(start);

    while !hare.is_one() {
        step(tortoise);
        step(hare);

        if *hare < *start || hare.is_one() {
            return true;
        }

        step(hare);
        if *hare < *start {
            return true;
        }

        if tortoise == hare && !tortoise.is_known_cycle() {
            return false;
        }
    }
    true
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

// Even numbers reach n/2; 4k+1 > 1 reaches 3k+1 < 4k+1.
// Both therefore depend only on previously processed positive numbers.
fn process_batch(
    cal: &mut [u128; 8],
    iter: &mut u128,
    current: &mut BigUint,
    mut check: impl FnMut(&BigUint) -> bool,
) -> Option<(u128, bool)> {
    let residue = current.limbs[0] & 3;
    let count = if residue == 3 {
        if !check(current) {
            return None;
        }
        1
    } else {
        3 - residue
    };
    let count = count.min(u128::MAX - *iter);
    current.add_small(count);
    *iter += count;
    let tick = *iter == u128::MAX;
    if tick {
        *iter = 0;
        advance_calendar(cal);
    }
    Some((count, tick))
}

/// Атомарно сохраняет состояние в бинарный файл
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
    // 2. Сохраняем текущий прогресс внутри секунды
    file.write_all(&iter.to_le_bytes())?;

    // 3. Сохраняем количество разрядов BigUint и сами разряды
    let len = current.limbs.len() as u64;
    file.write_all(&len.to_le_bytes())?;
    for &limb in &current.limbs {
        file.write_all(&limb.to_le_bytes())?;
    }
    file.write_all(&uptime_nanos.to_le_bytes())?;

    Ok(())
}

/// Загружает состояние с диска, если файл существует
fn load_state() -> io::Result<Option<([u128; 8], u128, BigUint, u128)>> {
    let file = match File::open(STATE_FILE) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let size = file.metadata()?.len();
    read_state(file, size).map(Some)
}

fn read_state(mut file: impl Read, size: u64) -> io::Result<([u128; 8], u128, BigUint, u128)> {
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
    if remaining != len.checked_mul(16).ok_or_else(invalid)? || iter == u128::MAX {
        return Err(invalid());
    }
    let len = usize::try_from(len).map_err(|_| invalid())?;
    let mut limbs = Vec::with_capacity(len);
    for _ in 0..len {
        file.read_exact(&mut buf16)?;
        limbs.push(u128::from_le_bytes(buf16));
    }

    if limbs.last() == Some(&0) {
        return Err(invalid());
    }
    file.read_exact(&mut buf16)?;
    let uptime = u128::from_le_bytes(buf16);
    Ok((cal, iter, BigUint { limbs }, uptime))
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

fn events(path: &str) -> rusqlite::Result<Vec<Event>> {
    let conn = rusqlite::Connection::open(path)?;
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
    db: &str,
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
                "index.html"
            } else {
                path.trim_start_matches('/')
            };
            if relative
                .split('/')
                .any(|part| part.starts_with('.') || part.contains('\\'))
            {
                return (404, "text/plain", b"Not found".to_vec());
            }
            let file = ["web/dist", "web"]
                .iter()
                .find_map(|root| fs::read(Path::new(root).join(relative)).ok());
            match file {
                Some(data) => (
                    200,
                    match Path::new(relative)
                        .extension()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                    {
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

fn serve(server: Server, snapshot: Arc<RwLock<Snapshot>>, db: String, uptime: Arc<Uptime>) {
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
    let db = std::env::var("DATABASE_PATH").unwrap_or_else(|_| "eternity_events.sqlite3".into());
    init_db(&db).expect("Cannot initialize SQLite database");
    let address = std::env::var("LISTEN_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let server =
        Server::http(&address).unwrap_or_else(|e| panic!("Cannot listen on {address}: {e}"));
    println!("=== КАЛЕНДАРЬ ВЕЧНОСТИ ===");
    println!(
        "1. Программа непрерывно проверяет гипотезу Коллатца (3n + 1) через длинную арифметику BigUint."
    );
    println!("2. 1 секунда вечности = u128::MAX (~3.4 * 10^38) проверенных чисел.");
    println!(
        "3. Каждый следующий разряд календаря (минута, час, день...) равен u128::MAX предыдущих."
    );
    println!("4. При обнаружении неизвестного цикла вычисление сохраняется и останавливается.");
    println!(
        "5. Прогресс автоматически сохраняется каждые 5 секунд в файл '{}'.",
        STATE_FILE
    );
    println!("=============================================\n");

    let (mut cal, mut start_iter, mut current, previous_nanos) =
        match load_state().expect("Cannot safely load saved state") {
            Some(state) => {
                println!(
                    "[INFO] Загружено сохраненное состояние с числа: {}\n",
                    state.2.display()
                );
                state
            }
            None => {
                println!("[INFO] Файл сохранения не найден. Начинаем вечность с начала.\n");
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

    let mut tortoise = BigUint::from_u128(1);
    let mut hare = BigUint::from_u128(1);

    let frame_duration = Duration::from_micros(16_667);
    let save_interval = Duration::from_secs(5);

    let mut last_frame = Instant::now();
    let mut last_save = Instant::now();
    let mut checks_since_frame: u128 = 0;
    let mut batches_since_poll = 0u16;

    loop {
        if batches_since_poll == 0 {
            let now = Instant::now();

            // Публикация снимка и измеренной скорости.
            let elapsed_frame = now.duration_since(last_frame);
            if elapsed_frame >= frame_duration {
                let speed = (checks_since_frame as f64 / elapsed_frame.as_secs_f64()) / 1_000_000.0;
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

            // Автосохранение каждые 5 секунд
            if now.duration_since(last_save) >= save_interval {
                if let Err(e) = save_state(&cal, start_iter, &current, &uptime) {
                    eprintln!("[ERROR] Saving state: {e}");
                }
                last_save = now;
            }
        }

        let result = process_batch(&mut cal, &mut start_iter, &mut current, |number| {
            collatz_converges(number, &mut tortoise, &mut hare)
        });
        let Some((processed, tick)) = result else {
            if let Err(e) = save_state(&cal, start_iter, &current, &uptime) {
                eprintln!("[ERROR] Saving state: {e}");
            }
            snapshot
                .write()
                .unwrap()
                .update(&cal, start_iter, &current, 0.0, false);
            println!("\n[СТОП] НАЙДЕН КОНТРПРИМЕР: {}", current.display());
            loop {
                std::thread::sleep(save_interval);
                if let Err(e) = save_state(&cal, start_iter, &current, &uptime) {
                    eprintln!("[ERROR] Saving state: {e}");
                }
            }
        };
        checks_since_frame = checks_since_frame.saturating_add(processed);
        batches_since_poll = (batches_since_poll + 1) & 0xFFF;
        if tick {
            if let Err(e) = save_state(&cal, start_iter, &current, &uptime) {
                eprintln!("[ERROR] Saving state: {e}");
            }
        }
    }
}
