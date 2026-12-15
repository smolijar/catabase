import assert from 'node:assert/strict';
import test from 'node:test';
import { finishQueryProgress, queryActivity } from '../src/lib/queryProgress.ts';
import type { QueryTimeline } from '../src/lib/queryProgress.ts';
import type { QueryResult } from '../src/lib/types.ts';

const live: QueryTimeline = {
  startedAt: Date.parse('2026-12-15T10:00:00Z'), elapsedMs: 16,
  steps: [{ stage: 'gettingConnection', elapsedMs: 0 }]
};
const result: QueryResult = {
  columns: [], rows: [], rowCount: 0, durationMs: 5, hasMore: false, autoLimited: false
};

test('a fast response supplies all steps before the live events arrive', () => {
  const recorded = [
    ...live.steps,
    { stage: 'executingSql', elapsedMs: 8 },
    { stage: 'savingHistory', elapsedMs: 12 },
    { stage: 'returningResults', elapsedMs: 14 }
  ] as const;
  assert.deepEqual(finishQueryProgress(live, recorded), { ...live, steps: recorded });
  assert.deepEqual(finishQueryProgress(live), live);
  assert.deepEqual(live.steps, [{ stage: 'gettingConnection', elapsedMs: 0 }]);
});

test('a cancellation request is retained in order and the end cannot predate the final step', () => {
  const cancellation = { stage: 'requestingCancellation', elapsedMs: 12 } as const;
  const recorded = [...live.steps, { stage: 'executingSql', elapsedMs: 6 }, { stage: 'returningResults', elapsedMs: 16.4 }] as const;
  const progress = finishQueryProgress({ ...live, steps: [...live.steps, cancellation] }, recorded);
  assert.deepEqual(progress.steps, [recorded[0], recorded[1], cancellation, recorded[2]]);
  assert.equal(progress.elapsedMs, 16.4);
});

test('the statement count is separate from transaction status and the number of grid rows', () => {
  const commitFeedback = { outcome: 'pending', transactionId: 'tx', affectedRows: 4, rowVerb: 'updated' } as const;
  assert.equal(queryActivity(live, { ...result, commitFeedback }).summary, '4 rows updated');
  assert.equal(queryActivity(live, { ...result, rowCount: 1 }, 'deleted').summary, '1 row deleted');
  assert.equal(queryActivity(live, result, 'updated').summary, '0 rows updated');
  assert.equal(queryActivity(live, { ...result, rowCount: 2 }, 'inserted').summary, '2 rows inserted');
  assert.equal(queryActivity(live, { ...result, rowCount: 3 }, 'affected').summary, '3 rows affected');
  assert.equal(queryActivity(live, result).summary, 'Statement completed');
  assert.equal(queryActivity(live, null).failed, true);
});

test('read counts distinguish an empty SELECT, a single row and a limited page', () => {
  const select = { ...result, columns: [{ name: 'id', typeOid: 23, typeName: 'int4', generated: false, primaryKey: true }] };
  assert.equal(queryActivity(live, select).summary, '0 rows returned');
  assert.equal(queryActivity(live, { ...select, rowCount: 1, rows: [{ id: 1 }] }).summary, '1 row returned');
  const page = { ...select, rowCount: 200, autoLimited: true, hasMore: true };
  const activity = queryActivity(live, page);
  page.rowCount = 400;
  assert.equal(activity.summary, '200 rows returned · more available');
});
