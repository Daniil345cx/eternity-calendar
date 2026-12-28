export const RADIX = (1n << 128n) - 1n;
export const MAX_EXTRAPOLATION_MS = 10000;

export function interpolate(state, elapsedMs) {
  const calendar = state.calendar.map(BigInt);
  let progress = BigInt(state.progress);
  const elapsed = Math.max(0, Math.min(MAX_EXTRAPOLATION_MS, elapsedMs));
  const estimate = state.running && Number.isFinite(state.speed) && state.speed > 0
    ? Math.floor(state.speed * elapsed / 1000) : 0;
  if (!Number.isSafeInteger(estimate) || estimate <= 0) return { calendar, progress };
  progress += BigInt(estimate);
  let carry = progress / RADIX;
  progress %= RADIX;
  for (let i = 0; i < calendar.length && carry > 0n; i++) {
    const value = calendar[i] + carry;
    calendar[i] = value % RADIX;
    carry = value / RADIX;
  }
  return { calendar, progress };
}

const CYCLE = RADIX ** 8n;
function position(result) {
  return result.calendar.reduceRight((total, digit) => total * RADIX + digit, 0n) * RADIX + result.progress;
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
      floor = previous && ahead(previous, incoming) ? previous : null;
      return true;
    },
    value(now) {
      if (!state) return null;
      const value = interpolate(state, now - receivedAt);
      if (floor && ahead(floor, value)) return floor;
      floor = null;
      return value;
    }
  };
}
