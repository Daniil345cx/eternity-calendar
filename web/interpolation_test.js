import { createSynchronizer, interpolate, RADIX } from './interpolation.js';

function equal(actual, expected) {
  if (String(actual) !== String(expected)) throw new Error(`expected ${expected}, got ${actual}`);
}
function state(overrides = {}) {
  return { calendar: Array(7).fill('0'), progress: '0', speed: 10, running: true, ...overrides };
}
Deno.test('interpolates completed checks', () => {
  equal(interpolate(state(), 1500).progress, 15n);
});
Deno.test('carries at u128 MAX through calendar digits', () => {
  const result = interpolate(state({ progress: String(RADIX - 1n), calendar: [String(RADIX - 1n), String(RADIX - 1n), '0', '0', '0', '0', '0'], speed: 1 }), 1000);
  equal(result.progress, 0n);
  equal(result.calendar.join(','), '0,0,1,0,0,0,0');
});
Deno.test('wraps all seven calendar digits', () => {
  const result = interpolate(state({ progress: String(RADIX - 1n), calendar: Array(7).fill(String(RADIX - 1n)), speed: 1 }), 1000);
  equal(result.calendar.join(','), '0,0,0,0,0,0,0');
});
Deno.test('paused state does not advance and elapsed time is bounded', () => {
  equal(interpolate(state({ running: false }), 1000).progress, 0n);
  equal(interpolate(state(), 100000).progress, 100n);
  equal(interpolate(state(), -1).progress, 0n);
});
Deno.test('holds prediction until a newer snapshot catches up', () => {
  const sync = createSynchronizer();
  sync.accept(state({ instance_id: 'a', sequence: 1 }), 0);
  equal(sync.value(1000).progress, 10n);
  sync.accept(state({ instance_id: 'a', sequence: 2, progress: '5' }), 1000);
  equal(sync.value(1000).progress, 10n);
  equal(sync.value(2000).progress, 15n);
});
Deno.test('rejects stale and duplicate responses and retired instances', () => {
  const sync = createSynchronizer();
  equal(sync.accept(state({ instance_id: 'a', sequence: 4, progress: '4' }), 0), true);
  equal(sync.accept(state({ instance_id: 'a', sequence: 3 }), 1), false);
  equal(sync.accept(state({ instance_id: 'a', sequence: 4 }), 2), false);
  equal(sync.value(0).progress, 4n);
  equal(sync.accept(state({ instance_id: 'b', sequence: 0 }), 3), true);
  equal(sync.accept(state({ instance_id: 'a', sequence: 5 }), 4), false);
  equal(sync.value(3).progress, 0n);
});
Deno.test('stopped prediction holds and restart resets it', () => {
  const sync = createSynchronizer();
  sync.accept(state({ instance_id: 'a', sequence: 1 }), 0);
  sync.accept(state({ instance_id: 'a', sequence: 2, running: false, progress: '2' }), 1000);
  equal(sync.value(2000).progress, 10n);
  sync.accept(state({ instance_id: 'b', sequence: 0, progress: '1' }), 2000);
  equal(sync.value(2000).progress, 1n);
});
Deno.test('prediction is retained across the full calendar wrap', () => {
  const sync = createSynchronizer();
  const digits = Array(7).fill(String(RADIX - 1n));
  sync.accept(state({ instance_id: 'a', sequence: 1, calendar: digits, progress: String(RADIX - 1n), speed: 1 }), 0);
  sync.accept(state({ instance_id: 'a', sequence: 2, calendar: digits, progress: String(RADIX - 1n), speed: 1 }), 1000);
  equal(sync.value(1000).calendar.join(','), '0,0,0,0,0,0,0');
  equal(sync.value(1000).progress, 0n);
});
