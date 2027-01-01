/*! SPDX-License-Identifier: AGPL-3.0-only */

import {
  createSynchronizer,
  decodeStateFrame,
  formatUptime,
  interpolate,
  RADIX,
  startStateTransport,
  uptimeAt,
} from "./interpolation.js";

function equal(actual, expected) {
  if (String(actual) !== String(expected)) {
    throw new Error(`expected ${expected}, got ${actual}`);
  }
}
function state(overrides = {}) {
  return {
    current_number: "0",
    calendar: Array(7).fill("0"),
    progress: "0",
    speed: 10,
    running: true,
    ...overrides,
  };
}
Deno.test("uptime formats large decimal values and time units", () => {
  equal(formatUptime(90061n), "1 дн. 1 ч. 1 мин. 1 сек.");
  equal(formatUptime(90061n, "en"), "1 d 1 h 1 min 1 sec");
  equal(formatUptime(0n, "en"), "0 d 0 h 0 min 0 sec");
  equal(
    formatUptime(86400n * 1000000000000000n),
    "1 000 000 000 000 000 дн. 0 ч. 0 мин. 0 сек.",
  );
});
Deno.test("uptime interpolation uses elapsed time and is bounded", () => {
  equal(uptimeAt("9007199254740993000", 1999), 9007199254740993001n);
  equal(uptimeAt("0", -1000), 0n);
  equal(uptimeAt("0", 700000), 300n);
});
Deno.test("interpolates completed checks", () => {
  equal(interpolate(state(), 1500).progress, 15n);
});
Deno.test("fractional advancement survives frequent snapshots", () => {
  const sync = createSynchronizer();
  sync.accept(state({ instance_id: "a", sequence: 1, speed: 1 }), 0);
  sync.accept(state({ instance_id: "a", sequence: 2, speed: 1 }), 400);
  sync.accept(state({ instance_id: "a", sequence: 3, speed: 1 }), 800);
  equal(sync.value(1000).current, 1n);
  equal(sync.value(1000).progress, 1n);
});
Deno.test("carries at u128 MAX through calendar digits", () => {
  const result = interpolate(
    state({
      progress: String(RADIX - 1n),
      calendar: [
        String(RADIX - 1n),
        String(RADIX - 1n),
        "0",
        "0",
        "0",
        "0",
        "0",
      ],
      speed: 1,
    }),
    1000,
  );
  equal(result.progress, 0n);
  equal(result.calendar.join(","), "0,0,1,0,0,0,0");
});
Deno.test("carries through the full calendar range", () => {
  const result = interpolate(
    state({
      progress: String(RADIX - 1n),
      calendar: Array(7).fill(String(RADIX - 1n)),
      speed: 1,
    }),
    1000,
  );
  equal(result.calendar.join(","), "0,0,0,0,0,0,0");
});
Deno.test("wraps the full 896-bit calendar", () => {
  const result = interpolate(
    state({
      progress: String(RADIX - 1n),
      calendar: Array(7).fill(String(RADIX - 1n)),
      speed: 1,
    }),
    1000,
  );
  equal(result.calendar.join(","), "0,0,0,0,0,0,0");
});
Deno.test("paused state does not advance and elapsed time is bounded", () => {
  equal(interpolate(state({ running: false }), 1000).progress, 0n);
  equal(interpolate(state(), 700000).progress, 3000n);
  equal(interpolate(state(), -1).progress, 0n);
});
Deno.test("current uses bigint and supports large and fractional rates", () => {
  equal(
    interpolate(
      state({ current_number: "9007199254740993000", speed: 1.5 }),
      1000,
    ).current,
    9007199254740993001n,
  );
  equal(
    interpolate(state({ speed: 1e20 }), 1000).current,
    100000000000000000000n,
  );
  equal(interpolate(state({ speed: 0.000001 }), 300000).current, 0n);
  equal(interpolate(state(), 300000).current, 3000n);
  equal(interpolate(state(), 300001).current, 3000n);
});
Deno.test("stopped current holds prediction and resets on instance change", () => {
  const sync = createSynchronizer();
  sync.accept(
    state({ instance_id: "a", sequence: 1, current_number: "100" }),
    0,
  );
  equal(sync.value(1000).current, 110n);
  sync.accept(
    state({
      instance_id: "a",
      sequence: 2,
      current_number: "102",
      running: false,
    }),
    1000,
  );
  equal(sync.value(9000).current, 110n);
  sync.accept(
    state({ instance_id: "b", sequence: 0, current_number: "3" }),
    9000,
  );
  equal(sync.value(9000).current, 3n);
});
Deno.test("slows prediction until a newer snapshot catches up", () => {
  const sync = createSynchronizer();
  sync.accept(state({ instance_id: "a", sequence: 1 }), 0);
  equal(sync.value(1000).progress, 10n);
  sync.accept(state({ instance_id: "a", sequence: 2, progress: "5" }), 1000);
  equal(sync.value(1000).progress, 10n);
  equal(sync.value(1500).progress, 13n);
  equal(sync.value(2000).progress, 15n);
  equal(sync.value(3000).progress, 25n);
});
Deno.test("rejects stale and duplicate responses and retired instances", () => {
  const sync = createSynchronizer();
  equal(
    sync.accept(state({ instance_id: "a", sequence: 4, progress: "4" }), 0),
    true,
  );
  equal(sync.accept(state({ instance_id: "a", sequence: 3 }), 1), false);
  equal(sync.accept(state({ instance_id: "a", sequence: 4 }), 2), false);
  equal(sync.value(0).progress, 4n);
  equal(sync.accept(state({ instance_id: "b", sequence: 0 }), 3), true);
  equal(sync.accept(state({ instance_id: "a", sequence: 5 }), 4), false);
  equal(sync.value(3).progress, 0n);
});
Deno.test("stopped snapshot holds prediction and restart extrapolates", () => {
  const sync = createSynchronizer();
  sync.accept(state({ instance_id: "a", sequence: 1 }), 0);
  sync.accept(
    state({ instance_id: "a", sequence: 2, running: false, progress: "2" }),
    1000,
  );
  equal(sync.value(2000).progress, 10n);
  sync.accept(state({ instance_id: "a", sequence: 3, progress: "2" }), 2000);
  equal(sync.value(3000).progress, 15n);
});
Deno.test("stopped snapshot holds calendar prediction", () => {
  const sync = createSynchronizer();
  sync.accept(state({ instance_id: "a", sequence: 1, progress: String(RADIX - 1n), speed: 1 }), 0);
  sync.accept(state({ instance_id: "a", sequence: 2, progress: String(RADIX - 1n), speed: 1 }), 1000);
  equal(sync.value(1000).calendar[0], 1n);
  sync.accept(state({ instance_id: "a", sequence: 3, running: false, progress: String(RADIX - 1n) }), 1000);
  equal(sync.value(2000).calendar[0], 1n);
  equal(sync.value(2000).progress, 0n);
});

Deno.test("rejected snapshots leave auxiliary displays unchanged", async () => {
  const source = await Deno.readTextFile(new URL("./app.js", import.meta.url));
  const update = source.slice(source.indexOf("function acceptState(data)"), source.indexOf("\nfunction eventDate"));
  const run = new Function("fetch", "createSynchronizer", "formatUptime", "uptimeAt", `
    const synchronizer = createSynchronizer(), elements = {};
    const $ = (id) => elements[id] ||= { textContent: "" };
    const language = "en", translations = { en: { noData: "none", sync: "sync" } };
    const validState = () => true, format = String, formatDate = (date) => date.toISOString();
    let connected = false, uptimeSeconds = null, uptimeReceivedAt = 0, frozenUptime = null;
    let state = null, receivedAt = 0, referenceUnix = null;
    function render() {}
    ${update}
    return { acceptState, elements };
  `);
  const snapshots = [
    state({ instance_id: "a", sequence: 2, utc: "2024-01-02T00:00:00Z", unix_seconds: 20, total_uptime_seconds: "10" }),
    state({ instance_id: "a", sequence: 1, utc: "2024-01-01T00:00:00Z", unix_seconds: 10, total_uptime_seconds: "1" }),
  ];
  const app = run(async () => ({ ok: true, json: async () => snapshots.shift() }), createSynchronizer, formatUptime, uptimeAt);
  app.acceptState(snapshots.shift());
  const before = ["utc", "unix", "uptime", "sync-time", "authoritative-number"].map((id) => app.elements[id].textContent);
  app.acceptState(snapshots.shift());
  equal(["utc", "unix", "uptime", "sync-time", "authoritative-number"].map((id) => app.elements[id].textContent), before);
});

Deno.test("forward snapshots converge smoothly without losing bigint precision", () => {
  const sync = createSynchronizer();
  const base = 9007199254740993000n;
  sync.accept(state({ instance_id: "a", sequence: 1, current_number: String(base) }), 0);
  sync.accept(state({ instance_id: "a", sequence: 2, current_number: String(base + 30n), progress: "30" }), 1000);
  equal(sync.value(1000).current, base + 10n);
  equal(sync.value(1500).current, base + 25n);
  equal(sync.value(2000).current, base + 40n);
  equal(sync.value(2000).progress, 40n);
});

Deno.test("lagging snapshots advance monotonically with bounded correction", () => {
  const sync = createSynchronizer();
  const base = 9007199254740993000n;
  sync.accept(state({ instance_id: "a", sequence: 1, current_number: String(base), speed: 100 }), 0);
  sync.accept(state({ instance_id: "a", sequence: 2, current_number: String(base + 20n), progress: "20", speed: 100 }), 1000);
  equal(sync.value(1000).current, base + 100n);
  equal(sync.value(1500).current, base + 125n);
  equal(sync.value(2000).current, base + 150n);
  equal(sync.value(2600).current, base + 180n);
  equal(sync.value(3000).current, base + 220n);
  equal(sync.value(3000).progress, 220n);
});

Deno.test("lagging correction survives frequent snapshots and calendar wrap", () => {
  const sync = createSynchronizer();
  const digits = Array(7).fill(String(RADIX - 1n));
  sync.accept(state({ instance_id: "a", sequence: 1, calendar: digits, progress: String(RADIX - 20n), speed: 100 }), 0);
  sync.accept(state({ instance_id: "a", sequence: 2, calendar: digits, progress: String(RADIX - 10n), speed: 100 }), 1000);
  equal(sync.value(1000).progress, 80n);
  equal(sync.value(1500).progress, 105n);
  sync.accept(state({ instance_id: "a", sequence: 3, progress: "40", speed: 100 }), 1500);
  equal(sync.value(1500).progress, 105n);
  equal(sync.value(2000).progress, 130n);
  equal(sync.value(2800).progress, 170n);
  equal(sync.value(3000).progress, 190n);
});

Deno.test("zero speed and stale horizon freeze correction without reversing", () => {
  const sync = createSynchronizer();
  sync.accept(state({ instance_id: "a", sequence: 1, speed: 100 }), 0);
  sync.accept(state({ instance_id: "a", sequence: 2, speed: 0 }), 1000);
  equal(sync.value(2000).current, 100n);
  equal(sync.value(400000).current, 100n);
  sync.accept(state({ instance_id: "a", sequence: 3, speed: 1 }), 400000);
  equal(sync.value(700000).current, 300n);
  equal(sync.value(800000).current, 300n);
});

Deno.test("duplicate heartbeat restores connectivity and uptime without refreshing snapshot", async () => {
  const source = await Deno.readTextFile(new URL("./app.js", import.meta.url));
  const update = source.slice(source.indexOf("function acceptState(data)"), source.indexOf("\nfunction eventDate"));
  const run = new Function("createSynchronizer", "formatUptime", "uptimeAt", `
    const synchronizer = createSynchronizer(), elements = {};
    const $ = (id) => elements[id] ||= { textContent: "" };
    const language = "en", translations = { en: { noData: "none", sync: "sync" } };
    const validState = () => true, format = String, formatDate = (date) => date.toISOString();
    let now = 0; const performance = { now: () => now };
    let connected = false, uptimeSeconds = null, uptimeReceivedAt = 0, frozenUptime = null;
    let state = null, receivedAt = 0, referenceUnix = null;
    function render() {}
    ${update}
    return { acceptState, stateFailure, setTime: (t) => now = t,
      status: () => ({ connected, uptimeSeconds, uptimeReceivedAt, receivedAt, frozenUptime, referenceUnix }) };
  `);
  const app = run(createSynchronizer, formatUptime, uptimeAt);
  const snapshot = state({ instance_id: "a", sequence: 2, utc: "2024-01-02T00:00:00Z", unix_seconds: 20, total_uptime_seconds: "100" });
  app.acceptState(snapshot);
  app.setTime(3000); app.stateFailure();
  equal(app.status().frozenUptime, 103n);
  app.setTime(5000); app.acceptState({ ...snapshot, unix_seconds: 25, utc: "2024-01-02T00:00:05Z", total_uptime_seconds: "105" });
  equal(app.status().connected, true);
  equal(app.status().uptimeSeconds, "105");
  equal(app.status().uptimeReceivedAt, 5000);
  equal(app.status().receivedAt, 0);
  equal(app.status().referenceUnix, 25);
  app.setTime(6000); app.stateFailure();
  equal(app.status().frozenUptime, 106n);
  app.acceptState({ ...snapshot, sequence: 1, total_uptime_seconds: "999" });
  equal(app.status().connected, false);
  equal(app.status().frozenUptime, 106n);
  equal(app.status().referenceUnix, 25);
});

function frame() {
  const fields = ["instance", "9007199254740993000", ...Array(7).fill("0"), "1", "9007199254740993"];
  const strings = fields.map((s) => new TextEncoder().encode(s));
  const buffer = new ArrayBuffer(26 + strings.reduce((n, s) => n + 2 + s.length, 0));
  const view = new DataView(buffer);
  view.setUint8(0, 1); view.setUint8(1, 1);
  view.setBigUint64(2, 9007199254740993n, true);
  view.setFloat64(10, 12.5, true); view.setBigInt64(18, 1234n, true);
  let offset = 26;
  for (const s of strings) {
    view.setUint16(offset, s.length, true); offset += 2;
    new Uint8Array(buffer, offset, s.length).set(s); offset += s.length;
  }
  return buffer;
}
Deno.test("binary frame validates bounds and preserves large numbers", () => {
  const buffer = frame();
  const decoded = decodeStateFrame(buffer);
  equal(decoded.sequence, 9007199254740993n);
  equal(decoded.current_number, "9007199254740993000");
  equal(decoded.total_uptime_seconds, "9007199254740993");
  equal(decoded.utc, "1970-01-01T00:20:34.000Z");
  for (const invalid of [buffer.slice(0, buffer.byteLength - 1), new ArrayBuffer(26)]) {
    let failed = false;
    try { decodeStateFrame(invalid); } catch { failed = true; }
    equal(failed, true);
  }
});
Deno.test("transport falls back, reconnects and ignores racing HTTP replies", async () => {
  let now = 0, tick, resolveFetch, failures = 0;
  const sockets = [], received = [];
  class Socket {
    constructor(url) { this.url = url; sockets.push(this); }
    close() { this.onclose?.(); }
  }
  const stop = startStateTransport({
    onState: (data) => { received.push(data); return true; }, onFailure: () => failures++,
    WebSocketClass: Socket, location: { protocol: "https:", host: "example.org" },
    clock: () => now, setTimer: (fn) => { tick = fn; return 1; }, clearTimer: () => {},
    fetchState: () => new Promise((resolve) => { resolveFetch = resolve; }),
  });
  equal(sockets[0].url, "wss://example.org/ws/state");
  sockets[0].onmessage({ data: frame() });
  resolveFetch({ ok: true, json: async () => ({ stale: true }) });
  await Promise.resolve(); await Promise.resolve(); await Promise.resolve();
  equal(received.length, 1);
  sockets[0].close(); now = 3000;
  const pending = tick();
  equal(sockets.length, 2);
  resolveFetch({ ok: true, json: async () => ({ fallback: true }) });
  await pending;
  equal(received[1].fallback, true);
  equal(failures, 0);
  stop();
});
Deno.test("prediction is retained across the full calendar wrap", () => {
  const sync = createSynchronizer();
  const digits = Array(7).fill(String(RADIX - 1n));
  sync.accept(
    state({
      instance_id: "a",
      sequence: 1,
      calendar: digits,
      progress: String(RADIX - 1n),
      speed: 1,
    }),
    0,
  );
  sync.accept(
    state({
      instance_id: "a",
      sequence: 2,
      calendar: digits,
      progress: String(RADIX - 1n),
      speed: 1,
    }),
    1000,
  );
  equal(sync.value(1000).calendar.join(","), "0,0,0,0,0,0,0");
  equal(sync.value(1000).progress, 0n);
});
