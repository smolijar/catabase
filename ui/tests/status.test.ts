import assert from 'node:assert/strict';
import test from 'node:test';
import { formatProgressTime } from '../src/lib/queryProgress.ts';
import { formatRunningDuration } from '../src/lib/status.ts';

test('live timers keep a tenth of a second throughout a run', () => {
  const startedAt = 10_000;
  assert.deepEqual([0, 99, 100, 1_234, 9_999, 10_000, 10_999, 11_000].map((elapsed) => (
    formatRunningDuration(startedAt, startedAt + elapsed)
  )), ['0.0s', '0.0s', '0.1s', '1.2s', '9.9s', '10.0s', '10.9s', '11.0s']);
});

test('timers roll over to minutes and hours at the correct boundaries', () => {
  assert.deepEqual([59_999, 60_000, 400_000, 3_599_999, 3_600_000, 4_000_123].map(elapsed => formatRunningDuration(0, elapsed)),
    ['59.9s', '1m 0.0s', '6m 40.0s', '59m 59.9s', '1h 0m 0.0s', '1h 6m 40.1s']);
});

test('measured query steps keep millisecond detail for short phases and use larger units for long phases', () => {
  assert.deepEqual([6, 1_450, 64_250, 3_600_000].map(formatProgressTime), ['6 ms', '1.45s', '1m 4.25s', '1h 0m 0.00s']);
});

test('new operations reset elapsed time and absent or backwards clocks never show negative time', () => {
  assert.equal(formatRunningDuration(75_400, 75_400), '0.0s');
  assert.equal(formatRunningDuration(null, 75_400), '0.0s');
  assert.equal(formatRunningDuration(undefined, 75_400), '0.0s');
  assert.equal(formatRunningDuration(75_400, 75_000), '0.0s');
});

test('transaction duration uses its server timestamp and advances while idle between queries', () => {
  const startedAt = '2026-10-08T13:45:00+02:00';
  const startMs = Date.parse(startedAt);
  assert.deepEqual([0, 100, 1_234, 65_400].map((elapsed) => (
    formatRunningDuration(startedAt, startMs + elapsed)
  )), ['0.0s', '0.1s', '1.2s', '1m 5.4s']);
  // Starting another query does not reset the open transaction's clock.
  assert.equal(formatRunningDuration(startMs + 65_400, startMs + 66_600), '1.2s');
  assert.equal(formatRunningDuration(startedAt, startMs + 66_600), '1m 6.6s');
  assert.equal(formatRunningDuration('2026-10-08T11:45:00Z', startMs + 66_600), '1m 6.6s');
});

test('missing, malformed or future transaction timestamps do not display NaN or negative durations', () => {
  const nowMs = Date.parse('2026-10-08T11:45:00Z');
  for (const startedAt of [null, undefined, '', 'not a date', Number.NaN, '2026-10-08T11:46:00Z']) {
    assert.equal(formatRunningDuration(startedAt, nowMs), '0.0s');
  }
});
