# Eternity Calendar

Copyright (c) 2026 Daniil345c. Licensed under `AGPL-3.0-only`; see [LICENSE](LICENSE).

The server checks Collatz sequences and publishes an estimated cosmic calendar. A dedicated checker process owns the search and state file; on Linux it attempts to pin itself to one CPU from the process's allowed CPU set. The Axum HTTP process receives snapshots over a private loopback connection. Events, accounts, and comments use SQLite.

## Build and run

Requirements: Rust with Edition 2024 support, Cargo, `esbuild`, and a C build toolchain for bundled SQLite.

```sh
sh build.sh
./target/release/eternity-calendar
```

Open `http://127.0.0.1:8080/`. Run from the project root so the server can find its files and state. The build writes production assets to `web/dist`; it does not change source files. Deno is needed only for browser tests.

The server has no built-in TLS or authentication proxy. Use HTTPS through a trusted reverse proxy before exposing it publicly.
For live updates, configure the proxy to support WebSocket upgrades for `/ws/state`; otherwise the client falls back to HTTP polling.
Set `TRUSTED_PROXY` to a comma-separated list of directly connected proxy IP addresses to accept forwarded client addresses. Configure the proxy to overwrite or append `X-Forwarded-For`; the server uses its rightmost address. Without this setting, the direct peer address is used.

CPU affinity is best-effort: if reading or setting affinity fails, the checker continues without a successful pin. A successful pin does not reserve the CPU exclusively; other processes may still run on it.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `LISTEN_ADDR` | `127.0.0.1:8080` | HTTP listen address |
| `DATABASE_PATH` | `eternity_events.sqlite3` | Events database |
| `COMMENTS_DATABASE_PATH` | `eternity_comments.sqlite3` | Accounts and comments database |
| `SOURCE_URL` | `https://github.com/Daniil345cx/eternity-calendar` | Source repository link shown on the site |
| `SECURE_COOKIES` | enabled | Set to `0` for local HTTP development only |

## API

- `GET /api/state`: current number, calendar, measured speed, and running status.
- `GET /ws/state`: WebSocket with binary state snapshots approximately once per second.
- `GET /api/events`: events ordered for display.
- `GET /api/config`: configured source and repository links.
- `GET /api/comments`: up to 30 comments and `next_cursor`; pass the cursor as `?cursor=...` for the next historical page. Use `?after=<latest_cursor>` to retrieve up to 30 newer comments and advance `latest_cursor`.
- `GET /api/account`: current account.
- `POST /api/account/{register,login,logout,password,delete}`, `POST /api/comments`, and `POST /api/comments/vote`: account and comment actions.

Write requests validate `Origin` against `Host`. Guest comments are limited to 10 per IP and registered comments to 256 per account per rolling hour. Registration, login, password changes, and account deletion share a limit of 20 attempts per IP per rolling hour; accepted attempts count even if the request later fails. Passwords must contain 10-128 ASCII characters. Sessions last 30 days; only token hashes are stored. There is no password recovery.

## Checker and limits

For each candidate, the checker applies `n / 2` to even values and `3n + 1` to odd values. It skips candidates proven to reach a smaller value, using a residue sieve and a local cache. This finite search does not prove the Collatz conjecture. Numbers are limited to 2048 bits; an overflow or detected nontrivial cycle stops the checker.

One Eternity second represents `2^128 - 1` counted numbers. The browser estimates progress from the last snapshot and measured speed; it is not an authoritative count and must not be used as real time. State is saved to `eternity_state.bin` about every five seconds, including during long trajectories; an unfinished candidate is retried after restart. New state files include a corruption-detecting checksum; existing files without one are upgraded on their next save. A lock prevents another cooperating instance from using the same working directory.

## Events database

The server creates this table when needed. Edit events directly in SQLite; no event-write API is provided.

```sql
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    start_time TEXT NOT NULL,
    end_time TEXT NOT NULL,
    display_order INTEGER NOT NULL
);
```

Use ISO 8601 UTC timestamps, for example `2026-12-28T16:00:00Z`.

## Tests

```sh
cargo test --locked
deno task --cwd web test
```
