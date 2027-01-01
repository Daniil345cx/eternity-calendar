/*! SPDX-License-Identifier: AGPL-3.0-only */

export const RADIX = (1n << 128n) - 1n;
export const MAX_EXTRAPOLATION_MS = 300000;

export function decodeStateFrame(buffer) {
  if (!(buffer instanceof ArrayBuffer) || buffer.byteLength < 26) throw new Error("invalid state frame");
  const view = new DataView(buffer);
  if (view.getUint8(0) !== 1 || view.getUint8(1) > 1) throw new Error("unsupported state frame");
  const sequence = view.getBigUint64(2, true);
  const speed = view.getFloat64(10, true);
  const unix = view.getBigInt64(18, true);
  if (unix < BigInt(Number.MIN_SAFE_INTEGER) || unix > BigInt(Number.MAX_SAFE_INTEGER)) throw new Error("invalid timestamp");
  const unix_seconds = Number(unix);
  const date = new Date(unix_seconds * 1000);
  if (!Number.isFinite(date.getTime())) throw new Error("invalid timestamp");
  let offset = 26;
  const decoder = new TextDecoder("utf-8", { fatal: true });
  const fields = [];
  for (let i = 0; i < 11; i++) {
    if (offset + 2 > view.byteLength) throw new Error("truncated state frame");
    const length = view.getUint16(offset, true);
    offset += 2;
    if (offset + length > view.byteLength) throw new Error("truncated state frame");
    fields.push(decoder.decode(new Uint8Array(buffer, offset, length)));
    offset += length;
  }
  if (offset !== view.byteLength) throw new Error("invalid state frame length");
  return {
    running: view.getUint8(1) === 1, sequence, speed, unix_seconds,
    utc: date.toISOString(), instance_id: fields[0], current_number: fields[1],
    calendar: fields.slice(2, 9), progress: fields[9], total_uptime_seconds: fields[10],
  };
}

export function startStateTransport({ onState, onFailure, WebSocketClass = globalThis.WebSocket,
  fetchState = globalThis.fetch, clock = () => performance.now(),
  setTimer = setInterval, clearTimer = clearInterval, location = globalThis.location }) {
  let socket = null, lastFrame = -Infinity, attemptAt = -Infinity;
  let retryDelay = 1000;
  let pending = false, generation = 0, closed = false;
  function connect(now) {
    if (socket || !WebSocketClass || now - attemptAt < retryDelay) return;
    attemptAt = now;
    retryDelay = Math.min(30000, retryDelay * 2);
    try {
      const ws = new WebSocketClass(`${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/ws/state`);
      socket = ws;
      ws.binaryType = "arraybuffer";
      ws.onmessage = (event) => {
        if (closed || socket !== ws) return;
        try {
          const data = decodeStateFrame(event.data);
          if (!onState(data)) throw new Error("invalid state");
          lastFrame = clock();
          retryDelay = 1000;
          generation++;
        } catch { ws.close(); }
      };
      ws.onerror = () => ws.close();
      ws.onclose = () => {
        if (socket === ws) { socket = null; lastFrame = -Infinity; }
      };
    } catch { socket = null; }
  }
  async function tick() {
    if (closed) return;
    const now = clock();
    if (socket && now - Math.max(lastFrame, attemptAt) >= 3000) {
      const old = socket;
      socket = null;
      old.close();
    }
    connect(now);
    if (now - lastFrame < 2000 || pending) return;
    pending = true;
    const started = generation;
    try {
      const response = await fetchState("/api/state", { cache: "no-store", signal: AbortSignal.timeout(1000) });
      if (!response.ok) throw new Error("state request failed");
      const data = await response.json();
      if (!closed && started === generation && !onState(data)) throw new Error("invalid state");
    } catch {
      if (!closed && started === generation) onFailure();
    } finally { pending = false; }
  }
  tick();
  const timer = setTimer(tick, 1000);
  return () => { closed = true; clearTimer(timer); if (socket) socket.close(); };
}

export function formatUptime(seconds, language = "ru") {
  const days = seconds / 86400n;
  const hours = seconds / 3600n % 24n;
  const minutes = seconds / 60n % 60n;
  const remainder = seconds % 60n;
  const format = (value) => String(value).replace(/\B(?=(\d{3})+(?!\d))/g, " ");
  if (language === "en") {
    return `${format(days)} d ${hours} h ${minutes} min ${remainder} sec`;
  }
  return `${format(days)} дн. ${hours} ч. ${minutes} мин. ${remainder} сек.`;
}

export function uptimeAt(seconds, elapsedMs) {
  return BigInt(seconds) +
    BigInt(
      Math.floor(Math.max(0, Math.min(MAX_EXTRAPOLATION_MS, elapsedMs)) / 1000),
    );
}

function estimatedChecks(speed, elapsedMs, scale = 1n) {
  if (!Number.isFinite(speed) || speed <= 0 || !Number.isFinite(elapsedMs)) {
    return 0n;
  }
  const micros = BigInt(
    Math.floor(Math.max(0, Math.min(MAX_EXTRAPOLATION_MS, elapsedMs)) * 1000),
  );
  const [mantissa, exponent = "0"] = speed.toString().toLowerCase().split("e");
  const [whole, fraction = ""] = mantissa.split(".");
  const digits = BigInt(whole + fraction);
  const power = Number(exponent) - fraction.length;
  return power >= 0
    ? digits * 10n ** BigInt(power) * micros * scale / 1000000n
    : digits * micros * scale / (1000000n * 10n ** BigInt(-power));
}

export function interpolate(state, elapsedMs) {
  const calendar = state.calendar.map(BigInt);
  let progress = BigInt(state.progress);
  const estimate = state.running ? estimatedChecks(state.speed, elapsedMs) : 0n;
  const current = BigInt(state.current_number) + estimate;
  progress += estimate;
  let carry = progress / RADIX;
  progress %= RADIX;
  for (let i = 0; i < calendar.length && carry > 0n; i++) {
    const value = calendar[i] + carry;
    calendar[i] = value % RADIX;
    carry = value / RADIX;
  }
  return { calendar, progress, current };
}

const CYCLE = RADIX ** 8n;
function position(result) {
  return result.calendar.reduceRight(
        (total, digit) => total * RADIX + digit,
        0n,
      ) * RADIX + result.progress;
}
function ahead(a, b) {
  const distance = (position(a) - position(b) + CYCLE) % CYCLE;
  return distance > 0n && distance < CYCLE / 2n;
}
function fromPosition(value) {
  const progress = value % RADIX;
  value /= RADIX;
  const calendar = [];
  for (let i = 0; i < 7; i++) {
    calendar.push(value % RADIX);
    value /= RADIX;
  }
  return { calendar, progress };
}

export function createSynchronizer() {
  let state = null;
  let receivedAt = 0;
  let floor = null;
  let correction = null;
  let fraction = 0n;
  const precision = 1000000n;
  const retired = new Set();
  return {
    isDuplicate(next) {
      return state !== null && next.instance_id === state.instance_id && BigInt(next.sequence) === BigInt(state.sequence);
    },
    accept(next, now) {
      const oldId = state?.instance_id;
      const newId = next.instance_id;
      const changed = state && oldId !== newId;
      if (changed && newId != null && retired.has(newId)) return false;
      if (!changed && state && next.sequence <= state.sequence) return false;
      if (changed && oldId != null) retired.add(oldId);
      const previous = state && !changed ? this.value(now) : null;
      const previousFraction = state && !changed && state.running
        ? (fraction + estimatedChecks(state.speed, now - receivedAt, precision)) % precision
        : 0n;
      state = next;
      receivedAt = now;
      fraction = next.running ? previousFraction : 0n;
      const incoming = interpolate(next, 0);
      const gap = previous ? (position(incoming) - position(previous) + CYCLE) % CYCLE : 0n;
      correction = previous && next.running ? {
        position: gap <= CYCLE / 2n ? gap : gap - CYCLE,
        current: incoming.current - previous.current,
      } : null;
      floor = previous && !next.running
        ? {
          calendar: next.running || ahead(previous, incoming)
            ? previous.calendar
            : incoming.calendar,
          progress: next.running || ahead(previous, incoming)
            ? previous.progress
            : incoming.progress,
          current: next.running || previous.current > incoming.current
            ? previous.current
            : incoming.current,
        }
        : null;
      return true;
    },
    value(now) {
      if (!state) return null;
      const value = interpolate(state, now - receivedAt);
      if (state.running && fraction) {
        const whole = (estimatedChecks(state.speed, now - receivedAt, precision) + fraction) / precision;
        const extra = whole - estimatedChecks(state.speed, now - receivedAt);
        if (extra) {
          const adjusted = fromPosition((position(value) + extra) % CYCLE);
          value.calendar = adjusted.calendar;
          value.progress = adjusted.progress;
          value.current += extra;
        }
      }
      if (correction) {
        const elapsed = Math.max(0, Math.min(MAX_EXTRAPOLATION_MS, now - receivedAt));
        const remaining = BigInt(Math.max(0, 1000 - Math.floor(elapsed)));
        // Reserve half the measured advancement so a lagging correction cannot stop it.
        const allowance = estimatedChecks(state.speed, elapsed) / 2n;
        const offset = (gap) => gap >= 0n ? -(gap * remaining / 1000n)
          : (-gap > allowance ? -gap - allowance : 0n);
        const adjusted = fromPosition((position(value) + offset(correction.position) + CYCLE) % CYCLE);
        value.calendar = adjusted.calendar;
        value.progress = adjusted.progress;
        value.current += offset(correction.current);
      }
      if (floor) {
        const calendarHeld = ahead(floor, value);
        const currentHeld = floor.current > value.current;
        if (calendarHeld || currentHeld) {
          return {
            calendar: calendarHeld ? floor.calendar : value.calendar,
            progress: calendarHeld ? floor.progress : value.progress,
            current: currentHeld ? floor.current : value.current,
          };
        }
      }
      floor = null;
      return value;
    },
  };
}
