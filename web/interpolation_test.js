/*! SPDX-License-Identifier: AGPL-3.0-only */

import {
  createSynchronizer,
  formatUptime,
  interpolate,
  RADIX,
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
    calendar: Array(8).fill("0"),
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
        "0",
      ],
      speed: 1,
    }),
    1000,
  );
  equal(result.progress, 0n);
  equal(result.calendar.join(","), "0,0,1,0,0,0,0,0");
});
Deno.test("carries through the full calendar range", () => {
  const result = interpolate(
    state({
      progress: String(RADIX - 1n),
      calendar: [...Array(7).fill(String(RADIX - 1n)), "4"],
      speed: 1,
    }),
    1000,
  );
  equal(result.calendar.join(","), "0,0,0,0,0,0,0,5");
});
Deno.test("wraps the full 1024-bit calendar", () => {
  const result = interpolate(
    state({
      progress: String(RADIX - 1n),
      calendar: Array(8).fill(String(RADIX - 1n)),
      speed: 1,
    }),
    1000,
  );
  equal(result.calendar.join(","), "0,0,0,0,0,0,0,0");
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
Deno.test("holds prediction until a newer snapshot catches up", () => {
  const sync = createSynchronizer();
  sync.accept(state({ instance_id: "a", sequence: 1 }), 0);
  equal(sync.value(1000).progress, 10n);
  sync.accept(state({ instance_id: "a", sequence: 2, progress: "5" }), 1000);
  equal(sync.value(1000).progress, 10n);
  equal(sync.value(2000).progress, 15n);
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
  equal(sync.value(3000).progress, 12n);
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
  const update = source.slice(source.indexOf("async function updateState()"), source.indexOf("\nfunction eventDate"));
  const run = new Function("fetch", "createSynchronizer", "formatUptime", "uptimeAt", `
    const synchronizer = createSynchronizer(), elements = {};
    const $ = (id) => elements[id] ||= { textContent: "" };
    const language = "en", translations = { en: { noData: "none", sync: "sync" } };
    const validState = () => true, format = String, formatDate = (date) => date.toISOString();
    let connected = false, uptimeSeconds = null, uptimeReceivedAt = 0, frozenUptime = null;
    let state = null, receivedAt = 0;
    function render() {}
    ${update}
    return { updateState, elements };
  `);
  const snapshots = [
    state({ instance_id: "a", sequence: 2, utc: "2024-01-02T00:00:00Z", unix_seconds: 20, total_uptime_seconds: "10" }),
    state({ instance_id: "a", sequence: 1, utc: "2024-01-01T00:00:00Z", unix_seconds: 10, total_uptime_seconds: "1" }),
  ];
  const app = run(async () => ({ ok: true, json: async () => snapshots.shift() }), createSynchronizer, formatUptime, uptimeAt);
  await app.updateState();
  const before = ["utc", "unix", "uptime", "sync-time", "authoritative-number"].map((id) => app.elements[id].textContent);
  await app.updateState();
  equal(["utc", "unix", "uptime", "sync-time", "authoritative-number"].map((id) => app.elements[id].textContent), before);
});
Deno.test("prediction is retained across the full calendar wrap", () => {
  const sync = createSynchronizer();
  const digits = Array(8).fill(String(RADIX - 1n));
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
  equal(sync.value(1000).calendar.join(","), "0,0,0,0,0,0,0,0");
  equal(sync.value(1000).progress, 0n);
});
