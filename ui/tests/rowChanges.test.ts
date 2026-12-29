import assert from 'node:assert/strict';
import test from 'node:test';
import { assessRowEditing } from '../src/lib/rowEditing.ts';
import { appliedRows, insertionTarget, newRowCells, planChanges, stageGridEdits, stageRowCommand, summarizeChanges } from '../src/lib/rowChanges.ts';
import { appliedGridChanges, createResultTab, discardResultEdits, finishGridTransaction } from '../src/lib/workspace.ts';
import type { ColumnMeta, QueryResult, SchemaItem } from '../src/lib/types.ts';
import type { StagedChange } from '../src/lib/workspace.ts';

const table = { schema: 'store', name: 'orders', kind: 'table', tableOid: 42 };
const column = (name: string, columnId: number, extra: Partial<ColumnMeta> = {}): ColumnMeta => ({
  name, columnId, sourceName: name, tableSchema: table.schema, tableName: table.name, tableOid: table.tableOid,
  typeName: 'text', typeOid: 25, generated: false, primaryKey: false, nullable: false, ...extra
});
function fixture(id: Partial<ColumnMeta> = { identity: true }) {
  const columns = [
    column('id', 1, { name: 'order_id', primaryKey: true, ...id }),
    column('customer', 2, { name: 'who' }),
    column('state', 3, { hasDefault: true }),
    column('amount', 4, { generated: true }),
    column('code', 5, { identity: true })
  ];
  const schema: SchemaItem = { ...table, columns: [...columns, column('hidden', 6)].map(c => ({ ...c, name: c.sourceName!, nullable: false })) };
  const rows = ['one', 'two', 'three'].map((order_id, i) => ({ order_id, who: 'A' + i, state: 'paid', amount: '99', code: 'X' + i }));
  const result: QueryResult = { columns, rows, rowCount: rows.length, durationMs: 1, autoLimited: false, hasMore: false,
    rowKeys: [{ schema: table.schema, table: table.name, columns: ['id'], primaryKey: true, nullsNotDistinct: false }] };
  const insert = insertionTarget(result, [schema], rows)!;
  const target = assessRowEditing(result).target!;
  return { schema, rows, result, insert, target };
}

test('clone uses source names and server-side values for omitted columns, with defaults, overrides and reset', () => {
  const { rows, result, insert, target } = fixture();
  assert.deepEqual(target.editableColumns.map(c => c.name), ['who', 'state']);
  const staged = stageRowCommand('clone', 1, result, rows, [], insert, target);
  assert.deepEqual(staged.rows[3], { order_id: null, who: 'A1', state: 'paid', code: null, amount: null });
  const edited = stageGridEdits({ ...result, rows: staged.rows }, rows, staged.changes, 3,
    { who: { value: "O'Brien" }, state: { action: 'default' } }, insert)!;
  const { updates } = planChanges(result.columns, rows, edited.changes, target, insert, true);
  assert.deepEqual(updates[0], {
    schema: 'store', table: 'orders', keyColumns: ['id'], original: { id: 'two', customer: 'A1', state: 'paid' },
    overwriteChangedCells: false, values: { customer: "O'Brien" },
    action: { kind: 'clone', copy: ['hidden'], returning: ['id', 'customer', 'state', 'amount', 'code'] }
  });
  const reset = stageGridEdits({ ...result, rows: staged.rows }, rows, edited.changes, 3, { state: { action: 'reset' } }, insert)!;
  assert.equal(reset.row.state, 'paid');
  assert.deepEqual(planChanges(result.columns, rows, reset.changes, target, insert, false).updates[0].original, { id: 'two' });
  assert.equal(rows[1].who, 'A1');
});

test('manual primary keys must be filled, while keys with a default are left to PostgreSQL', () => {
  const { rows, result, insert, target } = fixture({ identity: false });
  const staged = stageRowCommand('clone', 0, result, rows, [], insert, target);
  assert.equal(staged.rows[3].order_id, null);
  assert.throws(() => planChanges(result.columns, rows, staged.changes, target, insert, true), /Row 4.*order_id/);
  const unchanged = stageGridEdits(result, rows, staged.changes, 3, { order_id: { value: 'one' } }, insert)!;
  assert.throws(() => planChanges(result.columns, rows, unchanged.changes, target, insert, true), /new key/);
  const edit = stageGridEdits(result, rows, staged.changes, 3, { order_id: { value: 'new-id' } }, insert)!;
  assert.deepEqual(planChanges(result.columns, rows, edit.changes, target, insert, true).updates[0].values, { id: 'new-id' });
  const defaults = fixture({ hasDefault: true });
  assert.ok(!defaults.insert.copy.has('id'));
  assert.doesNotThrow(() => planChanges(defaults.result.columns, defaults.rows, staged.changes, defaults.target, defaults.insert, true));
});

test('an empty result without a key accepts Add, differentiates NULL from DEFAULT and rejects missing required values', () => {
  const { schema, result } = fixture();
  const empty = { ...result, rows: [], rowCount: 0, rowKeys: [] };
  schema.columns.at(-1)!.nullable = true;
  const insert = insertionTarget(empty, [schema], [])!;
  assert.equal(assessRowEditing(empty).target, null);
  const added = stageRowCommand('insert', -1, empty, [], [], insert, null);
  assert.throws(() => planChanges(empty.columns, [], added.changes, null, insert, true), /needs a value for who/);
  assert.deepEqual(newRowCells([{ kind: 'insert', rowIndex: 0, edits: {} }], empty.columns, insert).filter(c => c.required).map(c => c.column), ['who']);
  const withValue = stageGridEdits(empty, [], added.changes, 0, { who: { value: 'Tina' }, state: { action: 'default' } }, insert)!;
  const plan = planChanges(empty.columns, [], withValue.changes, null, insert, true);
  assert.deepEqual(plan.updates[0].values, { customer: 'Tina' });
  assert.deepEqual(plan.updates[0].keyColumns, []);
  const withNull = stageGridEdits(empty, [], withValue.changes, 0, { who: { value: null } }, insert)!;
  assert.throws(() => planChanges(empty.columns, [], withNull.changes, null, insert, true), /needs a value/);
  for (const command of ['delete', 'clone'] as const) {
    assert.throws(() => stageRowCommand(command, 0, empty, [], [], insert, null), /complete primary or unique key/);
  }
});

test('mixed changes map RETURNING to the right aliases before deleted rows move, or discard together', () => {
  const { result, schema, target, rows } = fixture();
  schema.columns.at(-1)!.nullable = true;
  const insert = insertionTarget(result, [schema], rows)!;
  const pending: StagedChange[] = [
    { kind: 'delete', rowIndex: 1 },
    { rowIndex: 2, column: 'state', oldValue: 'paid', newValue: 'paid', useDefault: true },
    { kind: 'clone', sourceIndex: 2, rowIndex: 3, edits: {} },
    { kind: 'insert', rowIndex: 4, edits: { who: { value: 'New' } } }
  ];
  const data = { ...result, rows: [...rows, {}, {}] };
  const { updates, rowIndices } = planChanges(result.columns, rows, pending, target, insert, true);
  assert.equal(summarizeChanges(updates), '1 insert · 1 clone · 1 update · 1 delete');
  assert.deepEqual(rowIndices, [3, 4, 2, 1]);
  assert.deepEqual(updates[3].original, { id: 'two', customer: 'A1', state: 'paid' });
  const clone = { id: 'four', customer: 'A2', amount: 200, state: 'paid', code: 'X3' };
  const added = { ...clone, id: 'five', customer: 'New' };
  assert.equal(appliedRows(data, updates, rowIndices, [clone, null]), null);
  const saved = appliedRows(data, updates, rowIndices, [clone, added, { state: 'pending' }, null])!;
  assert.deepEqual(saved.map(r => [r.order_id, r.who, r.state]), [
    ['one', 'A0', 'paid'], ['three', 'A2', 'pending'], ['four', 'A2', 'paid'], ['five', 'New', 'paid']
  ]);
  assert.equal(saved[2].amount, 200);
  assert.equal(rows[2].state, 'paid');
  const tab = createResultTab('result', { connectionId: 'local', connectionName: 'Local', executedAt: '', snapshot: false, execution: { sql: 'SELECT 1' } }, result);
  const discarded = discardResultEdits({ ...tab, data, pendingChanges: pending, editMode: true });
  assert.deepEqual(discarded, tab);
});

test('undo removes just the staged row, reindexes later drafts, and deletion locks cell edits', () => {
  const { result, target, rows, insert } = fixture();
  const first = stageRowCommand('insert', -1, result, rows, [], insert, target);
  const next = stageRowCommand('clone', 2, { ...result, rows: first.rows }, rows, first.changes, insert, target);
  const undo = stageRowCommand('undo', 3, { ...result, rows: next.rows }, rows, next.changes, insert, target);
  assert.deepEqual(undo.changes, [{ kind: 'clone', rowIndex: 3, sourceIndex: 2, edits: {} }]);
  assert.equal(undo.rows[3].who, 'A2');
  const changed = { ...result, rows: undo.rows };
  const removed = stageRowCommand('delete', 1, changed, rows, undo.changes, insert, target);
  assert.equal(stageGridEdits(changed, rows, removed.changes, 1, { who: { value: 'x' } }, insert), null);
  assert.deepEqual(stageRowCommand('undo', 1, changed, rows, removed.changes, insert, target), undo);
});

test('inserts require a matching source table, unambiguous projections and known metadata', () => {
  const { result, schema, rows, target, insert } = fixture();
  assert.equal(insertionTarget(result, [], rows), null);
  assert.equal(insertionTarget(result, [{ ...schema, kind: 'view' }], rows), null);
  assert.equal(insertionTarget(result, [{ ...schema, tableOid: 52 }], rows), null);
  assert.equal(insertionTarget({ ...result, columns: [...result.columns, result.columns[0]] }, [schema], rows), null);
  assert.equal(insertionTarget({ ...result, columns: [...result.columns, column('expr', 0, { sourceName: null })] }, [schema], rows), null);
  const newRow = stageRowCommand('insert', -1, result, rows, [], insert, target);
  assert.throws(() => planChanges(result.columns, rows, newRow.changes, target, insert, true), /Include these columns/);
});

test('cloning takes staged cell values, deleting supersedes edits, and undo restores those edits', () => {
  const { result, rows, insert, target } = fixture();
  const staged = stageGridEdits(result, rows, [], 0, { who: { value: 'New name' }, state: { action: 'default' } }, insert)!;
  const edited = { ...result, rows: [staged.row, ...rows.slice(1)] };
  const cloned = stageRowCommand('clone', 0, edited, rows, staged.changes, insert, target);
  assert.equal(cloned.rows[3].who, 'New name');
  const clone = planChanges(result.columns, rows, cloned.changes, target, insert, true).updates[0];
  assert.deepEqual(clone.values, { customer: 'New name' });
  assert.deepEqual(clone.action?.copy, ['hidden']);
  assert.equal(clone.original.customer, 'A0');
  const removed = stageRowCommand('delete', 0, edited, rows, staged.changes, insert, target);
  assert.equal(removed.rows[0].who, 'A0');
  assert.equal(removed.changes.length, 1);
  assert.deepEqual(stageRowCommand('undo', 0, { ...result, rows: removed.rows }, rows, removed.changes, insert, target),
    { rows: edited.rows, changes: staged.changes });
});

test('a composite key clone requires at least one new key component', () => {
  const { schema, rows, result } = fixture({ identity: false });
  result.columns[1].primaryKey = true;
  schema.columns[1].primaryKey = true;
  result.rowKeys![0].columns = ['id', 'customer'];
  const insert = insertionTarget(result, [schema], rows)!;
  const target = assessRowEditing(result).target!;
  const staged = stageRowCommand('clone', 0, result, rows, [], insert, target);
  assert.throws(() => planChanges(result.columns, rows, staged.changes, target, insert, true), /new key/);
  const edit = stageGridEdits(result, rows, staged.changes, 3, { who: { value: 'new' } }, insert)!;
  const plan = planChanges(result.columns, rows, edit.changes, target, insert, true);
  assert.deepEqual(plan.updates[0].values, { customer: 'new' });
  assert.deepEqual(plan.updates[0].action?.copy, ['id', 'state', 'hidden']);
  assert.deepEqual(plan.updates[0].keyColumns, ['id', 'customer']);
});

test('rollback restores the pre-Apply grid across multiple batches and never discards later drafts', () => {
  const { result, rows } = fixture();
  const tab = createResultTab('result', { connectionId: 'local', connectionName: 'Local', executedAt: '', snapshot: false, execution: { sql: 'SELECT 1' } }, result);
  tab.totalRows = 100n;
  const feedback = { outcome: 'pending', transactionId: 'tx', rowVerb: 'deleted', affectedRows: 1 } as const;
  const once = { ...tab, ...appliedGridChanges(tab, rows.slice(1), feedback, true) };
  const twice = { ...once, ...appliedGridChanges(once, rows.slice(2), feedback, true) };
  assert.equal(twice.totalRows, undefined);
  const rollback = { id: 'tx', outcome: 'rolledBack' } as const;
  assert.equal(finishGridTransaction(twice, { ...rollback, id: 'unrelated' }), twice);
  const restored = finishGridTransaction(twice, rollback);
  assert.equal(restored.data?.rows, rows);
  assert.equal(restored.originalRows, rows);
  assert.equal(restored.totalRows, 100n);
  assert.equal(restored.data?.rowCount, 3);
  const committed = finishGridTransaction(twice, { id: 'tx', outcome: 'committed' });
  assert.equal(committed.data?.rows.length, 1);
  assert.equal(committed.beforeApply, undefined);
  const later = finishGridTransaction({ ...twice, editMode: true, pendingChanges: [{ kind: 'delete', rowIndex: 0 }] }, rollback);
  assert.equal(later.pendingChanges.length, 1);
  assert.ok(later.beforeApply?.rolledBack);
  assert.equal(discardResultEdits(later).data?.rows, rows);
});
