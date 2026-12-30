import assert from 'node:assert/strict';
import { after, before, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import type { ViteDevServer } from 'vite';
import type { RunRoute } from '../src/lib/executionReview.ts';

let server: ViteDevServer;
let renderDialog: (initialConnectionId?: string) => string;
let renderBatch: (statements: string[]) => string;
let renderReview: (route: RunRoute) => string;

before(async () => {
  server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { middlewareMode: true, watch: null, hmr: false, ws: false }, appType: 'custom' });
  const { default: Dialog } = await server.ssrLoadModule('/src/components/ResumeConnectionDialog.svelte');
  const { default: Batch } = await server.ssrLoadModule('/src/components/RunBatchDialog.svelte');
  const { default: Review } = await server.ssrLoadModule('/src/components/ExecutionReview.svelte');
  const { render } = await server.ssrLoadModule('svelte/server');
  const connection = { id: 'production', name: 'Production <admin>', username: 'postgres', password: 'must-not-render-secret', database: 'production_db', host: 'prod.example.invalid', port: 5432, ssl: true };
  const appearance = { color: 'red', environment: 'PROD ROOT' };
  renderDialog = (initialConnectionId = 'production') => render(Dialog, { props: {
    connections: [connection], initialConnectionId, appearances: { production: appearance },
    statements: ['select 42;'], themeKey: 'tuxedo', onConfirm: () => {}, onClose: () => {}
  } }).body;
  renderBatch = statements => render(Batch, { props: {
    connection, appearance, statements, themeKey: 'tuxedo', onConfirm: () => {}, onClose: () => {}
  } }).body;
  renderReview = route => render(Review, { props: {
    review: {
      plan: { mode: route === 'autoBatch' ? 'auto' : 'smart', route, command: 'CREATE INDEX CONCURRENTLY' },
      statements: ['CREATE INDEX CONCURRENTLY a ON t(id)', 'CREATE INDEX CONCURRENTLY b ON t(foo)']
    },
    connection, appearance, themeKey: 'tuxedo', onConfirm: () => {}, onClose: () => {}, onChangeMode: () => {}
  } }).body;
});

test('independent commits show their SQL and consequences with Cancel initially focused', () => {
  for (const route of ['autoBatch', 'smartOutside'] as const) {
    const html = renderReview(route);
    assert.match(html, /stops at the first error/);
    assert.match(html, /commits immediately/);
    assert.match(html, /Don’t show this again/);
    assert.match(html, /PROD ROOT/);
    assert.match(html, /Run separately/);
    assert.match(html, /<button[^>]*autofocus[^>]*>Cancel/);
    assert.doesNotMatch(html, /must-not-render-secret|<admin>/);
    assert.equal((html.match(/aria-label="SQL preview"/g) ?? []).length, 2);
  }
});

test('blocked selections cannot be approved or suppressed, even when switching modes', () => {
  for (const route of ['manualBlocked', 'transactionOpen', 'explicitTransaction', 'mixed'] as const) {
    const html = renderReview(route);
    assert.doesNotMatch(html, /Don’t show this again|Run separately|Run and commit/);
    assert.equal(html.includes('Switch to Auto-commit'), route === 'manualBlocked');
  }
});

test('batch review shows each of the first five statements separately and counts the rest', () => {
  const statements = Array.from({ length: 7 }, (_, index) => `SELECT ${101 + index};`);
  const html = renderBatch(statements);
  assert.match(html, /Run 7 statements/);
  assert.match(html, /and 2 more/);
  assert.equal((html.match(/aria-label="SQL preview"/g) ?? []).length, 5);
  for (const sql of statements.slice(0, 5)) assert.ok(html.includes(sql), sql);
  assert.doesNotMatch(html, /SELECT 10[67];/);
});
after(async () => { await server?.close(); });

test('connection review exposes environment, color and exact target without credentials', () => {
  const html = renderDialog();
  assert.match(html, /data-conn="red"/);
  assert.match(html, /red connection color/);
  for (const text of ['PROD ROOT', 'postgres', 'production_db', 'prod.example.invalid:5432', 'Required', 'select 42;', 'Connect &amp; run']) assert.ok(html.includes(text), text);
  assert.match(html, /Production &lt;admin(?:>|&gt;)/);
  assert.doesNotMatch(html, /<admin>/);
  assert.doesNotMatch(html, /must-not-render-secret/);
  assert.ok(html.includes('>Cancel</button>'));
});

test('connection review gives initial focus to an enabled Connect & run button', () => {
  const autofocusButtons = renderDialog().match(/<button\b[^>]*\sautofocus(?=[\s=>])[^>]*>/g) ?? [];
  assert.equal(autofocusButtons.length, 1);
  assert.match(autofocusButtons[0], /\sclass="primary\b/);

  const unavailable = renderDialog('missing-connection');
  assert.doesNotMatch(unavailable, /<button\b[^>]*\sautofocus(?=[\s=>])/);
  assert.match(unavailable, /<button\b(?=[^>]*\sclass="primary\b)[^>]*\sdisabled(?=[\s=>])/);
});
