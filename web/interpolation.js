/*! SPDX-License-Identifier: AGPL-3.0-only */

export const RADIX = (1n << 128n) - 1n;
export const MAX_EXTRAPOLATION_MS = 300000;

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

function estimatedChecks(speed, elapsedMs) {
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
    ? digits * 10n ** BigInt(power) * micros / 1000000n
    : digits * micros / (1000000n * 10n ** BigInt(-power));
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

export function createSynchronizer() {
  let state = null;
  let receivedAt = 0;
  let floor = null;
  const retired = new Set();
  return {
    accept(next, now) {
      const oldId = state?.instance_id;
      const newId = next.instance_id;
      const changed = state && oldId !== newId;
      if (changed && newId != null && retired.has(newId)) return false;
      if (!changed && state && next.sequence <= state.sequence) return false;
      if (changed && oldId != null) retired.add(oldId);
      const previous = state && !changed ? this.value(now) : null;
      state = next;
      receivedAt = now;
      const incoming = interpolate(next, 0);
      floor = previous
        ? {
          calendar: ahead(previous, incoming)
            ? previous.calendar
            : incoming.calendar,
          progress: ahead(previous, incoming)
            ? previous.progress
            : incoming.progress,
          current: previous.current > incoming.current
            ? previous.current
            : incoming.current,
        }
        : null;
      return true;
    },
    value(now) {
      if (!state) return null;
      const value = interpolate(state, now - receivedAt);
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
