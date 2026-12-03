import assert from 'node:assert/strict';
import test from 'node:test';
import { assessRowEditing, buildRowUpdates, originalEditColumns, stageCellEdits } from '../src/lib/rowEditing.ts';
import type { ColumnMeta, QueryResult, RowKey } from '../src/lib/types.ts';

const column = (name: string, more: Partial<ColumnMeta> = {}): ColumnMeta => ({ name, sourceName: name, tableSchema: 'public', tableName: 'items', typeName: 'text', typeOid: 25, generated: false, primaryKey: false, ...more });
const key = (columns: string[], more: Partial<RowKey> = {}): RowKey => ({ schema: 'public', table: 'items', columns, primaryKey: true, nullsNotDistinct: false, ...more });
const data = (columns: ColumnMeta[] = [column('id', { primaryKey: true }), column('name')], rowKeys: RowKey[] = [key(['id'])], rows: Record<string, unknown>[] = [{ id: 'one', name: 'old' }]): QueryResult => ({ columns, rowKeys, rows, rowCount: rows.length, durationMs: 1, hasMore: false, autoLimited: false });

test('a partial composite PK is disabled even when a projected column has its PK flag', () => {
  const result = data([column('id', { primaryKey: true }), column('name')], [key(['id', 'tenant_id'])]);
  assert.equal(assessRowEditing(result).target, null);
  assert.match(assessRowEditing(result).reason, /Missing a complete primary key or unique key/);
  result.columns.push(column('tenant_id'));
  result.rows[0].tenant_id = 'tenant';
  assert.deepEqual(assessRowEditing(result).target?.key.columns, ['id', 'tenant_id']);
});

test('a complete unique key works without the PK and a complete PK is preferred', () => {
  const unique = key(['name'], { primaryKey: false });
  const result = data([column('id'), column('name')], [unique, key(['id'])]);
  assert.equal(assessRowEditing(result).target?.key.primaryKey, true);
  result.columns = [column('name')];
  assert.equal(assessRowEditing(result).target?.key.primaryKey, false);
});

test('composite unique keys require all components and safe values in every loaded row', () => {
  const result = data([column('id'), column('name')], [key(['id', 'name'], { primaryKey: false })]);
  assert.ok(assessRowEditing(result).target);
  result.rows.push({ id: 'two', name: null });
  assert.equal(assessRowEditing(result).target, null);
  result.rowKeys![0].nullsNotDistinct = true;
  assert.ok(assessRowEditing(result).target);
  delete result.rows[1].name;
  assert.equal(assessRowEditing(result).target, null);
});

test('duplicate source rows and ambiguous aliases cannot enter edit mode', () => {
  const result = data();
  result.rows.push({ id: 'one', name: 'other' });
  assert.match(assessRowEditing(result).reason, /repeats the same row key/);
  result.rows.pop();
  result.columns.push(column('alias', { sourceName: 'id' }));
  assert.match(assessRowEditing(result).reason, /ambiguous/);
  result.columns[2] = column('name', { sourceName: 'other' });
  assert.match(assessRowEditing(result).reason, /ambiguous/);
});

test('expressions, generated values and unsupported placeholders are read-only', () => {
  const result = data();
  result.columns.push(column('expression', { sourceName: null, tableSchema: null, tableName: null }), column('generated', { generated: true }), column('array', { typeName: '_text' }));
  assert.deepEqual(assessRowEditing(result).target?.editableColumns.map((column) => column.name), ['id', 'name']);
  result.columns[0].typeName = 'custom_enum';
  assert.match(assessRowEditing(result).reason, /type that cannot be safely edited/);
});

test('decoded enum labels can be edited with their exact original values', () => {
  const status = column('status', { typeName: 'account_status', typeOid: 30_000, isEnum: true });
  const result = data([column('id'), status], [key(['id'])], [
    { id: 'one', status: 'verified' }, { id: 'two', status: null }
  ]);
  const target = assessRowEditing(result).target!;
  assert.deepEqual(buildRowUpdates(target, result.rows, [
    { rowIndex: 0, column: 'status', oldValue: 'verified', newValue: ' k ověření ' }
  ])[0], {
    schema: 'public', table: 'items', keyColumns: ['id'],
    values: { status: ' k ověření ' }, original: { id: 'one', status: 'verified' }
  });
  delete status.isEnum;
  assert.deepEqual(assessRowEditing(result).target?.editableColumns.map((column) => column.name), ['id']);
});

test('batch results explain why column metadata prevents editing', () => {
  const result = data([{ ...column('status'), typeOid: 0, sourceName: null }], [], [{ status: 'verified' }]);
  assert.equal(assessRowEditing(result).target, null);
  assert.match(assessRowEditing(result).reason, /Column metadata is unavailable for this batch/);
});

test('decoded arrays are editable with original literals; legacy placeholders stay read-only', () => {
  const result = data([column('id'), column('tags', { typeName: '_text' }), column('numbers', { typeName: '_numeric' })], [key(['id'])], [{ id: 'one', tags: '[0:1]={"one",NULL}', numbers: '{"9007199254740993"}' }]);
  const target = assessRowEditing(result).target!;
  assert.deepEqual(target.editableColumns.map((column) => column.name), ['id', 'tags', 'numbers']);
  assert.deepEqual(buildRowUpdates(target, result.rows, [{ rowIndex: 0, column: 'tags', oldValue: result.rows[0].tags, newValue: '{}' }])[0], {
    schema: 'public', table: 'items', keyColumns: ['id'], values: { tags: '{}' }, original: { id: 'one', tags: '[0:1]={"one",NULL}' }
  });
  result.rows[0].tags = '<_text>';
  assert.deepEqual(assessRowEditing(result).target!.editableColumns.map((column) => column.name), ['id', 'numbers']);
  result.rows[0].tags = null;
  assert.ok(assessRowEditing(result).target!.editableColumns.some((column) => column.name === 'tags'));
});

test('multi-table, no-key and legacy results fail closed rather than guessing uniqueness', () => {
  const result = data();
  result.columns[1].tableName = 'other';
  assert.equal(assessRowEditing(result).target, null);
  result.columns[1].tableName = 'items';
  delete result.rowKeys;
  assert.equal(assessRowEditing(result).target, null);
  result.rowKeys = [key(['id'], { table: 'other' })];
  assert.equal(assessRowEditing(result).target, null);
});

test('aliased keys and edits use source names, only key plus changed originals are sent', () => {
  const result = data([column('item_id', { sourceName: 'id' }), column('label', { sourceName: 'name' }), column('unrelated')], [key(['id'])], [{ item_id: 'old-key', label: 'old', unrelated: '<_text>' }]);
  const target = assessRowEditing(result).target!;
  const changes = [{ rowIndex: 0, column: 'label', oldValue: 'old', newValue: 'new' }];
  assert.deepEqual(buildRowUpdates(target, result.rows, changes), [{ schema: 'public', table: 'items', keyColumns: ['id'], values: { name: 'new' }, original: { id: 'old-key', name: 'old' } }]);
  changes.push({ rowIndex: 0, column: 'item_id', oldValue: 'old-key', newValue: 'new-key' });
  assert.equal(originalEditColumns(target, changes).length, 2);
  assert.equal(buildRowUpdates(target, result.rows, changes)[0].original.id, 'old-key');
  assert.equal(buildRowUpdates(target, result.rows, changes)[0].values.id, 'new-key');
  assert.throws(() => buildRowUpdates(target, result.rows, [{ ...changes[0], column: 'computed' }]), /not editable/);
});

test('a composite FK pick produces one row update with both components and the original row identity', () => {
  const result = data([column('id'), column('parent', { sourceName: 'parent_id' }), column('tenant', { sourceName: 'tenant_id' })], [key(['id'])], [{ id: 'child', parent: 'old-parent', tenant: 'old-tenant' }]);
  const target = assessRowEditing(result).target!;
  assert.deepEqual(buildRowUpdates(target, result.rows, [
    { rowIndex: 0, column: 'parent', oldValue: 'old-parent', newValue: 'new-parent' },
    { rowIndex: 0, column: 'tenant', oldValue: 'old-tenant', newValue: 'new-tenant' }
  ]), [{ schema: 'public', table: 'items', keyColumns: ['id'], values: { parent_id: 'new-parent', tenant_id: 'new-tenant' }, original: { id: 'child', parent_id: 'old-parent', tenant_id: 'old-tenant' } }]);
});

test('turning off original-value checks keeps every original key component, including an edited key', () => {
  const result = data(
    [column('item_id', { sourceName: 'id' }), column('tenant_id'), column('name')],
    [key(['id', 'tenant_id'])],
    [{ item_id: 'old-key', tenant_id: 'tenant', name: 'old' }]
  );
  const target = assessRowEditing(result).target!;
  const changes = [
    { rowIndex: 0, column: 'item_id', oldValue: 'old-key', newValue: 'new-key' },
    { rowIndex: 0, column: 'name', oldValue: 'old', newValue: 'new' }
  ];
  assert.deepEqual(buildRowUpdates(target, result.rows, changes, false), [{
    schema: 'public', table: 'items', keyColumns: ['id', 'tenant_id'],
    values: { id: 'new-key', name: 'new' },
    original: { id: 'old-key', tenant_id: 'tenant' },
    overwriteChangedCells: true
  }]);
  assert.throws(() => buildRowUpdates(target, result.rows, [{ ...changes[1], column: 'unknown' }], false), /not editable/);
});

test('reset restores the original typed value and keeps other staged cells', () => {
  const original = { id: 'one', name: 'old', count: 7 };
  const result = data([column('id'), column('name'), column('count', { typeName: 'int4' })], [key(['id'])], [original]);
  const edited = stageCellEdits(result, original, [], 0, { name: { value: 'new' }, count: { value: '12' } });
  const reset = stageCellEdits({ ...result, rows: [edited.row] }, original, edited.changes, 0, { count: { action: 'reset' } });
  assert.deepEqual(reset.row, { id: 'one', name: 'new', count: 7 });
  assert.deepEqual(reset.changes.map(change => change.column), ['name']);
  assert.deepEqual(original, { id: 'one', name: 'old', count: 7 });
});

test('database DEFAULT uses the source column and keeps the optimistic original value guard', () => {
  const original = { id: 'one', label: null };
  const result = data([column('id'), column('label', { sourceName: 'name' })], [key(['id'])], [original]);
  const target = assessRowEditing(result).target!;
  const staged = stageCellEdits(result, original, [], 0, { label: { action: 'default' } });
  assert.deepEqual(buildRowUpdates(target, result.rows, staged.changes), [{
    schema: 'public', table: 'items', keyColumns: ['id'],
    values: {}, defaultColumns: ['name'], original: { id: 'one', name: null }
  }]);
  assert.deepEqual(stageCellEdits(result, original, staged.changes, 0, { label: { value: null } }).changes, []);
  const literal = stageCellEdits(result, original, staged.changes, 0, { label: { value: 'DEFAULT' } });
  assert.deepEqual(buildRowUpdates(target, result.rows, literal.changes)[0].values, { name: 'DEFAULT' });
});
