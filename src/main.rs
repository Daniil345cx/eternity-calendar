// SPDX-License-Identifier: AGPL-3.0-only

use axum::{
    Router,
    body::Body,
    extract::{
        ConnectInfo, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use fs2::FileExt;
use pbkdf2::pbkdf2_hmac;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

mod collatz;
mod comment_filter;
mod engine;
mod engine_common;
mod erdos_strauss;
use collatz::MAX_LIMBS;
#[cfg(test)]
use collatz::{CYCLE_DETECTION_AFTER, SIEVE_SIZE, SieveCursor};
#[cfg(test)]
use collatz::{
    POW3, SIEVE_BITS, SIEVE_CACHE_HEADER_SIZE, advance_calendar, collatz_converges,
    generate_sieve_candidates, load_sieve_cache, process_batch, save_sieve_cache_atomic,
    sieve_candidates, sieve_precomputation, step,
};
use engine::Engine;
use engine_common::{ArithmeticError, BigUint, CALENDAR_DIGITS};

const STATE_FILE: &str = "eternity_state.bin";
const TEMP_FILE: &str = "eternity_state.tmp";
const STATE_MARKER: [u8; 16] = [0xff; 16];
const STATE_VERSION: u8 = 3;
const SAVE_CHECK_INTERVAL: u128 = 400_000;
use comment_filter::{LOW_ENTROPY_ERROR, MAX_COMMENT_BYTES};
const MAX_COMMENT_REQUEST_BYTES: usize = MAX_COMMENT_BYTES * 6 + 2048;
static COMMENT_ID: AtomicU64 = AtomicU64::new(0);
static SHUTDOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SAVE_LOCK: Mutex<()> = Mutex::new(());

extern "C" fn request_shutdown(_: libc::c_int) {
    SHUTDOWN.store(true, AtomicOrdering::Relaxed);
}

fn install_shutdown_handlers() {
    unsafe {
        libc::signal(
            libc::SIGINT,
            request_shutdown as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            request_shutdown as *const () as libc::sighandler_t,
        );
    }
}

struct Uptime {
    previous_nanos: u128,
    started: Instant,
}

struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Uptime {
    fn nanos(&self) -> io::Result<u128> {
        self.previous_nanos
            .checked_add(self.started.elapsed().as_nanos())
            .ok_or_else(|| io::Error::other("Uptime overflow"))
    }
}

type SavedState = ([u128; CALENDAR_DIGITS], u128, BigUint, u128);

fn number_delta_u128(current: &BigUint, previous: &BigUint) -> u128 {
    let mut borrow = 0u128;
    let mut difference = [0u64; 2];
    let max_len = current.len().max(previous.len());
    for index in 0..max_len {
        let lhs = current.limbs.get(index).copied().unwrap_or(0) as u128;
        let rhs = previous.limbs.get(index).copied().unwrap_or(0) as u128 + borrow;
        let (limb, next_borrow) = if lhs >= rhs {
            (lhs - rhs, 0)
        } else {
            ((1u128 << 64) + lhs - rhs, 1)
        };
        if index < difference.len() {
            difference[index] = limb as u64;
        } else if limb != 0 {
            return u128::MAX;
        }
        borrow = next_borrow;
    }
    if borrow != 0 {
        return 0;
    }
    difference[0] as u128 | ((difference[1] as u128) << 64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_handshake_and_binary_frames_over_tcp() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut initial = Snapshot::new(&[0; CALENDAR_DIGITS], 42, &BigUint::from_u128(123));
            initial.instance_id = "tcp-test".into();
            initial.sequence = 7;
            initial.speed = 12.5;
            let snapshot = Arc::new(RwLock::new(initial));
            let state = ServerState {
                snapshot: snapshot.clone(),
                db: Arc::new(std::sync::Mutex::new(rusqlite::Connection::open_in_memory().unwrap())),
                comments_db: Arc::new(std::sync::Mutex::new(rusqlite::Connection::open_in_memory().unwrap())),
                uptime: Arc::new(Uptime { previous_nanos: 0, started: Instant::now() }),
                permits: Arc::new(tokio::sync::Semaphore::new(4)),
                ws_permits: Arc::new(tokio::sync::Semaphore::new(1)),
            };
            let app = Router::new().route("/ws/state", get(websocket_state)).fallback(axum_request).with_state(state);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (stream, remote) = listener.accept().await.unwrap();
                serve_http_connection(stream, remote, app).await;
            });
            tokio::task::spawn_blocking(move || {
                let mut stream = TcpStream::connect(address).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
                stream.write_all(b"GET /ws/state HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").unwrap();
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    headers.push(byte[0]);
                    assert!(headers.len() < 8192);
                }
                let headers = String::from_utf8(headers).unwrap().to_ascii_lowercase();
                assert!(headers.starts_with("http/1.1 101 "), "{headers}");
                assert!(headers.contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="), "{headers}");
                let read_frame = |stream: &mut TcpStream| {
                    let mut header = [0; 2];
                    stream.read_exact(&mut header).unwrap();
                    assert_eq!(header[0], 0x82, "expected a final binary frame");
                    assert_eq!(header[1] & 0x80, 0, "server frame must not be masked");
                    let length = match header[1] & 0x7f {
                        126 => { let mut bytes = [0; 2]; stream.read_exact(&mut bytes).unwrap(); u16::from_be_bytes(bytes) as usize }
                        127 => panic!("unexpected large state frame"),
                        value => value as usize,
                    };
                    let mut payload = vec![0; length];
                    stream.read_exact(&mut payload).unwrap();
                    payload
                };
                let frame = read_frame(&mut stream);
                assert_eq!(&frame[..2], &[1, 1]);
                assert_eq!(u64::from_le_bytes(frame[2..10].try_into().unwrap()), 7);
                assert_eq!(f64::from_le_bytes(frame[10..18].try_into().unwrap()), 12.5);
                assert_eq!(&frame[26..36], b"\x08\x00tcp-test");
                {
                    let mut state = snapshot.write().unwrap();
                    state.sequence = 8;
                    state.running = false;
                }
                let frame = read_frame(&mut stream);
                assert_eq!(&frame[..2], &[1, 0]);
                assert_eq!(u64::from_le_bytes(frame[2..10].try_into().unwrap()), 8);
                // A client close frame is masked, including an empty payload.
                stream.write_all(&[0x88, 0x80, 1, 2, 3, 4]).unwrap();
            }).await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
        });
    }

    #[test]
    fn websocket_v1_encodes_full_precision_state() {
        let mut snapshot = Snapshot::new(
            &[u128::MAX - 1; CALENDAR_DIGITS],
            42,
            &BigUint::from_u128(u128::MAX),
        );
        snapshot.instance_id = "instance".into();
        snapshot.sequence = 123;
        snapshot.speed = 12.5;
        snapshot.running = false;
        let uptime = Uptime {
            previous_nanos: 9_007_199_254_740_993_000_000_000,
            started: Instant::now(),
        };
        let frame = encode_ws_state(&snapshot, &uptime).unwrap();
        assert_eq!(&frame[..2], &[1, 0]);
        assert_eq!(u64::from_le_bytes(frame[2..10].try_into().unwrap()), 123);
        assert_eq!(f64::from_le_bytes(frame[10..18].try_into().unwrap()), 12.5);
        let mut pos = 26;
        let mut strings = Vec::new();
        while pos < frame.len() {
            let len = u16::from_le_bytes(frame[pos..pos + 2].try_into().unwrap()) as usize;
            pos += 2;
            strings.push(std::str::from_utf8(&frame[pos..pos + len]).unwrap());
            pos += len;
        }
        assert_eq!(strings.len(), 11);
        assert_eq!(strings[0], "instance");
        assert_eq!(strings[1], u128::MAX.to_string());
        assert_eq!(strings[2], (u128::MAX - 1).to_string());
        assert_eq!(strings[9], "42");
        assert_eq!(strings[10], "9007199254740993");
    }

    #[test]
    fn axum_transport_preserves_security_and_bounds_bodies() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let comments = rusqlite::Connection::open_in_memory().unwrap();
            comments.execute_batch("CREATE TABLE accounts (id INTEGER PRIMARY KEY, nickname TEXT); CREATE TABLE account_sessions (token_hash TEXT, account_id INTEGER, expires_at INTEGER); CREATE TABLE comments (id TEXT, parent_id TEXT, nickname TEXT, message TEXT, eternity_date TEXT, utc_date TEXT, owner_account_id INTEGER); CREATE TABLE comment_votes (comment_id TEXT, direction INTEGER);").unwrap();
            let hash = format!("{:x}", Sha256::digest(b"test-token"));
            comments.execute("INSERT INTO accounts VALUES (1, 'alice')", []).unwrap();
            comments.execute("INSERT INTO account_sessions VALUES (?1, 1, ?2)", rusqlite::params![hash, chrono::Utc::now().timestamp() + 60]).unwrap();
            let state = ServerState {
                snapshot: Arc::new(RwLock::new(Snapshot::new(&[0; CALENDAR_DIGITS], 0, &BigUint::from_u128(1)))),
                db: Arc::new(std::sync::Mutex::new(rusqlite::Connection::open_in_memory().unwrap())),
                comments_db: Arc::new(std::sync::Mutex::new(comments)),
                uptime: Arc::new(Uptime { previous_nanos: 0, started: Instant::now() }),
                permits: Arc::new(tokio::sync::Semaphore::new(4)),
                ws_permits: Arc::new(tokio::sync::Semaphore::new(4)),
            };
            let remote = ConnectInfo("127.0.0.1:1234".parse().unwrap());
            let request = Request::builder().uri("/api/account").header(header::COOKIE, "eternity_session=test-token").body(Body::empty()).unwrap();
            let response = axum_request(State(state.clone()), remote, request).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(&axum::body::to_bytes(response.into_body(), 1024).await.unwrap()[..], b"{\"nickname\":\"alice\"}");
            let request = Request::builder().method(Method::POST).uri("/api/comments").header(header::HOST, "calendar.test").header(header::ORIGIN, "https://attacker.test").body(Body::from("{}" )).unwrap();
            assert_eq!(axum_request(State(state.clone()), remote, request).await.status(), StatusCode::FORBIDDEN);
            let request = Request::builder().method(Method::POST).uri("/api/comments").body(Body::from(vec![b'x'; MAX_COMMENT_BYTES * 6 + 2049])).unwrap();
            assert_eq!(axum_request(State(state.clone()), remote, request).await.status(), StatusCode::PAYLOAD_TOO_LARGE);
            let request = Request::builder().uri("/api/comments?cursor=invalid").body(Body::empty()).unwrap();
            assert_eq!(axum_request(State(state.clone()), remote, request).await.status(), StatusCode::BAD_REQUEST);
            let request = Request::builder().uri("/api/comments").body(Body::empty()).unwrap();
            let response = axum_request(State(state), remote, request).await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap(), serde_json::json!({"comments": [], "next_cursor": null, "latest_cursor": "0"}));
        });
    }

    #[test]
    fn security_helpers_reject_wrong_credentials_and_foreign_origin() {
        let salt = [7u8; 16];
        let expected = password_hash("correct horse", &salt);
        assert!(password_matches("correct horse", &salt, &expected));
        assert!(!password_matches("wrong horse", &salt, &expected));

        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "calendar.test".parse().unwrap());
        headers.insert(header::ORIGIN, "https://calendar.test".parse().unwrap());
        assert!(origin_matches_host(&headers));
        headers.insert(header::ORIGIN, "https://attacker.test".parse().unwrap());
        assert!(!origin_matches_host(&headers));
        headers.remove(header::ORIGIN);
        assert!(!origin_matches_host(&headers));
    }

    #[test]
    fn new_password_policy_checks_ascii_and_length() {
        assert!(!valid_new_password(&"a".repeat(9)));
        assert!(valid_new_password(&"a".repeat(10)));
        assert!(valid_new_password(&"a".repeat(128)));
        assert!(!valid_new_password(&"a".repeat(129)));
        assert!(!valid_new_password("abcdefghijя"));
    }

    #[test]
    fn low_entropy_comment_returns_the_exact_spam_message() {
        assert_eq!(
            LOW_ENTROPY_ERROR,
            "Извините, фильтры вечности посчитали данный комментарий спамом, т.к. у него крайне низкая энтропия"
        );
        assert!(comment_filter::is_low_entropy(&"спам".repeat(1000)));
    }

    #[test]
    fn revoked_session_cannot_write_comment_or_vote() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE account_sessions (token_hash TEXT, account_id INTEGER, expires_at INTEGER); CREATE TABLE comments (id TEXT PRIMARY KEY, parent_id TEXT, nickname TEXT, message TEXT, eternity_date TEXT, utc_date TEXT, owner_account_id INTEGER); CREATE TABLE comment_votes (comment_id TEXT, voter_key TEXT, direction INTEGER, PRIMARY KEY(comment_id, voter_key)); CREATE TABLE account_comments (account_id INTEGER, created_at INTEGER);").unwrap();
        let db = Arc::new(std::sync::Mutex::new(conn));
        let comment = Comment {
            id: "1".into(),
            parent_id: None,
            nickname: "alice".into(),
            message: "hello".into(),
            eternity_date: "date".into(),
            utc_date: "date".into(),
            upvotes: 0,
            downvotes: 0,
            owner_account_id: Some(1),
        };
        assert!(save_comment(&db, &comment, "", 1000, false, Some("revoked")).is_err());
        let vote = VoteInput {
            comment_id: "1".into(),
            voter_key: "account:1".into(),
            direction: 1,
        };
        assert!(save_vote(&db, &vote, Some((1, "revoked"))).is_err());
        let conn = db.lock().unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM account_comments", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn password_change_rolls_back_if_revocation_fails() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE accounts (id INTEGER PRIMARY KEY, nickname TEXT, password_salt TEXT, password_hash TEXT); CREATE TABLE account_sessions (token_hash TEXT, account_id INTEGER, expires_at INTEGER); CREATE TABLE account_attempts (ip TEXT, attempted_at INTEGER); CREATE TRIGGER reject_revocation BEFORE DELETE ON account_sessions BEGIN SELECT RAISE(FAIL, 'reject'); END;").unwrap();
        let salt = [7u8; 16];
        let salt_hex: String = salt.iter().map(|b| format!("{b:02x}")).collect();
        let old_hash = password_hash("old password", &salt);
        conn.execute(
            "INSERT INTO accounts VALUES (1, 'alice', ?1, ?2)",
            rusqlite::params![salt_hex, old_hash],
        )
        .unwrap();
        let hash = format!("{:x}", Sha256::digest(b"token"));
        conn.execute(
            "INSERT INTO account_sessions VALUES (?1, 1, ?2)",
            rusqlite::params![hash, chrono::Utc::now().timestamp() + 60],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO account_sessions VALUES ('other', 1, ?1)",
            [chrono::Utc::now().timestamp() + 60],
        )
        .unwrap();
        let db = Arc::new(std::sync::Mutex::new(conn));
        let events = Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open_in_memory().unwrap(),
        ));
        let snapshot = Arc::new(RwLock::new(Snapshot::new(
            &[0; CALENDAR_DIGITS],
            0,
            &BigUint::from_u128(1),
        )));
        let uptime = Uptime {
            previous_nanos: 0,
            started: Instant::now(),
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "calendar.test".parse().unwrap());
        headers.insert(header::ORIGIN, "https://calendar.test".parse().unwrap());
        headers.insert(header::COOKIE, "eternity_session=token".parse().unwrap());
        let request = ServerRequest {
            method: Method::POST,
            url: "/api/account/password".into(),
            headers,
            remote: "127.0.0.1:1234".parse().unwrap(),
            body: std::io::Cursor::new(
                br#"{"current_password":"old password","new_password":"new password"}"#.to_vec(),
            ),
        };
        assert_eq!(
            handle_request(request, &snapshot, &events, &db, &uptime).status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        let conn = db.lock().unwrap();
        let actual: String = conn
            .query_row(
                "SELECT password_hash FROM accounts WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(actual, old_hash);
    }

    #[test]
    fn account_password_policy_rejects_legacy_login() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE accounts (id INTEGER PRIMARY KEY, nickname TEXT UNIQUE, password_salt TEXT, password_hash TEXT); CREATE TABLE account_sessions (token_hash TEXT, account_id INTEGER, expires_at INTEGER); CREATE TABLE account_attempts (ip TEXT, attempted_at INTEGER);").unwrap();
        let salt = [7u8; 16];
        let legacy = "старыйпароль";
        let salt_hex: String = salt.iter().map(|b| format!("{b:02x}")).collect();
        conn.execute(
            "INSERT INTO accounts VALUES (1, 'legacy', ?1, ?2)",
            rusqlite::params![salt_hex, password_hash(legacy, &salt)],
        )
        .unwrap();
        let db = Arc::new(std::sync::Mutex::new(conn));
        let events = Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open_in_memory().unwrap(),
        ));
        let snapshot = Arc::new(RwLock::new(Snapshot::new(
            &[0; CALENDAR_DIGITS],
            0,
            &BigUint::from_u128(1),
        )));
        let uptime = Uptime {
            previous_nanos: 0,
            started: Instant::now(),
        };
        let send = |path: &str, password: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, "calendar.test".parse().unwrap());
            headers.insert(header::ORIGIN, "https://calendar.test".parse().unwrap());
            let body = serde_json::json!({"nickname": "legacy", "password": password}).to_string();
            let request = ServerRequest {
                method: Method::POST,
                url: path.into(),
                headers,
                remote: "127.0.0.1:1234".parse().unwrap(),
                body: std::io::Cursor::new(body.into_bytes()),
            };
            handle_request(request, &snapshot, &events, &db, &uptime).status()
        };
        assert_eq!(send("/api/account/login", legacy), StatusCode::BAD_REQUEST);
        assert_eq!(
            send("/api/account/login", &"a".repeat(129)),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            send("/api/account/register", legacy),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            send("/api/account/register", &"a".repeat(129)),
            StatusCode::BAD_REQUEST
        );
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
    fn comment_and_vote_checks_are_transactional_and_foreign_keys_are_enabled() {
        let db = Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open_in_memory().unwrap(),
        ));
        db.lock().unwrap().execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE comments (id TEXT PRIMARY KEY, parent_id TEXT, nickname TEXT NOT NULL, message TEXT NOT NULL, eternity_date TEXT NOT NULL, utc_date TEXT NOT NULL, owner_account_id INTEGER);
             CREATE TABLE comment_votes (comment_id TEXT NOT NULL REFERENCES comments(id), voter_key TEXT NOT NULL, direction INTEGER NOT NULL, PRIMARY KEY(comment_id, voter_key));
             CREATE TABLE guest_comments (ip TEXT NOT NULL, created_at INTEGER NOT NULL);",
        ).unwrap();
        let comment = Comment {
            id: "parent".into(),
            parent_id: None,
            nickname: "n".into(),
            message: "m".into(),
            eternity_date: "e".into(),
            utc_date: "u".into(),
            upvotes: 0,
            downvotes: 0,
            owner_account_id: None,
        };
        assert!(save_comment(&db, &comment, "192.0.2.1", 1000, true, None).unwrap());
        let mut reply = comment.clone();
        reply.id = "reply".into();
        reply.parent_id = Some("missing".into());
        assert!(!save_comment(&db, &reply, "192.0.2.1", 1001, true, None).unwrap());
        let vote = VoteInput {
            comment_id: "missing".into(),
            voter_key: "ip:1".into(),
            direction: 1,
        };
        assert!(save_vote(&db, &vote, None).is_err());
        let enabled: i64 = db
            .lock()
            .unwrap()
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(enabled, 1);
        let guest_count: i64 = db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM guest_comments", [], |row| row.get(0))
            .unwrap();
        assert_eq!(guest_count, 1);
    }

    #[test]
    fn comment_pages_keep_snapshot_replies_and_votes() {
        let db = Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open_in_memory().unwrap(),
        ));
        {
            let conn = db.lock().unwrap();
            conn.execute_batch("CREATE TABLE comments (id TEXT PRIMARY KEY, parent_id TEXT, nickname TEXT, message TEXT, eternity_date TEXT, utc_date TEXT, owner_account_id INTEGER); CREATE TABLE comment_votes (comment_id TEXT, voter_key TEXT, direction INTEGER, PRIMARY KEY(comment_id, voter_key));").unwrap();
            for i in 0..65 {
                conn.execute(
                    "INSERT INTO comments VALUES (?1, ?2, 'n', 'm', 'e', 'u', NULL)",
                    rusqlite::params![format!("c{i}"), (i == 30).then_some("c0")],
                )
                .unwrap();
            }
            conn.execute("INSERT INTO comment_votes VALUES ('c30', 'v', 1)", [])
                .unwrap();
        }
        let first = list_comments(&db, None).unwrap();
        assert_eq!(first.comments.len(), 30);
        db.lock()
            .unwrap()
            .execute(
                "INSERT INTO comments VALUES ('new', NULL, 'n', 'm', 'e', 'u', NULL)",
                [],
            )
            .unwrap();
        let second = list_comments(&db, first.next_cursor.as_deref()).unwrap();
        assert_eq!(second.comments.len(), 30);
        assert_eq!(second.comments[0].parent_id.as_deref(), Some("c0"));
        assert_eq!(second.comments[0].upvotes, 1);
        let last = list_comments(&db, second.next_cursor.as_deref()).unwrap();
        assert_eq!(last.comments.len(), 5);
        assert!(last.next_cursor.is_none());
        let newer = list_comments_since(&db, None, Some(&first.latest_cursor)).unwrap();
        assert_eq!(newer.comments.len(), 1);
        assert_eq!(newer.comments[0].id, "new");
        assert!(list_comments_since(&db, None, Some("invalid")).is_err());
        assert!(matches!(
            list_comments(&db, Some("invalid")),
            Err(CommentPageError::InvalidCursor)
        ));
    }

    #[test]
    fn registered_comment_limit_covers_replies_and_rolls_back() {
        let db = Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open_in_memory().unwrap(),
        ));
        db.lock().unwrap().execute_batch("CREATE TABLE comments (id TEXT PRIMARY KEY, parent_id TEXT, nickname TEXT, message TEXT, eternity_date TEXT, utc_date TEXT, owner_account_id INTEGER); CREATE TABLE account_comments (account_id INTEGER, created_at INTEGER); CREATE TABLE guest_comments (ip TEXT, created_at INTEGER);").unwrap();
        let mut comment = Comment {
            id: "root".into(),
            parent_id: None,
            nickname: "n".into(),
            message: "m".into(),
            eternity_date: "e".into(),
            utc_date: "u".into(),
            upvotes: 0,
            downvotes: 0,
            owner_account_id: Some(1),
        };
        assert!(save_comment(&db, &comment, "", 1000, false, None).unwrap());
        comment.parent_id = Some("root".into());
        for i in 1..256 {
            comment.id = format!("c{i}");
            assert!(save_comment(&db, &comment, "", 1000, false, None).unwrap());
        }
        comment.id = "overflow".into();
        assert!(!save_comment(&db, &comment, "", 4599, false, None).unwrap());
        comment.owner_account_id = Some(2);
        assert!(save_comment(&db, &comment, "", 4599, false, None).unwrap());
        comment.owner_account_id = Some(1);
        comment.id = "expired".into();
        assert!(save_comment(&db, &comment, "", 4600, false, None).unwrap());
        assert!(save_comment(&db, &comment, "", 4600, false, None).is_err());
        let count: i64 = db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM account_comments WHERE account_id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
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
    fn big_integer_ignores_inactive_limbs() {
        let mut stale = BigUint::from_limbs(&[5, 1]);
        stale.div_small(2);
        let clean = BigUint::from_u128((1u128 << 63) + 2);
        assert_eq!(stale, clean);
        let mut value = BigUint::from_limbs(&[0, 2]);
        stale.limbs[1] = 123;
        value.sub_assign(&stale);
        assert_eq!(value, BigUint::from_u128((3u128 << 63) - 2));
    }

    #[test]
    fn number_delta_handles_limb_carry_and_large_values() {
        let previous = BigUint::from_limbs(&[u64::MAX - 2]);
        let current = BigUint::from_limbs(&[2, 1]);
        assert_eq!(number_delta_u128(&current, &previous), 5);

        let previous = BigUint::from_limbs(&[7, 9]);
        let current = BigUint::from_limbs(&[11, 9]);
        assert_eq!(number_delta_u128(&current, &previous), 4);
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
    fn sieve_jump_matches_classic_steps() {
        const TEST_BITS: usize = SIEVE_BITS;
        let candidates = sieve_candidates();
        for index in (0..candidates.len()).step_by(4093) {
            let residue = candidates.residue(index) as usize;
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
        let mut cal = [0; CALENDAR_DIGITS];
        cal[0] = u128::MAX - 1;
        advance_calendar(&mut cal);
        assert_eq!(cal[0], 0);
        assert_eq!(cal[1], 1);
        let mut full = [u128::MAX - 1; CALENDAR_DIGITS];
        full[6] = 4;
        advance_calendar(&mut full);
        assert_eq!(full, [0, 0, 0, 0, 0, 0, 5]);
        let mut full = [u128::MAX - 1; CALENDAR_DIGITS];
        advance_calendar(&mut full);
        assert_eq!(full, [0; CALENDAR_DIGITS]);
    }

    #[test]
    fn versioned_state_round_trip_and_validation() {
        let cal = [1, 2, 3, 4, 5, 6, 7];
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
                let mut cal = [u128::MAX - 1; CALENDAR_DIGITS];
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
        let mut uncovered = 0;
        let mut cursor = SieveCursor::new(0);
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
            assert_eq!(cursor.distance(residue) == 0, !covered, "residue={residue}");
            if cursor.distance(residue) == 0 {
                cursor.advance();
            }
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

        let valid_cache = fs::read(&path).unwrap();
        for index in [0, candidates.len() / 2, candidates.len() - 1] {
            let mut missing_entry = valid_cache.clone();
            let start = SIEVE_CACHE_HEADER_SIZE as usize + (index + index / 256 + 1) * 8;
            missing_entry.drain(start..start + 8);
            missing_entry[16..24].copy_from_slice(&((candidates.len() - 1) as u64).to_le_bytes());
            fs::write(&path, missing_entry).unwrap();
            assert!(load_sieve_cache(&path, 8).is_none(), "index={index}");
        }

        let mut legacy_cache = valid_cache.clone();
        legacy_cache[8..12].copy_from_slice(&2u32.to_le_bytes());
        legacy_cache.truncate(legacy_cache.len() - 32);
        fs::write(&path, legacy_cache).unwrap();
        assert!(load_sieve_cache(&path, 8).is_none());

        let mut bad_precomputation = valid_cache;
        bad_precomputation[SIEVE_CACHE_HEADER_SIZE as usize + 4] ^= 1;
        fs::write(&path, bad_precomputation).unwrap();
        assert!(load_sieve_cache(&path, 8).is_none());

        fs::write(&path, b"ETRSIEVE\x01").unwrap();
        assert!(load_sieve_cache(&path, 8).is_none());

        let _ = fs::remove_file(path);
        let _ = fs::remove_file(temp_path);
    }

    #[test]
    fn full_size_sieve_cache_loads_when_present() {
        let path = Path::new("sieve_cache_packed64.bin");
        if path.exists() {
            let candidates = load_sieve_cache(path, SIEVE_BITS)
                .expect("generated full-size sieve cache must validate");
            assert!(candidates.len() > 0);
        }
    }

    #[test]
    fn candidate_cursor_matches_candidate_distances() {
        let candidates = sieve_candidates();
        for index in 0..candidates.len() {
            let residue = candidates.residue(index) as usize;
            let mut cursor = SieveCursor {
                candidates,
                index,
                residue: candidates.residue(index),
            };
            assert_eq!(cursor.distance(residue), 0);
            cursor.advance();
            let next_residue = candidates.residue(cursor.index) as usize;
            let expected = (next_residue + SIEVE_SIZE - residue) & (SIEVE_SIZE - 1);
            assert_eq!(cursor.distance(next_residue), 0);
            assert_eq!(expected > 0, candidates.len() > 1);
        }
    }

    #[test]
    fn interrupted_states_resume_and_counterexample_is_not_counted() {
        for start in 1..=12 {
            let mut cal = [0; CALENDAR_DIGITS];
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
        let mut cal = [0; CALENDAR_DIGITS];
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
        assert_eq!(cal, [0; CALENDAR_DIGITS]);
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
            &[0; CALENDAR_DIGITS],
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
        comments.lock().unwrap().execute_batch("PRAGMA foreign_keys = ON; CREATE TABLE comments (id TEXT PRIMARY KEY, parent_id TEXT, nickname TEXT NOT NULL, message TEXT NOT NULL, eternity_date TEXT NOT NULL, utc_date TEXT NOT NULL, owner_account_id INTEGER); CREATE TABLE comment_votes (comment_id TEXT NOT NULL, voter_key TEXT NOT NULL, direction INTEGER NOT NULL, PRIMARY KEY(comment_id, voter_key), FOREIGN KEY(comment_id) REFERENCES comments(id)); CREATE TABLE accounts (id INTEGER PRIMARY KEY, nickname TEXT NOT NULL, password_salt TEXT NOT NULL, password_hash TEXT NOT NULL); CREATE TABLE account_sessions (token_hash TEXT PRIMARY KEY, account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, expires_at INTEGER NOT NULL); CREATE TABLE guest_comments (ip TEXT NOT NULL, created_at INTEGER NOT NULL);").unwrap();
        let (status, _, body) = response("/api/state", &shared, &conn, &comments, &uptime);
        assert_eq!(status, 200);
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["current_number"], "1");
        assert_eq!(value["total_uptime_seconds"], "9007199254740993");
        assert_eq!(value["calendar"].as_array().unwrap().len(), CALENDAR_DIGITS);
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
            started: Instant::now()
                .checked_sub(Duration::from_millis(1500))
                .unwrap_or_else(Instant::now),
        };
        let cal = [3; CALENDAR_DIGITS];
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

    #[test]
    fn state_checksum_and_legacy_compatibility() {
        let mut bytes = Vec::new();
        write_state(
            &mut bytes,
            &[3; CALENDAR_DIGITS],
            7,
            &BigUint::from_u128(42),
            123,
        )
        .unwrap();
        assert!(read_state(&bytes[..], bytes.len() as u64).is_ok());
        let mut corrupt = bytes.clone();
        corrupt[20] ^= 1;
        assert_eq!(
            read_state(&corrupt[..], corrupt.len() as u64)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        corrupt = bytes.clone();
        let last = corrupt.len() - 1;
        corrupt[last] ^= 1;
        assert!(read_state(&corrupt[..], corrupt.len() as u64).is_err());
        let mut legacy = Vec::new();
        legacy.extend_from_slice(&STATE_MARKER);
        legacy.push(1);
        for value in [3u128; 8] {
            legacy.extend_from_slice(&value.to_le_bytes());
        }
        legacy.extend_from_slice(&7u128.to_le_bytes());
        legacy.extend_from_slice(&1u64.to_le_bytes());
        legacy.extend_from_slice(&42u64.to_le_bytes());
        legacy.extend_from_slice(&123u128.to_le_bytes());
        let state = read_state(&legacy[..], legacy.len() as u64).unwrap();
        assert_eq!(state.0, [3; CALENDAR_DIGITS]);
        assert_eq!(state.1, 7);
        assert_eq!(state.2, BigUint::from_u128(42));
    }

    #[test]
    fn failed_state_write_preserves_existing_file() {
        let path = std::env::temp_dir().join(format!(
            "eternity-state-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let temp = path.join("missing").join("state.tmp");
        fs::write(&path, b"existing state").unwrap();
        let uptime = Uptime {
            previous_nanos: 0,
            started: Instant::now(),
        };
        assert!(
            save_state_to(
                &path,
                &temp,
                &[0; CALENDAR_DIGITS],
                0,
                &BigUint::from_u128(1),
                &uptime
            )
            .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), b"existing state");
        fs::remove_file(path).unwrap();
    }
}

/// Atomically saves state to a binary file.
fn save_state_at(
    state_file: &str,
    temp_file: &str,
    cal: &[u128; CALENDAR_DIGITS],
    iter: u128,
    current: &BigUint,
    uptime: &Uptime,
) -> io::Result<()> {
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    save_state_to(
        Path::new(state_file),
        Path::new(temp_file),
        cal,
        iter,
        current,
        uptime,
    )
}

#[derive(Clone, Copy)]
struct SaveRequest {
    cal: [u128; CALENDAR_DIGITS],
    iter: u128,
    current: BigUint,
}

fn start_save_worker(
    state_file: &'static str,
    temp_file: &'static str,
    uptime: Arc<Uptime>,
) -> (mpsc::SyncSender<SaveRequest>, std::thread::JoinHandle<()>) {
    let (sender, receiver) = mpsc::sync_channel::<SaveRequest>(1);
    let worker = std::thread::spawn(move || {
        while let Ok(request) = receiver.recv() {
            if let Err(error) = save_state_at(
                state_file,
                temp_file,
                &request.cal,
                request.iter,
                &request.current,
                &uptime,
            ) {
                eprintln!("[ERROR] Saving state: {error}");
            }
        }
    });
    (sender, worker)
}

fn request_save(
    sender: &mpsc::SyncSender<SaveRequest>,
    cal: &[u128; CALENDAR_DIGITS],
    iter: u128,
    current: &BigUint,
) {
    let request = SaveRequest {
        cal: *cal,
        iter,
        current: *current,
    };
    match sender.try_send(request) {
        Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
        Err(mpsc::TrySendError::Disconnected(_)) => eprintln!("[ERROR] State save worker stopped"),
    }
}

fn save_state_to(
    path: &Path,
    temp: &Path,
    cal: &[u128; CALENDAR_DIGITS],
    iter: u128,
    current: &BigUint,
    uptime: &Uptime,
) -> io::Result<()> {
    let result = (|| {
        let nanos = uptime.nanos()?;
        let mut file = File::create(temp)?;
        write_state(&mut file, cal, iter, current, nanos)?;
        file.sync_all()?;
        drop(file);
        fs::rename(temp, path)?;
        #[cfg(unix)]
        File::open(
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?
        .sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn write_state(
    mut file: impl Write,
    cal: &[u128; CALENDAR_DIGITS],
    iter: u128,
    current: &BigUint,
    uptime_nanos: u128,
) -> io::Result<()> {
    let mut payload = Vec::new();
    let file_out = &mut file;
    let file = &mut payload;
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
    let checksum = Sha256::digest(&payload);
    file_out.write_all(&payload)?;
    file_out.write_all(&checksum)?;
    Ok(())
}

/// Loads state from disk when the state file exists.
fn load_state_at(state_file: &str) -> io::Result<Option<SavedState>> {
    let file = match File::open(state_file) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let size = file.metadata()?.len();
    read_state(file, size).map(Some)
}

fn read_state(file: impl Read, size: u64) -> io::Result<SavedState> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid saved state");
    const MAX_STATE_SIZE: u64 = 17 + 8 * 16 + 24 + 16 + MAX_LIMBS as u64 * 8 + 32;
    if size > MAX_STATE_SIZE {
        return Err(invalid());
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(MAX_STATE_SIZE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size || bytes.len() < 17 {
        return Err(invalid());
    }
    let payload_len = match bytes[16] {
        1 => bytes.len(),
        2 if bytes.len() >= 32 => {
            let payload_len = bytes.len() - 32;
            if Sha256::digest(&bytes[..payload_len]).as_slice() != &bytes[payload_len..] {
                return Err(invalid());
            }
            payload_len
        }
        STATE_VERSION if bytes.len() >= 32 => {
            let payload_len = bytes.len() - 32;
            if Sha256::digest(&bytes[..payload_len]).as_slice() != &bytes[payload_len..] {
                return Err(invalid());
            }
            payload_len
        }
        _ => return Err(invalid()),
    };
    let size = payload_len as u64;
    let mut file = &bytes[..payload_len];
    let mut buf16 = [0u8; 16];
    let mut buf8 = [0u8; 8];

    file.read_exact(&mut buf16)?;
    if buf16 != STATE_MARKER {
        return Err(invalid());
    }
    let mut version = [0u8; 1];
    file.read_exact(&mut version)?;
    if !matches!(version[0], 1 | 2 | STATE_VERSION) {
        return Err(invalid());
    }
    let calendar_digits = if version[0] == STATE_VERSION {
        CALENDAR_DIGITS
    } else {
        8
    };
    let mut stored_cal = [0u128; 8];
    for item in &mut stored_cal[..calendar_digits] {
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
        .checked_sub(17 + calendar_digits as u64 * 16 + 24 + 16)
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
    let mut cal = [0u128; CALENDAR_DIGITS];
    cal.copy_from_slice(&stored_cal[..CALENDAR_DIGITS]);
    Ok((cal, iter, BigUint { limbs, len }, uptime))
}

#[derive(Clone, Serialize, Deserialize)]
struct Snapshot {
    instance_id: String,
    sequence: u64,
    current_number: String,
    calendar: [String; CALENDAR_DIGITS],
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
    fn new(cal: &[u128; CALENDAR_DIGITS], iter: u128, current: &BigUint) -> Self {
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
        cal: &[u128; CALENDAR_DIGITS],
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
    #[serde(default = "missing_account_expectation")]
    expected_nickname: serde_json::Value,
}

fn missing_account_expectation() -> serde_json::Value {
    serde_json::Value::Bool(false)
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

fn valid_new_password(password: &str) -> bool {
    password.is_ascii() && (10..=128).contains(&password.len())
}

fn origin_matches_host(headers: &HeaderMap) -> bool {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let Some(origin) = origin else { return false };
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    origin
        .split_once("://")
        .is_some_and(|(_, authority)| authority.trim_end_matches('/').eq_ignore_ascii_case(host))
}

fn client_ip(request: &ServerRequest) -> String {
    let remote = request.remote.ip().to_string();
    let trusted = {
        std::env::var("TRUSTED_PROXY")
            .ok()
            .is_some_and(|list| list.split(',').map(str::trim).any(|trusted| trusted == remote))
    };
    if !trusted {
        return remote;
    }
    let headers = request.headers();
    let forwarded = headers
        .get("X-Forwarded-For")
        .and_then(|header| header.to_str().ok())
        .map(|value| value.split(',').next_back().unwrap_or_default().trim())
        .filter(|value| value.parse::<std::net::IpAddr>().is_ok());
    forwarded.map(str::to_string).unwrap_or(remote)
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

#[cfg(test)]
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

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then(|| value.to_string()))
}

fn session_account(
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    headers: &HeaderMap,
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

fn session_valid(
    conn: &rusqlite::Connection,
    account_id: i64,
    token_hash: &str,
) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM account_sessions WHERE account_id = ?1 AND token_hash = ?2 AND expires_at > ?3)", rusqlite::params![account_id, token_hash, chrono::Utc::now().timestamp()], |row| row.get(0))
}

fn token_hash(headers: &HeaderMap) -> Option<String> {
    cookie_value(headers, "eternity_session")
        .map(|token| format!("{:x}", Sha256::digest(token.as_bytes())))
}

fn salt_bytes(salt: &str) -> Vec<u8> {
    salt.as_bytes()
        .as_chunks::<2>().0.iter()
        .filter_map(|pair| {
            std::str::from_utf8(pair)
                .ok()
                .and_then(|s| u8::from_str_radix(s, 16).ok())
        })
        .collect()
}

fn create_session(conn: &rusqlite::Connection, account_id: i64) -> rusqlite::Result<String> {
    let token = random_token().map_err(|_| rusqlite::Error::InvalidQuery)?;
    let token_hash = format!("{:x}", Sha256::digest(token.as_bytes()));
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

#[derive(Serialize)]
struct CommentPage {
    comments: Vec<Comment>,
    next_cursor: Option<String>,
    latest_cursor: String,
}

#[derive(Debug)]
enum CommentPageError {
    InvalidCursor,
    Database(rusqlite::Error),
}

impl From<rusqlite::Error> for CommentPageError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

#[cfg(test)]
fn list_comments(
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    cursor: Option<&str>,
) -> Result<CommentPage, CommentPageError> {
    list_comments_since(db, cursor, None)
}

fn list_comments_since(
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    cursor: Option<&str>,
    since: Option<&str>,
) -> Result<CommentPage, CommentPageError> {
    if cursor.is_some() && since.is_some() {
        return Err(CommentPageError::InvalidCursor);
    }
    let since = since
        .map(|value| {
            value
                .parse::<i64>()
                .ok()
                .filter(|value| *value >= 0)
                .ok_or(CommentPageError::InvalidCursor)
        })
        .transpose()?;
    let bounds = cursor
        .map(|cursor| {
            let (after, upper) = cursor
                .split_once('-')
                .ok_or(CommentPageError::InvalidCursor)?;
            let after = after
                .parse::<i64>()
                .map_err(|_| CommentPageError::InvalidCursor)?;
            let upper = upper
                .parse::<i64>()
                .map_err(|_| CommentPageError::InvalidCursor)?;
            if after <= 0 || upper < after {
                return Err(CommentPageError::InvalidCursor);
            }
            Ok((after, upper))
        })
        .transpose()?;
    let conn = db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
    let (after, upper) = match bounds {
        Some(bounds) => bounds,
        None => (
            since.unwrap_or(0),
            conn.query_row("SELECT COALESCE(MAX(rowid), 0) FROM comments", [], |row| {
                row.get(0)
            })?,
        ),
    };
    if after > upper {
        return Err(CommentPageError::InvalidCursor);
    }
    let mut stmt = conn.prepare("SELECT c.rowid, c.id, c.parent_id, c.nickname, c.message, c.eternity_date, c.utc_date, (SELECT COUNT(*) FROM comment_votes v WHERE v.comment_id = c.id AND v.direction = 1), (SELECT COUNT(*) FROM comment_votes v WHERE v.comment_id = c.id AND v.direction = -1), c.owner_account_id FROM comments c WHERE c.rowid > ?1 AND c.rowid <= ?2 ORDER BY c.rowid LIMIT 31")?;
    let rows = stmt.query_map(rusqlite::params![after, upper], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            Comment {
                id: row.get(1)?,
                parent_id: row.get(2)?,
                nickname: row.get(3)?,
                message: row.get(4)?,
                eternity_date: row.get(5)?,
                utc_date: row.get(6)?,
                upvotes: row.get(7)?,
                downvotes: row.get(8)?,
                owner_account_id: row.get(9)?,
            },
        ))
    })?;
    let mut rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    let has_more = rows.len() > 30;
    rows.truncate(30);
    let latest_cursor = if since.is_some() && has_more {
        rows.last().map(|(id, _)| *id).unwrap_or(after)
    } else {
        upper
    }
    .to_string();
    let next_cursor = if has_more {
        rows.last().map(|(id, _)| format!("{id}-{upper}"))
    } else {
        None
    };
    Ok(CommentPage {
        comments: rows.into_iter().map(|(_, comment)| comment).collect(),
        next_cursor,
        latest_cursor,
    })
}

fn save_vote(
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    vote: &VoteInput,
    auth: Option<(i64, &str)>,
) -> rusqlite::Result<(i64, i64)> {
    let mut conn = db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some((id, token)) = auth
        && !session_valid(&tx, id, token)?
    {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM comments WHERE id = ?1)",
        [&vote.comment_id],
        |row| row.get(0),
    )?;
    if !exists {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    tx.execute("INSERT INTO comment_votes (comment_id, voter_key, direction) VALUES (?1, ?2, ?3) ON CONFLICT(comment_id, voter_key) DO UPDATE SET direction = excluded.direction", rusqlite::params![vote.comment_id, vote.voter_key, vote.direction])?;
    let counts = tx.query_row("SELECT COALESCE(SUM(direction = 1), 0), COALESCE(SUM(direction = -1), 0) FROM comment_votes WHERE comment_id = ?1", [&vote.comment_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    tx.commit()?;
    Ok(counts)
}

fn save_comment(
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    comment: &Comment,
    ip: &str,
    now: i64,
    reserve_guest: bool,
    auth: Option<&str>,
) -> rusqlite::Result<bool> {
    let mut conn = db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some(token) = auth {
        let id = comment
            .owner_account_id
            .ok_or(rusqlite::Error::InvalidQuery)?;
        if !session_valid(&tx, id, token)? {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
    }
    if let Some(parent_id) = &comment.parent_id {
        let parent_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM comments WHERE id = ?1)",
            [parent_id],
            |row| row.get(0),
        )?;
        if !parent_exists {
            tx.rollback()?;
            return Ok(false);
        }
    }
    if !reserve_guest {
        let account_id = comment
            .owner_account_id
            .ok_or(rusqlite::Error::InvalidQuery)?;
        tx.execute(
            "DELETE FROM account_comments WHERE created_at <= ?1",
            [now - 3600],
        )?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM account_comments WHERE account_id = ?1 AND created_at > ?2",
            rusqlite::params![account_id, now - 3600],
            |row| row.get(0),
        )?;
        if count >= 256 {
            tx.rollback()?;
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO account_comments (account_id, created_at) VALUES (?1, ?2)",
            rusqlite::params![account_id, now],
        )?;
    }
    if reserve_guest {
        tx.execute(
            "DELETE FROM guest_comments WHERE created_at <= ?1",
            [now - 3600],
        )?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM guest_comments WHERE ip = ?1 AND created_at > ?2",
            rusqlite::params![ip, now - 3600],
            |row| row.get(0),
        )?;
        if count >= 10 {
            tx.rollback()?;
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO guest_comments (ip, created_at) VALUES (?1, ?2)",
            rusqlite::params![ip, now],
        )?;
    }
    tx.execute(
        "INSERT INTO comments (id, parent_id, nickname, message, eternity_date, utc_date, owner_account_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![comment.id, comment.parent_id, comment.nickname, comment.message, comment.eternity_date, comment.utc_date, comment.owner_account_id],
    )?;
    tx.commit()?;
    Ok(true)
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
            let state = match snapshot.read() {
                Ok(state) => state.clone(),
                Err(error) => error.into_inner().clone(),
            };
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
        "/api/comments" => match list_comments_since(
            comments_db,
            path.split_once('?')
                .and_then(|(_, query)| {
                    form_urlencoded::parse(query.as_bytes())
                        .find(|(key, _)| key == "cursor")
                        .map(|(_, value)| value.into_owned())
                })
                .as_deref(),
            path.split_once('?')
                .and_then(|(_, query)| {
                    form_urlencoded::parse(query.as_bytes())
                        .find(|(key, _)| key == "after")
                        .map(|(_, value)| value.into_owned())
                })
                .as_deref(),
        ) {
            Ok(items) => json(serde_json::to_value(items).unwrap()),
            Err(CommentPageError::InvalidCursor) => (
                400,
                "application/json; charset=utf-8",
                b"{\"error\":\"invalid_cursor\"}".to_vec(),
            ),
            Err(CommentPageError::Database(error)) => {
                eprintln!("[ERROR] Comments SQLite: {error}");
                (500, "text/plain; charset=utf-8", b"Database error".to_vec())
            }
        },
        path if path.starts_with("/api/comments/") && path.ends_with("/vote") => (
            405,
            "text/plain; charset=utf-8",
            b"Method not allowed".to_vec(),
        ),
        "/api/config" => json(serde_json::json!({
            "source_url": std::env::var("SOURCE_URL")
                .ok()
                .filter(|url| !url.is_empty())
                .unwrap_or_else(|| "https://github.com/Daniil345cx/eternity-calendar".to_owned()),
        })),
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

#[derive(Clone)]
struct ServerState {
    snapshot: Arc<RwLock<Snapshot>>,
    db: Arc<std::sync::Mutex<rusqlite::Connection>>,
    comments_db: Arc<std::sync::Mutex<rusqlite::Connection>>,
    uptime: Arc<Uptime>,
    permits: Arc<tokio::sync::Semaphore>,
    ws_permits: Arc<tokio::sync::Semaphore>,
}

fn encode_ws_state(snapshot: &Snapshot, uptime: &Uptime) -> io::Result<Vec<u8>> {
    let mut frame = Vec::new();
    frame.push(1);
    frame.push(u8::from(snapshot.running));
    frame.extend_from_slice(&snapshot.sequence.to_le_bytes());
    frame.extend_from_slice(&snapshot.speed.to_le_bytes());
    frame.extend_from_slice(&chrono::Utc::now().timestamp().to_le_bytes());
    let uptime_seconds = (uptime.nanos()? / 1_000_000_000).to_string();
    for value in std::iter::once(&snapshot.instance_id)
        .chain(std::iter::once(&snapshot.current_number))
        .chain(snapshot.calendar.iter())
        .chain(std::iter::once(&snapshot.progress))
        .chain(std::iter::once(&uptime_seconds))
    {
        let length = u16::try_from(value.len()).map_err(io::Error::other)?;
        frame.extend_from_slice(&length.to_le_bytes());
        frame.extend_from_slice(value.as_bytes());
    }
    Ok(frame)
}

async fn websocket_state(State(state): State<ServerState>, ws: WebSocketUpgrade) -> Response {
    let permit = match state.ws_permits.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    ws.max_message_size(1024)
        .max_frame_size(1024)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            serve_websocket(socket, state).await;
        })
}

async fn serve_websocket(mut socket: WebSocket, state: ServerState) {
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = interval.tick() => {
                let frame = {
                    let snapshot = state.snapshot.read().unwrap_or_else(|error| error.into_inner());
                    encode_ws_state(&snapshot, &state.uptime)
                };
                let Ok(frame) = frame else { break };
                if !matches!(tokio::time::timeout(Duration::from_secs(5), socket.send(Message::Binary(frame.into()))).await, Ok(Ok(()))) {
                    break;
                }
            }
            message = socket.recv() => match message {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(Message::Text(_) | Message::Binary(_))) => break,
                Some(Ok(_)) => {}
            }
        }
    }
}

struct ServerRequest {
    method: Method,
    url: String,
    headers: HeaderMap,
    remote: std::net::SocketAddr,
    body: std::io::Cursor<Vec<u8>>,
}

impl ServerRequest {
    fn method(&self) -> &Method {
        &self.method
    }
    fn url(&self) -> &str {
        &self.url
    }
    fn headers(&self) -> &HeaderMap {
        &self.headers
    }
    fn as_reader(&mut self) -> &mut impl Read {
        &mut self.body
    }
}

async fn axum_request(
    State(state): State<ServerState>,
    ConnectInfo(remote): ConnectInfo<std::net::SocketAddr>,
    request: Request<Body>,
) -> Response {
    let permit = match state.permits.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .body(Body::empty())
                .unwrap();
        }
    };
    let (parts, body) = request.into_parts();
    let is_comment_post = parts.method == Method::POST && parts.uri.path() == "/api/comments";
    let limit = if is_comment_post {
        MAX_COMMENT_REQUEST_BYTES
    } else {
        2048
    };
    let body = match tokio::time::timeout(
        Duration::from_secs(10),
        axum::body::to_bytes(body, limit),
    )
    .await
    {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => {
            return Response::builder()
                .status(StatusCode::PAYLOAD_TOO_LARGE)
                .body(Body::empty())
                .unwrap();
        }
        Err(_) => {
            return Response::builder()
                .status(StatusCode::REQUEST_TIMEOUT)
                .body(Body::empty())
                .unwrap();
        }
    };
    let request = ServerRequest {
        method: parts.method,
        url: parts
            .uri
            .path_and_query()
            .map(|v| v.as_str())
            .unwrap_or("/")
            .to_owned(),
        headers: parts.headers,
        remote,
        body: std::io::Cursor::new(body.to_vec()),
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        handle_request(
            request,
            &state.snapshot,
            &state.db,
            &state.comments_db,
            &state.uptime,
        )
    })
    .await
    {
        Ok(response) => response,
        Err(_) => Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(Body::empty())
            .unwrap(),
    }
}

async fn serve_http_connection(
    stream: tokio::net::TcpStream,
    remote: std::net::SocketAddr,
    app: Router,
) {
    let service = app.layer(axum::Extension(ConnectInfo(remote)));
    let io = hyper_util::rt::TokioIo::new(stream);
    let service = hyper_util::service::TowerToHyperService::new(service);
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(Duration::from_secs(10))
        .keep_alive(false);
    let _ = builder.serve_connection(io, service).with_upgrades().await;
}

fn serve(address: &str, state: ServerState) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Cannot create HTTP runtime");
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(address).await.unwrap_or_else(|e| panic!("Cannot listen on {address}: {e}"));
        let app = Router::new().route("/ws/state", get(websocket_state)).fallback(axum_request).with_state(state);
        let connections = Arc::new(tokio::sync::Semaphore::new(128));
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, remote) = match accepted { Ok(pair) => pair, Err(error) => { eprintln!("[ERROR] HTTP accept: {error}"); continue; } };
                    let permit = match connections.clone().try_acquire_owned() { Ok(permit) => permit, Err(_) => continue };
                    let app = app.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        serve_http_connection(stream, remote, app).await;
                    });
                }
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    if SHUTDOWN.load(AtomicOrdering::Relaxed) { break; }
                }
            }
        }
    });
}

fn handle_request(
    mut request: ServerRequest,
    snapshot: &Arc<RwLock<Snapshot>>,
    db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    comments_db: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    uptime: &Uptime,
) -> Response {
    let method = request.method().clone();
    let url = request.url().to_string();
    let account = match session_account(comments_db, request.headers()) {
        Ok(account) => account,
        Err(_) => {
            return Response::builder()
                .status(500)
                .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                .body(Body::from("Database error"))
                .unwrap();
        }
    };
    let mut set_cookie = None;
    let (status, content_type, body) = if method == Method::GET {
        if url.split('?').next() == Some("/api/account") {
            (200, "application/json; charset=utf-8", serde_json::to_vec(&serde_json::json!({"nickname": account.as_ref().map(|(_, nickname)| nickname)})).unwrap())
        } else {
            response(&url, snapshot, db, comments_db, uptime)
        }
    } else if method == Method::POST
        && (url == "/api/account/register" || url == "/api/account/login")
    {
        let ip = client_ip(&request);
        if !origin_matches_host(request.headers()) {
            (
                403,
                "application/json; charset=utf-8",
                b"{\"error\":\"invalid_origin\"}".to_vec(),
            )
        } else if !check_account_attempt(comments_db, &ip) {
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
                        && valid_new_password(&input.password) =>
                {
                    let nickname = input.nickname.trim();
                    let result: rusqlite::Result<Option<String>> = (|| {
                        if url.ends_with("register") {
                            let mut salt = [0u8; 16];
                            getrandom::fill(&mut salt)
                                .map_err(|_| rusqlite::Error::InvalidQuery)?;
                            let salt_hex: String =
                                salt.iter().map(|b| format!("{b:02x}")).collect();
                            let hash = password_hash(&input.password, &salt);
                            let mut conn = comments_db
                                .lock()
                                .map_err(|_| rusqlite::Error::InvalidQuery)?;
                            let tx = conn.transaction_with_behavior(
                                rusqlite::TransactionBehavior::Immediate,
                            )?;
                            tx.execute_batch("CREATE TABLE IF NOT EXISTS account_id_sequence (last_id INTEGER NOT NULL); INSERT INTO account_id_sequence SELECT MAX(COALESCE((SELECT MAX(id) FROM accounts), 0), COALESCE((SELECT MAX(account_id) FROM account_comments), 0), COALESCE((SELECT MAX(CAST(substr(voter_key, 9) AS INTEGER)) FROM comment_votes WHERE voter_key GLOB 'account:[0-9]*'), 0)) WHERE NOT EXISTS (SELECT 1 FROM account_id_sequence);")?;
                            let id: i64 = tx.query_row("UPDATE account_id_sequence SET last_id = MAX(last_id, COALESCE((SELECT MAX(id) FROM accounts), 0)) + 1 RETURNING last_id", [], |row| row.get(0))?;
                            match tx.execute("INSERT INTO accounts (id, nickname, password_salt, password_hash) VALUES (?1, ?2, ?3, ?4)", rusqlite::params![id, nickname, salt_hex, hash]) {
                                Ok(_) => {
                                    let token = create_session(&tx, tx.last_insert_rowid())?;
                                    tx.commit()?;
                                    Ok(Some(token))
                                },
                                Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::ConstraintViolation => Ok(None),
                                Err(error) => Err(error),
                            }
                        } else {
                            let found = {
                                let conn = comments_db
                                    .lock()
                                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                                conn.query_row("SELECT id, password_salt, password_hash FROM accounts WHERE nickname = ?1 COLLATE NOCASE", [nickname], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))).optional()?
                            };
                            let (id, salt, expected) = found.unwrap_or_else(|| (0, "00000000000000000000000000000000".into(), "0000000000000000000000000000000000000000000000000000000000000000".into()));
                            if !password_matches(&input.password, &salt_bytes(&salt), &expected)
                                || id == 0
                            {
                                return Ok(None);
                            }
                            let mut conn = comments_db
                                .lock()
                                .map_err(|_| rusqlite::Error::InvalidQuery)?;
                            let tx = conn.transaction_with_behavior(
                                rusqlite::TransactionBehavior::Immediate,
                            )?;
                            let valid: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM accounts WHERE id = ?1 AND password_salt = ?2 AND password_hash = ?3)", rusqlite::params![id, salt, expected], |row| row.get(0))?;
                            if !valid {
                                return Ok(None);
                            }
                            let token = create_session(&tx, id)?;
                            tx.commit()?;
                            Ok(Some(token))
                        }
                    })();
                    match result {
                        Ok(Some(token)) => {
                            set_cookie = Some(session_cookie(&token, 60 * 60 * 24 * 30));
                            (
                                200,
                                "application/json; charset=utf-8",
                                b"{\"ok\":true}".to_vec(),
                            )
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
    } else if method == Method::POST && url == "/api/account/logout" {
        if !origin_matches_host(request.headers()) {
            (
                403,
                "application/json; charset=utf-8",
                b"{\"error\":\"invalid_origin\"}".to_vec(),
            )
        } else {
            let revoked = token_hash(request.headers()).map_or(Ok(()), |hash| {
                let conn = comments_db
                    .lock()
                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                conn.execute("DELETE FROM account_sessions WHERE token_hash = ?1", [hash])?;
                Ok::<_, rusqlite::Error>(())
            });
            if revoked.is_err() {
                return Response::builder()
                    .status(500)
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                    .body(Body::from("{\"error\":\"logout_failed\"}"))
                    .unwrap();
            }
            set_cookie = Some(session_cookie("", 0));
            (
                200,
                "application/json; charset=utf-8",
                b"{\"ok\":true}".to_vec(),
            )
        }
    } else if method == Method::POST && url == "/api/account/password" {
        let ip = client_ip(&request);
        if !origin_matches_host(request.headers()) {
            (
                403,
                "application/json; charset=utf-8",
                b"{\"error\":\"invalid_origin\"}".to_vec(),
            )
        } else if !check_account_attempt(comments_db, &ip) {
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
                    if valid_new_password(&input.current_password)
                        && valid_new_password(&input.new_password) =>
                {
                    let updated: rusqlite::Result<bool> = (|| {
                        let credentials = {
                            let conn = comments_db
                                .lock()
                                .map_err(|_| rusqlite::Error::InvalidQuery)?;
                            conn.query_row(
                            "SELECT password_salt, password_hash FROM accounts WHERE id = ?1",
                            [account_id],
                            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                        ).optional()?
                        };
                        let Some((salt_hex, expected)) = credentials else {
                            return Ok(false);
                        };
                        if !password_matches(
                            &input.current_password,
                            &salt_bytes(&salt_hex),
                            &expected,
                        ) {
                            return Ok(false);
                        }
                        let mut new_salt = [0u8; 16];
                        getrandom::fill(&mut new_salt)
                            .map_err(|_| rusqlite::Error::InvalidQuery)?;
                        let new_salt_hex: String =
                            new_salt.iter().map(|b| format!("{b:02x}")).collect();
                        let new_hash = password_hash(&input.new_password, &new_salt);
                        let Some(token_hash) = token_hash(request.headers()) else {
                            return Ok(false);
                        };
                        let mut conn = comments_db
                            .lock()
                            .map_err(|_| rusqlite::Error::InvalidQuery)?;
                        let tx = conn
                            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                        if !session_valid(&tx, account_id, &token_hash)? {
                            return Ok(false);
                        }
                        let changed = tx.execute("UPDATE accounts SET password_salt = ?1, password_hash = ?2 WHERE id = ?3 AND password_salt = ?4 AND password_hash = ?5", rusqlite::params![new_salt_hex, new_hash, account_id, salt_hex, expected])?;
                        if changed != 1 {
                            return Ok(false);
                        }
                        tx.execute("DELETE FROM account_sessions WHERE account_id = ?1 AND token_hash != ?2", rusqlite::params![account_id, token_hash])?;
                        tx.commit()?;
                        Ok(true)
                    })();
                    if updated == Ok(true) {
                        (
                            200,
                            "application/json; charset=utf-8",
                            b"{\"ok\":true}".to_vec(),
                        )
                    } else if updated.is_err() {
                        (
                            500,
                            "application/json; charset=utf-8",
                            b"{\"error\":\"password_update_failed\"}".to_vec(),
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
    } else if method == Method::POST && url == "/api/account/delete" {
        let ip = client_ip(&request);
        if !origin_matches_host(request.headers()) {
            (
                403,
                "application/json; charset=utf-8",
                b"{\"error\":\"invalid_origin\"}".to_vec(),
            )
        } else if !check_account_attempt(comments_db, &ip) {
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
                    let credentials = parsed.and_then(|input| {
                        if !valid_new_password(&input.password) { return None; }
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
                            .and_then(|(salt_hex, expected)| {
                                let salt: Vec<u8> = salt_hex
                                    .as_bytes()
                                    .as_chunks::<2>().0.iter()
                                    .filter_map(|pair| {
                                        std::str::from_utf8(pair)
                                            .ok()
                                            .and_then(|s| u8::from_str_radix(s, 16).ok())
                                    })
                                    .collect();
                                password_matches(&input.password, &salt, &expected).then_some((salt_hex, expected))
                            })
                    });
                    if credentials.is_none() {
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
                            let Some(token) = token_hash(request.headers()) else { return false; };
                            let Some((salt, hash)) = credentials.as_ref() else { return false; };
                            let valid: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM accounts WHERE id = ?1 AND password_salt = ?2 AND password_hash = ?3)", rusqlite::params![account_id, salt, hash], |row| row.get(0)).unwrap_or(false);
                            if !valid || !session_valid(&tx, account_id, &token).unwrap_or(false) { return false; }
                            if tx.execute(
                                "UPDATE comments SET nickname = ?1, owner_account_id = NULL WHERE owner_account_id = ?2",
                                rusqlite::params![anon, account_id],
                            ).is_err()
                                || tx.execute("DELETE FROM account_sessions WHERE account_id = ?1", [account_id]).is_err()
                                || tx.execute("DELETE FROM comment_votes WHERE voter_key = ?1", [format!("account:{account_id}")]).is_err()
                                || tx.execute("DELETE FROM account_comments WHERE account_id = ?1", [account_id]).is_err()
                                || tx.execute("DELETE FROM accounts WHERE id = ?1", [account_id]).is_err()
                            {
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
    } else if method == Method::POST && url == "/api/comments" {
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
                .take((MAX_COMMENT_REQUEST_BYTES + 1) as u64)
                .read_to_end(&mut raw)
                .is_ok()
                .then(|| serde_json::from_slice::<CommentInput>(&raw).ok())
                .flatten();
            let result = parsed.and_then(|input| {
                (!input.message.trim().is_empty() && input.message.len() <= MAX_COMMENT_BYTES)
                    .then_some(input)
            });
            match result {
                Some(input) => {
                    if comment_filter::is_low_entropy(&input.message) {
                        return Response::builder()
                            .status(400)
                            .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                            .body(Body::from(
                                serde_json::json!({"error": LOW_ENTROPY_ERROR}).to_string(),
                            ))
                            .unwrap();
                    }
                    let expected_matches = match &input.expected_nickname {
                        serde_json::Value::Bool(false) => true,
                        serde_json::Value::Null => account.is_none(),
                        serde_json::Value::String(name) => {
                            account.as_ref().is_some_and(|(_, actual)| actual == name)
                        }
                        _ => false,
                    };
                    if !expected_matches {
                        return Response::builder()
                            .status(401)
                            .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                            .body(Body::from("{\"error\":\"account_changed\"}"))
                            .unwrap();
                    }
                    let parent = input.parent_id.as_deref();
                    let parent_valid = parent
                        .map(|id| {
                            id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                        })
                        .unwrap_or(true);
                    let ip = client_ip(&request);
                    let now = chrono::Utc::now().timestamp();
                    if !parent_valid {
                        (
                            400,
                            "application/json; charset=utf-8",
                            b"{\"error\":\"invalid_parent\"}".to_vec(),
                        )
                    } else {
                        let state = match snapshot.read() {
                            Ok(state) => state.clone(),
                            Err(error) => error.into_inner().clone(),
                        };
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
                                "{}.{}.{}.{}.{}.{}.{}:{}",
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
                        let hash = token_hash(request.headers());
                        match save_comment(
                            comments_db,
                            &comment,
                            &ip,
                            now,
                            account.is_none(),
                            if account.is_some() {
                                hash.as_deref()
                            } else {
                                None
                            },
                        ) {
                            Ok(true) => (
                                201,
                                "application/json; charset=utf-8",
                                serde_json::to_vec(&comment).unwrap(),
                            ),
                            Ok(false) => (
                                429,
                                "application/json; charset=utf-8",
                                b"{\"error\":\"invalid_parent_or_comment_limit\"}".to_vec(),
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
    } else if method == Method::POST && url == "/api/comments/vote" {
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
                        && (vote.direction == 1 || vote.direction == -1) =>
                {
                    let vote_identity = account
                        .as_ref()
                        .map(|(id, _)| format!("account:{id}"))
                        .unwrap_or_else(|| format!("ip:{}", client_ip(&request)));
                    let vote = VoteInput {
                        voter_key: vote_identity,
                        ..vote
                    };
                    let hash = token_hash(request.headers());
                    let auth = account
                        .as_ref()
                        .and_then(|(id, _)| hash.as_deref().map(|hash| (*id, hash)));
                    match save_vote(comments_db, &vote, auth) {
                        Ok((upvotes, downvotes)) => (
                            200,
                            "application/json; charset=utf-8",
                            serde_json::to_vec(&serde_json::json!({"ok": true, "upvotes": upvotes, "downvotes": downvotes, "direction": vote.direction})).unwrap(),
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
    let mut outgoing = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type);
    if let Some(cookie) = set_cookie {
        outgoing = outgoing.header(header::SET_COOKIE, cookie);
    }
    outgoing.body(Body::from(body)).unwrap()
}

fn send_checker_update(
    stream: &mut TcpStream,
    snapshot: &Snapshot,
    uptime_nanos: u128,
) -> io::Result<()> {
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
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "checker update too large",
        ));
    }
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload)?;
    serde_json::from_slice(&payload).map_err(io::Error::other)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(index) = args.iter().position(|arg| arg == "--checker")
        && let Some(address) = args.get(index + 1)
    {
        checker_process(address, args.iter().any(|arg| arg == "--erd-strauss"));
        return;
    }

    http_process(args.iter().any(|arg| arg == "--erd-strauss"));
}

fn checker_process(address: &str, erdos_strauss: bool) {
    install_shutdown_handlers();
    pin_checker_to_cpu();
    let started = Instant::now();
    let (state_file, temp_file, lock_file) = if erdos_strauss {
        (
            "eternity_state_es.bin",
            "eternity_state_es.tmp",
            "eternity_state_es.lock",
        )
    } else {
        (STATE_FILE, TEMP_FILE, "eternity_state.lock")
    };
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_file)
        .expect("Cannot open state lock");
    lock.try_lock_exclusive()
        .expect("Another process owns the state file");
    let (mut cal, mut start_iter, mut current, previous_nanos) =
        match load_state_at(state_file).expect("Cannot safely load saved state") {
            Some(state) => {
                println!(
                    "[INFO] Loaded saved state at number: {}\n",
                    state.2.display()
                );
                state
            }
            None => {
                println!("[INFO] No save file found. Starting from the beginning.\n");
                ([0u128; CALENDAR_DIGITS], 0u128, BigUint::from_u128(1), 0)
            }
        };

    let mut updates = match TcpStream::connect(address) {
        Ok(stream) => stream,
        Err(error) => {
            eprintln!("[ERROR] Connecting to HTTP process: {error}");
            std::process::exit(1);
        }
    };

    let uptime = Arc::new(Uptime {
        previous_nanos,
        started,
    });
    let (save_sender, save_worker) = start_save_worker(state_file, temp_file, Arc::clone(&uptime));
    let snapshot = Arc::new(RwLock::new(Snapshot::new(&cal, start_iter, &current)));
    send_checker_update(
        &mut updates,
        &snapshot.read().unwrap_or_else(|error| error.into_inner()),
        uptime.nanos().unwrap(),
    )
    .expect("Cannot publish initial checker state");

    let mut engine = if erdos_strauss {
        println!("[INFO] Checker engine: Erdos-Strauss");
        Engine::erdos_strauss(&current)
    } else {
        println!("[INFO] Checker engine: Collatz");
        Engine::collatz(&current)
    };
    let engine_name = if erdos_strauss {
        "Erdos-Strauss"
    } else {
        "Collatz"
    };
    eprintln!("[INFO] Measuring {engine_name} throughput...");

    let frame_duration = Duration::from_millis(100);
    let save_interval = Duration::from_secs(5);
    let save_requested = Arc::new(AtomicBool::new(false));
    let timer_flag = Arc::clone(&save_requested);
    let (timer_stop, timer_receiver) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
            timer_receiver.recv_timeout(save_interval)
        {
            timer_flag.store(true, AtomicOrdering::Relaxed);
        }
    });

    let mut last_frame = Instant::now();
    let mut last_publish = last_frame;
    let mut processed_since_frame = 0u128;
    let mut candidates_since_save_check = 0u128;
    let mut frame_start_number = BigUint::from_limbs(current.as_slice());
    let mut speed_counts = [0u128; 10];
    let mut speed_nanos = [0u128; 10];
    let mut speed_index = 0usize;
    let mut speed_samples = 0usize;

    loop {
        let mut batch_result = None;
        // Erdos-Strauss batches already examine thousands of candidates. Do
        // not stack another 4096-call loop on top before publishing a frame.
        let batch_limit = if erdos_strauss { 1 } else { 4096 };
        for _ in 0..batch_limit {
            if SHUTDOWN.load(AtomicOrdering::Relaxed) {
                batch_result = Some(Err(ArithmeticError::Interrupted));
                break;
            }
            let result = engine.process_batch(&mut cal, &mut start_iter, &mut current, &mut |_| {
                candidates_since_save_check += 1;
                SHUTDOWN.load(AtomicOrdering::Relaxed)
            });
            if candidates_since_save_check >= SAVE_CHECK_INTERVAL {
                candidates_since_save_check = 0;
                if save_requested.swap(false, AtomicOrdering::Relaxed) {
                    request_save(&save_sender, &cal, start_iter, &current);
                }
            }
            match result {
                Ok(Some((processed, tick))) => {
                    processed_since_frame = processed_since_frame.saturating_add(processed);
                    if tick {
                        batch_result = Some(Ok(Some((processed, tick))));
                        break;
                    }
                }
                other => {
                    batch_result = Some(other);
                    break;
                }
            }
        }

        let now = Instant::now();

        // Publish the snapshot and measured speed on a wall-clock cadence.
        let elapsed_frame = now.duration_since(last_frame);
        if elapsed_frame >= frame_duration {
            let actual_processed = number_delta_u128(&current, &frame_start_number);
            let processed = if processed_since_frame == actual_processed {
                processed_since_frame
            } else {
                actual_processed
            };
            speed_counts[speed_index] = processed;
            speed_nanos[speed_index] = elapsed_frame.as_nanos();
            speed_index = (speed_index + 1) % speed_counts.len();
            speed_samples = (speed_samples + 1).min(speed_counts.len());
            let total_count = speed_counts[..speed_samples]
                .iter()
                .copied()
                .fold(0u128, u128::saturating_add);
            let total_nanos = speed_nanos[..speed_samples]
                .iter()
                .copied()
                .fold(0u128, u128::saturating_add);
            let speed = if total_nanos == 0 {
                0.0
            } else {
                total_count as f64 * 1_000_000_000.0 / total_nanos as f64
            };
            processed_since_frame = 0;
            frame_start_number = BigUint::from_limbs(current.as_slice());
            print!(
                "\r\x1b[2K[SPEED:{engine_name}] {:.0} range numbers/s",
                speed
            );
            let _ = io::stdout().flush();
            if now.duration_since(last_publish) >= Duration::from_secs(1) {
                snapshot
                    .write()
                    .unwrap_or_else(|error| error.into_inner())
                    .update(&cal, start_iter, &current, speed, true);
                if let Err(error) = send_checker_update(
                    &mut updates,
                    &snapshot.read().unwrap_or_else(|error| error.into_inner()),
                    uptime.nanos().unwrap(),
                ) {
                    eprintln!("[ERROR] Publishing checker state: {error}");
                    if let Err(e) =
                        save_state_at(state_file, temp_file, &cal, start_iter, &current, &uptime)
                    {
                        eprintln!("[ERROR] Saving state: {e}");
                    }
                    break;
                }
                last_publish = now;
            }
            last_frame = now;
        }

        let Some(result) = batch_result else {
            continue;
        };
        match result {
            Ok(Some(_)) => {}
            Err(ArithmeticError::Interrupted) => {
                if SHUTDOWN.load(AtomicOrdering::Relaxed) {
                    if let Err(e) =
                        save_state_at(state_file, temp_file, &cal, start_iter, &current, &uptime)
                    {
                        eprintln!("[ERROR] Saving state: {e}");
                    }
                    snapshot
                        .write()
                        .unwrap_or_else(|error| error.into_inner())
                        .update(&cal, start_iter, &current, 0.0, false);
                    let _ = send_checker_update(
                        &mut updates,
                        &snapshot.read().unwrap_or_else(|error| error.into_inner()),
                        uptime.nanos().unwrap(),
                    );
                    break;
                }
            }
            Err(ArithmeticError::SearchLimit) => {
                if let Err(e) =
                    save_state_at(state_file, temp_file, &cal, start_iter, &current, &uptime)
                {
                    eprintln!("[ERROR] Saving state: {e}");
                }
                snapshot
                    .write()
                    .unwrap_or_else(|error| error.into_inner())
                    .update(&cal, start_iter, &current, 0.0, false);
                let _ = send_checker_update(
                    &mut updates,
                    &snapshot.read().unwrap_or_else(|error| error.into_inner()),
                    uptime.nanos().unwrap(),
                );
                println!(
                    "\n[STOP] ERDOS-STRAUSS EXACT SEARCH LIMIT REACHED (1024-BIT ENGINE): {}",
                    current.display()
                );
                break;
            }
            Err(ArithmeticError::Overflow) => {
                if let Err(e) =
                    save_state_at(state_file, temp_file, &cal, start_iter, &current, &uptime)
                {
                    eprintln!("[ERROR] Saving state: {e}");
                }
                snapshot
                    .write()
                    .unwrap_or_else(|error| error.into_inner())
                    .update(&cal, start_iter, &current, 0.0, false);
                let _ = send_checker_update(
                    &mut updates,
                    &snapshot.read().unwrap_or_else(|error| error.into_inner()),
                    uptime.nanos().unwrap(),
                );
                let limit_bits = MAX_LIMBS * 64;
                println!(
                    "\n[STOP] NUMBER SIZE LIMIT EXCEEDED ({limit_bits} BITS): {}",
                    current.display()
                );
                println!("\r\x1b[2K[SPEED:{engine_name}] 0 range numbers/s");
                break;
            }
            Ok(None) => {
                if let Err(e) =
                    save_state_at(state_file, temp_file, &cal, start_iter, &current, &uptime)
                {
                    eprintln!("[ERROR] Saving state: {e}");
                }
                snapshot
                    .write()
                    .unwrap_or_else(|error| error.into_inner())
                    .update(&cal, start_iter, &current, 0.0, false);
                let _ = send_checker_update(
                    &mut updates,
                    &snapshot.read().unwrap_or_else(|error| error.into_inner()),
                    uptime.nanos().unwrap(),
                );
                println!(
                    "\n[STOP] COUNTEREXAMPLE FOUND ({}): {}",
                    if erdos_strauss {
                        "NO UNIT FRACTION DECOMPOSITION"
                    } else {
                        "NONTRIVIAL CYCLE"
                    },
                    current.display()
                );
                println!("\r\x1b[2K[SPEED:{engine_name}] 0 range numbers/s");
                break;
            }
        }
    }
    drop(timer_stop);
    drop(save_sender);
    let _ = save_worker.join();
    if let Err(error) = save_state_at(state_file, temp_file, &cal, start_iter, &current, &uptime) {
        eprintln!("[ERROR] Saving final state: {error}");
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

fn http_process(erdos_strauss: bool) {
    install_shutdown_handlers();
    let listener = TcpListener::bind("127.0.0.1:0").expect("Cannot open checker IPC listener");
    let ipc_address = listener.local_addr().unwrap().to_string();
    let mut command =
        std::process::Command::new(std::env::current_exe().expect("Cannot locate executable"));
    command.arg("--checker").arg(&ipc_address);
    if erdos_strauss {
        command.arg("--erd-strauss");
    }
    let child = command.spawn().expect("Cannot start checker process");
    let mut child = ChildGuard(child);
    listener
        .set_nonblocking(true)
        .expect("Cannot configure checker IPC listener");
    let (mut stream, _) = loop {
        if SHUTDOWN.load(AtomicOrdering::Relaxed) {
            return;
        }
        match listener.accept() {
            Ok(connection) => break connection,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if let Some(status) = child.0.try_wait().expect("Cannot inspect checker process") {
                    panic!("Checker exited before connecting (status: {status})");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!("Cannot accept checker connection: {error}"),
        }
    };
    let initial = read_checker_update(&mut stream).expect("Cannot receive checker startup state");
    let started = Instant::now();
    let uptime = Arc::new(Uptime {
        previous_nanos: initial.uptime_nanos,
        started,
    });
    let snapshot = Arc::new(RwLock::new(initial.snapshot));
    let receiver_snapshot = Arc::clone(&snapshot);
    std::thread::spawn(move || {
        loop {
            match read_checker_update(&mut stream) {
                Ok(update) => match receiver_snapshot.write() {
                    Ok(mut state) => *state = update.snapshot,
                    Err(error) => *error.into_inner() = update.snapshot,
                },
                Err(error) => {
                    if error.kind() == io::ErrorKind::UnexpectedEof {
                        eprintln!("[INFO] Checker IPC closed after checker stopped");
                    } else {
                        eprintln!("[ERROR] Checker IPC closed: {error}");
                    }
                    let mut state = receiver_snapshot
                        .write()
                        .unwrap_or_else(|error| error.into_inner());
                    if state.running {
                        state.running = false;
                        state.speed = 0.0;
                        state.sequence = state.sequence.wrapping_add(1);
                    }
                    break;
                }
            }
        }
    });

    let db_path =
        std::env::var("DATABASE_PATH").unwrap_or_else(|_| "eternity_events.sqlite3".into());
    init_db(&db_path).expect("Cannot initialize SQLite database");
    let db = Arc::new(std::sync::Mutex::new(
        rusqlite::Connection::open(&db_path).expect("Cannot open SQLite database"),
    ));
    let comments_path = std::env::var("COMMENTS_DATABASE_PATH")
        .unwrap_or_else(|_| "eternity_comments.sqlite3".into());
    let comments_connection =
        rusqlite::Connection::open(&comments_path).expect("Cannot open comments SQLite database");
    comments_connection.execute_batch("PRAGMA foreign_keys = ON; CREATE TABLE IF NOT EXISTS comments (id TEXT PRIMARY KEY, parent_id TEXT, nickname TEXT NOT NULL, message TEXT NOT NULL, eternity_date TEXT NOT NULL, utc_date TEXT NOT NULL); CREATE TABLE IF NOT EXISTS comment_votes (comment_id TEXT NOT NULL, voter_key TEXT NOT NULL, direction INTEGER NOT NULL CHECK(direction IN (-1, 1)), PRIMARY KEY(comment_id, voter_key), FOREIGN KEY(comment_id) REFERENCES comments(id));")
        .expect("Cannot initialize comments SQLite database");
    let has_owner = {
        let mut stmt = comments_connection
            .prepare("PRAGMA table_info(comments)")
            .unwrap();
        stmt.query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .any(|name| name == "owner_account_id")
    };
    if !has_owner {
        comments_connection
            .execute(
                "ALTER TABLE comments ADD COLUMN owner_account_id INTEGER",
                [],
            )
            .expect("Cannot migrate comments table");
    }
    comments_connection
        .execute_batch("BEGIN IMMEDIATE")
        .expect("Cannot begin account migration");
    let has_account_comments: bool = comments_connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'account_comments')", [], |row| row.get(0)).expect("Cannot inspect comment rate limits");
    comments_connection.execute_batch("CREATE TABLE IF NOT EXISTS accounts (id INTEGER PRIMARY KEY, nickname TEXT NOT NULL COLLATE NOCASE UNIQUE, password_salt TEXT NOT NULL, password_hash TEXT NOT NULL); CREATE TABLE IF NOT EXISTS account_sessions (token_hash TEXT PRIMARY KEY, account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, expires_at INTEGER NOT NULL); CREATE TABLE IF NOT EXISTS guest_comments (ip TEXT NOT NULL, created_at INTEGER NOT NULL); CREATE INDEX IF NOT EXISTS guest_comments_ip_time ON guest_comments(ip, created_at); CREATE TABLE IF NOT EXISTS account_comments (account_id INTEGER NOT NULL, created_at INTEGER NOT NULL); CREATE INDEX IF NOT EXISTS account_comments_account_time ON account_comments(account_id, created_at); CREATE TABLE IF NOT EXISTS account_attempts (ip TEXT NOT NULL, attempted_at INTEGER NOT NULL); CREATE INDEX IF NOT EXISTS account_attempts_ip_time ON account_attempts(ip, attempted_at); DELETE FROM guest_comments WHERE created_at < unixepoch() - 3600; DELETE FROM account_comments WHERE created_at < unixepoch() - 3600; DELETE FROM account_attempts WHERE attempted_at < unixepoch() - 3600;")
        .expect("Cannot initialize account tables");
    comments_connection
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS account_comments_time ON account_comments(created_at);",
        )
        .expect("Cannot index comment rate limits");
    if !has_account_comments {
        comments_connection.execute("INSERT INTO account_comments (account_id, created_at) SELECT owner_account_id, unixepoch(utc_date) FROM comments WHERE owner_account_id IS NOT NULL AND unixepoch(utc_date) > unixepoch() - 3600", []).expect("Cannot migrate comment rate limits");
    }
    comments_connection
        .execute_batch("COMMIT")
        .expect("Cannot finish account migration");
    comments_connection
        .execute(
            "DELETE FROM account_sessions WHERE expires_at < unixepoch()",
            [],
        )
        .expect("Cannot clean up expired sessions");
    let comments_db = Arc::new(std::sync::Mutex::new(comments_connection));
    let address = std::env::var("LISTEN_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());
    println!("[INFO] HTTP: http://{address}");
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4)
        .clamp(4, 32);
    serve(
        &address,
        ServerState {
            snapshot,
            db,
            comments_db,
            uptime,
            permits: Arc::new(tokio::sync::Semaphore::new(workers)),
            ws_permits: Arc::new(tokio::sync::Semaphore::new(64)),
        },
    );
}
