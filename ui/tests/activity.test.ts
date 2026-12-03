import assert from 'node:assert/strict';
import { test } from 'node:test';
import { get } from 'svelte/store';

test('clearing the log persists across reloads and finished operations stay cleared', async (context) => {
  const saved = new Map<string, string>([['catabase.activity', JSON.stringify([{
    id: 'older', category: 'clipboard', title: 'Copy SQL', status: 'running', startedAt: '2026-10-29T10:00:00Z'
  }])]]);
  const originalStorage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', {
    configurable: true,
    value: { getItem: (key: string) => saved.get(key) ?? null, setItem: (key: string, value: string) => saved.set(key, value) }
  });
  context.after(() => {
    if (originalStorage) Object.defineProperty(globalThis, 'localStorage', originalStorage);
    else Reflect.deleteProperty(globalThis, 'localStorage');
  });

  const { activityLog, clearActivityLog, recordQueryActivity, startActivity } = await import('../src/lib/activity.ts');
  assert.equal(get(activityLog).clearedAt, null);
  assert.equal(get(activityLog).events[0].status, 'interrupted');

  const finishOld = startActivity('schema', 'Load schema');
  const finishQuery = startActivity('query', 'Run query', 'Bookshop', 'query-token');
  const preparing = { stage: 'preparingSql', elapsedMs: 42 } as const;
  recordQueryActivity('query-token', preparing);
  recordQueryActivity('different-token', { stage: 'executingSql', elapsedMs: 43 });
  const interrupted = await import(new URL('../src/lib/activity.ts?interrupted', import.meta.url).href) as typeof import('../src/lib/activity.ts');
  assert.equal(get(interrupted.activityLog).events.at(-1)?.status, 'interrupted');
  assert.deepEqual(get(interrupted.activityLog).events.at(-1)?.progress, [preparing]);
  const beforeClear = Date.now();
  clearActivityLog();
  const cleared = get(activityLog);
  assert.deepEqual(cleared.events, []);
  assert.ok(cleared.clearedAt !== null && cleared.clearedAt >= beforeClear);

  finishOld('completed');
  recordQueryActivity('query-token', { stage: 'executingSql', elapsedMs: 60 });
  finishQuery('cancelled');
  assert.deepEqual(get(activityLog), cleared);

  const finishNew = startActivity('connection', 'Check connection', 'Bookshop');
  finishNew('completed', 'Connection healthy');
  const finishRun = startActivity('query', 'Run query', 'Bookshop', 'new-query');
  recordQueryActivity('new-query', preparing);
  finishRun('cancelled', 'SQLSTATE 57014');
  const reopened = await import(new URL('../src/lib/activity.ts?reopened', import.meta.url).href) as typeof import('../src/lib/activity.ts');
  assert.deepEqual(get(reopened.activityLog), get(activityLog));
  assert.equal(get(reopened.activityLog).clearedAt, cleared.clearedAt);
  assert.deepEqual(get(reopened.activityLog).events.map(event => event.title), ['Check connection', 'Run query']);
  assert.equal(get(reopened.activityLog).events.at(-1)?.status, 'cancelled');
  assert.deepEqual(get(reopened.activityLog).events.at(-1)?.progress, [preparing]);
});
