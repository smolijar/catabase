import assert from 'node:assert/strict';
import test from 'node:test';
import { askBeforeRun, resetConfirmations, reviewDialog, setConfirmation, summarizeBatch } from '../src/lib/executionReview.ts';
import type { RunReview, RunRoute } from '../src/lib/executionReview.ts';
import type { BatchStatement } from '../src/lib/types.ts';

const target = { id: 'local' };
const sql = ['INSERT INTO t VALUES (1)', 'INSERT INTO t VALUES (1)', 'DELETE FROM t'];

function review(route: RunRoute, statements = sql): RunReview {
  return {
    statements,
    plan: { mode: route === 'autoBatch' ? 'auto' : 'smart', route, command: null, transactionId: null, pageSize: 200 }
  };
}

test('show one prompt for separate execution, scoped to a saved connection and mode', t => {
  const values = new Map<string, string>();
  const original = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', {
    configurable: true, value: {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => values.set(key, value),
      removeItem: (key: string) => values.delete(key)
    }
  });
  t.after(() => {
    if (original) Object.defineProperty(globalThis, 'localStorage', original);
    else Reflect.deleteProperty(globalThis, 'localStorage');
  });
  assert.equal(reviewDialog(review('standard'), target, false), 'batch');
  assert.equal(reviewDialog(review('standard'), target, true), null);
  assert.equal(reviewDialog(review('standard', sql.slice(0, 2)), target, false), null);
  assert.equal(reviewDialog(review('autoBatch', sql.slice(0, 2)), target, false), 'execution');
  assert.equal(reviewDialog(review('smartOutside', ['VACUUM']), target, true), 'execution');
  setConfirmation(target, 'autoBatch', false);
  assert.equal(reviewDialog(review('autoBatch'), target, false), null);
  assert.equal(reviewDialog(review('autoBatch'), target, true), null);
  assert.equal(reviewDialog(review('autoBatch'), { id: 'prod' }, false), 'execution');
  assert.equal(reviewDialog(review('smartOutside'), target, false), 'execution');
  setConfirmation(target, 'smartOutside', false);
  for (const route of ['manualBlocked', 'transactionOpen', 'explicitTransaction', 'mixed'] as const) {
    assert.equal(reviewDialog(review(route), target, false), 'execution');
  }
  setConfirmation(target, 'autoBatch', true);
  assert.ok(askBeforeRun(target, 'autoBatch'));
  assert.ok(!askBeforeRun(target, 'smartOutside'));
  resetConfirmations(target.id);
  assert.ok(askBeforeRun(target, 'smartOutside'));
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, get() { throw new Error('unavailable'); } });
  assert.equal(reviewDialog(review('autoBatch'), target, false), 'execution');
});

function recorded(text: string, success: boolean): BatchStatement {
  return {
    statement: { text, start: 0, end: text.length }, historyEntryId: null, durationMs: 4,
    result: success ? { rows: [], columns: [], rowCount: 1, durationMs: 4, autoLimited: false, hasMore: false } : null
  };
}

test('partial completion keeps a committed prefix, the actual failed statement and untouched suffix', () => {
  const done = recorded(sql[0], true);
  const failed = recorded(sql[1], false);
  const error = { code: '23505', message: 'duplicate key' };
  const summary = summarizeBatch(sql, [done, failed], error);
  assert.equal(summary.title, 'Stopped at statement 2 of 3');
  assert.equal(summary.details, '1 committed · 1 failed · 1 not run');
  assert.deepEqual(summary.rows.map(r => r.state), ['Committed', 'Failed', 'Not run']);
  assert.equal(summary.rows[1].error, error);
  assert.equal(summary.rows[2].durationMs, undefined);
  const cancelled = { code: '57014', message: 'cancelled' };
  assert.deepEqual(summarizeBatch(sql, [done], cancelled).rows.map(r => r.state), ['Committed', 'Not run', 'Not run']);
  assert.equal(summarizeBatch(sql, [done, failed], cancelled).rows[1].state, 'Cancelled');
  assert.equal(summarizeBatch(sql, [done], { message: 'connection closed', connectionFailure: 'closed' }).rows[1].state, 'Unconfirmed');
});

test('completed batches show the actual SQL and handle a late cancellation without inventing a statement', () => {
  const planned = ['SELECT 1', 'SELECT 2'];
  const results = planned.map(text => ({ ...recorded(text, true), executedSql: text + ' LIMIT 201' }));
  const summary = summarizeBatch(planned, results);
  assert.equal(summary.stopped, false);
  assert.equal(summary.rows[1].sql, 'SELECT 2 LIMIT 201');
  assert.equal(summary.rows[1].durationMs, 4);
  assert.equal(summarizeBatch(planned, results, { code: '57014', message: 'cancelled' }).title, 'Cancelled after 2 of 2 statements');
});
