import assert from 'node:assert/strict';
import { after, before, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import type { ViteDevServer } from 'vite';
import type { ResultCountAction } from '../src/components/ResultRowCount.svelte';
import { queryActivity } from '../src/lib/queryProgress.ts';
import type { QueryTimeline } from '../src/lib/queryProgress.ts';
import type { ColumnMeta, QueryResult, SchemaItem } from '../src/lib/types.ts';

let server: ViteDevServer;
let renderGrid: (options?: { hasDetails?: boolean; includeResult?: boolean; batch?: boolean; rowCount?: number; hasMore?: boolean; totalRows?: bigint; countAction?: ResultCountAction }) => string;
let renderDetails: (countAction?: ResultCountAction, totalRows?: bigint, includeSnapshot?: boolean) => string;

before(async () => {
  server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { middlewareMode: true, watch: null, hmr: false, ws: false }, appType: 'custom' });
  const { default: Grid } = await server.ssrLoadModule('/src/components/ResultsGrid.svelte');
  const { default: Details } = await server.ssrLoadModule('/src/components/ResultDetails.svelte');
  const { render } = await server.ssrLoadModule('svelte/server');
  const columns: ColumnMeta[] = [
    { name: 'id', typeName: 'int8', typeOid: 20, sourceName: 'id', primaryKey: true },
    { name: 'parent', typeName: 'text', typeOid: 25, sourceName: 'parent_id' },
    { name: 'text', typeName: 'text', typeOid: 25 },
    { name: 'date', typeName: 'timestamptz', typeOid: 1184 },
    { name: 'enabled', typeName: 'bool', typeOid: 16 },
    { name: 'disabled', typeName: 'bool', typeOid: 16 },
    { name: 'missing', typeName: 'text', typeOid: 25 }
  ].map((column) => ({ generated: false, primaryKey: false, tableSchema: 'public', tableName: 'children', ...column }));
  const result: QueryResult = {
    columns, rows: [{ id: '9007199254740993', parent: 'parent-1', text: '0123', date: '2026-10-15T12:00:00+02:00', enabled: true, disabled: false, missing: null }],
    rowCount: 1, durationMs: 1, autoLimited: false, hasMore: false
  };
  const batchResult = {
    ...result,
    columns: [{ name: 'status', typeName: 'text', typeOid: 0, generated: false, primaryKey: false }],
    rows: [{ status: 'verified' }]
  };
  const schemaItems: SchemaItem[] = [{ schema: 'public', name: 'children', kind: 'table', columns: [], foreignKeys: [{ name: 'parent_fk', columns: ['parent_id'], referencedSchema: 'public', referencedTable: 'parents', referencedColumns: ['id'] }] }];
  renderGrid = ({ hasDetails = false, includeResult = true, batch = false, rowCount = 1, hasMore = false, countAction, totalRows } = {}) => {
    const fixture = batch ? batchResult : result;
    return render(Grid, { props: {
      result: includeResult ? { ...fixture, hasMore, rowCount, rows: Array.from({ length: rowCount }, () => fixture.rows[0]) } : null,
      hasDetails,
      countAction,
      totalRows,
      schemaItems,
      changedCells: [{ rowIndex: 0, column: 'id' }],
      onForeignKeyLookup: async () => { throw new Error('Rendering must not query the database'); }
    } }).body;
  };
  renderDetails = (countAction, totalRows, includeSnapshot = true) => render(Details, { props: {
    context: { connectionName: 'Fixture', snapshot: !includeSnapshot, executedAt: '2026-01-01', execution: { sql: 'SELECT 1' }, rowCount: 1 },
    result: includeSnapshot ? { ...result, hasMore: true } : null, executedAtLabel: 'Jan 1', countAction, totalRows
  } }).body;
});

after(async () => { await server?.close(); });

test('copy query results preselects the clipboard and requires confirmation before paging', async () => {
  const { default: Dialog } = await server.ssrLoadModule('/src/components/ResultExportDialog.svelte');
  const { render } = await server.ssrLoadModule('svelte/server');
  const renderExport = (queryBlockedReason = '') => render(Dialog, { props: {
    defaultFormat: 'tsv', defaultTarget: 'clipboard', selectionRows: 4, loadedRows: 200, hasMore: true,
    connectionName: 'Fixture', queryBlockedReason, progress: null, busy: false,
    onStart: () => { throw new Error('Opening the dialog must not execute a query'); }
  } }).body;
  const html = renderExport();
  assert.match(html, /Destination: Clipboard/);
  assert.match(html, /Rows: Query results \(paged\)/);
  assert.match(html, /Runs the executed SQL again on Fixture/);
  assert.match(html, /Export to clipboard/);
  const blocked = renderExport('Commit or roll back first.');
  assert.match(blocked, /Commit or roll back first/);
  assert.match(blocked, /<button type="submit"[^>]+disabled/);
});

test('compact headers keep type/source/key information in accessible tooltips, with PK and FK icons', () => {
  const html = renderGrid();
  const header = html.slice(html.indexOf('<thead'), html.indexOf('</thead>'));
  assert.doesNotMatch(header, /<small/);
  assert.match(header, /column-key/);
  assert.match(header, /column-link/);
  assert.match(header, /title="Primary key"/);
  assert.match(header, /title="Foreign key"/);
  assert.match(header, /Type: int8/);
  assert.match(header, /Source: public.children.parent_id/);
  assert.match(header, /Foreign key \(parent_id\) → public.parents \(id\)/);
  assert.match(header, /aria-sort="none"/);
  assert.match(header, /Resize id column/);
});

test('typed cells retain exact values, native booleans, NULL and their staged-change indicator', () => {
  const html = renderGrid().replace(/<!--[\s\S]*?-->/g, '');
  for (const type of ['number', 'string', 'date', 'boolean', 'null']) assert.match(html, new RegExp(`cell value-${type}`));
  assert.match(html, /value-boolean[^\"]*false-value/);
  assert.match(html, />9007199254740993<\/button>/);
  assert.match(html, />0123<\/button>/);
  assert.match(html, />2026-10-15T12:00:00\+02:00<\/button>/);
  assert.match(html, />true<\/button>/);
  assert.match(html, />false<\/button>/);
  assert.match(html, />NULL<\/button>/);
  assert.match(html, /<td class="[^\"]*\bchanged\b/);
  assert.match(html, /Row 1, id \(int8\): 9007199254740993/);
});

test('batch metadata never labels a column as text even for an older saved result', () => {
  const html = renderGrid({ batch: true }).replace(/<!--[\s\S]*?-->/g, '');
  const header = html.slice(html.indexOf('<thead'), html.indexOf('</thead>'));
  assert.doesNotMatch(header, /column-type|Type: text/);
  assert.match(header, /Type unavailable/);
  assert.match(html, /Row 1, status \(Type unavailable\): verified/);
});

test('row controls and staged markers distinguish new, required and deleted values in the grid', async () => {
  const { default: Grid } = await server.ssrLoadModule('/src/components/ResultsGrid.svelte');
  const { render } = await server.ssrLoadModule('svelte/server');
  const result = {
    columns: [{ name: 'id', sourceName: 'id', typeOid: 23, typeName: 'int4', identity: true, primaryKey: true },
      { name: 'name', sourceName: 'name', typeOid: 25, typeName: 'text', nullable: false }],
    rows: [{ id: 1, name: 'Original' }, { id: null, name: null }], rowCount: 1, hasMore: false
  };
  const props = { result, insertColumns: ['name'], canModifyRow: true,
    rowDrafts: [{ kind: 'delete', rowIndex: 0 }, { kind: 'insert', rowIndex: 1, edits: {} }],
    changedCells: [{ rowIndex: 1, column: 'id', useDefault: true }, { rowIndex: 1, column: 'name', useDefault: true, required: true }] };
  const editable = render(Grid, { props }).body;
  assert.match(editable, /aria-label="Row actions"/);
  assert.match(editable, /title="Pending deletion"/);
  assert.match(editable, /title="New row"/);
  assert.match(editable, /Row 2, id .*Generated/);
  assert.match(editable, /Row 2, name .*Required/);
  assert.doesNotMatch(render(Grid, { props: { ...props, readOnly: true } }).body, /aria-label="Row actions"/);
});

test('a saved execution without rows can still open Details', () => {
  const html = renderGrid({ hasDetails: true, includeResult: false });
  assert.match(html, /data-result-view="grid"[^>]+aria-selected="true"/);
  assert.match(html, /data-result-view="details"/);
  assert.doesNotMatch(html, /data-result-view="record"/);
});

test('Grid keeps the finished log for empty results and Details always shows the same timeline', async () => {
  const { default: Grid } = await server.ssrLoadModule('/src/components/ResultsGrid.svelte');
  const { default: Details } = await server.ssrLoadModule('/src/components/ResultDetails.svelte');
  const { default: Progress } = await server.ssrLoadModule('/src/components/QueryProgressLog.svelte');
  const { render } = await server.ssrLoadModule('svelte/server');
  const executedAt = '2026-12-15T10:00:00.990Z';
  const timeline: QueryTimeline = {
    startedAt: Date.parse(executedAt), elapsedMs: 16,
    steps: [{ stage: 'gettingConnection', elapsedMs: 0 }, { stage: 'executingSql', elapsedMs: 5.2 }]
  };
  const live = render(Progress, { props: timeline }).body;
  assert.match(live, /class="[^"]*\bcurrent\b/);
  assert.doesNotMatch(live, /rows updated/);

  const update: QueryResult = {
    columns: [], rows: [], rowCount: 4, durationMs: 8, autoLimited: false, hasMore: false,
    commitFeedback: { rowVerb: 'updated', affectedRows: 4, transactionId: 'tx', outcome: 'pending' }
  };
  const empty: QueryResult = {
    ...update, columns: [{ name: 'id', typeOid: 23, typeName: 'int4', generated: false, primaryKey: true }],
    rowCount: 0, commitFeedback: undefined
  };
  const cases: [QueryResult | null, string][] = [
    [update, '4 rows updated'], [empty, '0 rows returned'],
    [{ ...empty, rows: [{ id: 1 }], rowCount: 1 }, '1 row returned'], [null, 'Query failed']
  ];
  for (const [result, summary] of cases) {
    const activity = queryActivity(timeline, result);
    const context = { activity, connectionName: 'Test', executedAt, execution: { sql: 'SELECT 1' } };
    const grid = render(Grid, { props: { result, activity, hasDetails: true } }).body;
    const details = render(Details, { props: { result, context, executedAtLabel: 'Dec 15' } }).body;
    const emptyResult = result && !result.rows.length;
    if (!emptyResult) assert.doesNotMatch(grid, /Query progress/);
    assert.match(details, /Activity log/);
    for (const html of emptyResult ? [grid, details] : [details]) {
      assert.match(html, /Get database connection[\s\S]*Execute SQL and fetch rows[\s\S]*10 ms/);
      assert.match(html, /datetime="2026-12-15T10:00:00.995Z"/);
      assert.match(html, /datetime="2026-12-15T10:00:01.006Z"/);
      assert.ok(html.includes(summary));
      assert.doesNotMatch(html, /class="[^"]*\bcurrent\b/);
    }
  }
});

test('the scroll canvas has the full result height independently of the rendered rows', () => {
  const html = renderGrid({ rowCount: 2000 });
  const canvas = html.match(/<div[^>]*class="grid-canvas\b[^>]*>/)?.[0] ?? '';
  assert.match(canvas, /height:\s*56028px/);
  assert.equal((html.match(/class="spacer-row\b/g) ?? []).length, 2);
  const visibleRows = (html.match(/<tr aria-rowindex=/g) ?? []).length;
  assert.ok(visibleRows > 0 && visibleRows < 40);
});

test('Grid and Details offer the same count action and display the exact counted total', () => {
  const action = { counting: false, blockedReason: '', onGetTotal: () => {} };
  const totalRows = 9007199254740993n;
  const renderPartialGrid = (countAction: ResultCountAction, totalRows?: bigint) => renderGrid({ hasMore: true, countAction, totalRows });
  for (const render of [renderPartialGrid, renderDetails]) {
    assert.match(render(action), /1 loaded · /);
    assert.match(render(action), /more available/);
    assert.match(render(action), /aria-haspopup="dialog"[^>]*>Get total<\/button>/);
    assert.match(render({ ...action, counting: true }), /disabled[^>]*>Counting…<\/button>/);
    const counted = render(action, totalRows);
    assert.ok(counted.includes(`${totalRows.toLocaleString()} total`));
    assert.doesNotMatch(counted, /more available|Get total/);
  }
  assert.doesNotMatch(renderGrid({ countAction: action }), /Get total/);
});

test('Details can show a saved total even when history did not keep a snapshot', () => {
  const details = renderDetails(undefined, 20n, false);
  assert.match(details, /1 loaded · /);
  assert.match(details, /20 total/);
  assert.doesNotMatch(details, /Get total|Activity log/);
});
