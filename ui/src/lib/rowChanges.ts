import type { ApplyUpdatesResult, ColumnMeta, QueryResult, RowUpdate, SchemaItem } from './types';
import { sameCellValue } from './resultsGrid.ts';
import type { CellEdit, NewRow, PendingChange, RowDraft, StagedChange } from './workspace';
import { buildRowUpdates, stageCellEdits, supportedColumn, type EditTarget } from './rowEditing.ts';

type Row = Record<string, unknown>;
export type RowCommand = 'insert' | 'clone' | 'delete' | 'undo';
export const isCellChange = (change: StagedChange): change is PendingChange => 'column' in change;
export const isRowDraft = (change: StagedChange): change is RowDraft => 'kind' in change;

export interface InsertTarget {
  schema: string;
  table: string;
  columns: ColumnMeta[];
  editable: ColumnMeta[];
  copy: Set<string>;
}

// Match the projection against the catalog. Keep aliases in the grid, but use
// source names (including unprojected columns) for INSERT ... SELECT.
export function insertionTarget(result: QueryResult | null, schemaItems: SchemaItem[], originalRows: Row[]): InsertTarget | null {
  const first = result?.columns[0];
  if (!result || !first?.tableOid) return null;
  const item = schemaItems.find(item => item.schema === first.tableSchema && item.name === first.tableName && item.tableOid === first.tableOid);
  if (!item || !['table', 'partitioned table'].includes(item.kind)) return null;
  const projected = new Map(result.columns.map(c => [c.sourceName, c]));
  if (projected.size !== result.columns.length || new Set(result.columns.map(c => c.name)).size !== projected.size) return null;
  const columns: ColumnMeta[] = [];
  const copy = new Set<string>();
  const singlePk = item.columns.filter(c => c.primaryKey).length === 1;
  for (const source of item.columns) {
    if (!source.typeOid || !source.columnId) return null;
    const column = projected.get(source.name);
    if (column && (column.tableSchema !== item.schema || column.tableName !== item.name
      || column.tableOid !== item.tableOid || column.columnId !== source.columnId || column.typeOid !== source.typeOid
      || column.primaryKey !== source.primaryKey || column.generated !== source.generated || !!column.identity !== !!source.identity || !!column.hasDefault !== !!source.hasDefault)) return null;
    columns.push(column ?? { ...source, typeOid: source.typeOid, sourceName: source.name, tableOid: item.tableOid, tableSchema: item.schema, tableName: item.name });
    projected.delete(source.name);
    if (!source.generated && !source.identity && !(source.primaryKey && (singlePk || source.hasDefault))) copy.add(source.name);
  }
  if (projected.size) return null;
  const editable = result.columns.filter(c => !c.generated && !c.identity && supportedColumn(c, originalRows));
  return { schema: item.schema, table: item.name, columns, editable, copy };
}

export function newRowValues(draft: NewRow, columns: ColumnMeta[], target: InsertTarget, originalRows: Row[]): Row {
  return Object.fromEntries(columns.map(column => {
    const edit = Object.hasOwn(draft.edits, column.name) ? draft.edits[column.name] : undefined;
    const value = edit && 'value' in edit ? edit.value
      : !edit && draft.kind === 'clone' && target.copy.has(column.sourceName!) ? originalRows[draft.sourceIndex][column.name] : null;
    return [column.name, value];
  }));
}

export function newRowCells(drafts: RowDraft[], columns: ColumnMeta[], target: InsertTarget | null) {
  if (!target) return [];
  return drafts.flatMap(draft => draft.kind === 'delete' ? [] : columns.flatMap(column => {
    const edit = Object.hasOwn(draft.edits, column.name) ? draft.edits[column.name] : undefined;
    if (!edit && draft.kind === 'clone' && target.copy.has(column.sourceName!)) return [];
    const useDefault = !edit || 'action' in edit;
    return [{ rowIndex: draft.rowIndex, column: column.name, useDefault, implicit: !edit, required: useDefault && requiresValue(column) }];
  }));
}

function requiresValue(column: ColumnMeta) {
  return column.nullable === false && !column.hasDefault && !column.generated && !column.identity;
}

export function stageRowCommand(
  command: RowCommand, rowIndex: number, result: QueryResult, originalRows: Row[], pending: StagedChange[],
  insert: InsertTarget | null, target: EditTarget | null
) {
  const rows = result.rows.slice();
  const staged = pending.filter(isRowDraft).find(change => change.rowIndex === rowIndex);
  if (command === 'undo') {
    if (!staged) throw new Error('No row change to undo.');
    const kept = pending.filter(change => change !== staged);
    if (staged.kind === 'delete') {
      const previous = staged.replaced ?? [];
      rows[rowIndex] = { ...originalRows[rowIndex], ...Object.fromEntries(previous.map(c => [c.column, c.newValue])) };
      return { rows, changes: [...kept, ...previous] };
    }
    rows.splice(rowIndex, 1);
    const changes = kept.map(change => change.rowIndex > rowIndex ? { ...change, rowIndex: change.rowIndex - 1 } : change);
    return { rows, changes };
  }
  if (command !== 'insert' && (!target || !originalRows[rowIndex] || staged)) {
    throw new Error('Select a row with a complete primary or unique key.');
  }
  const cells = pending.filter(isCellChange).filter(change => change.rowIndex === rowIndex);
  if (command === 'delete') {
    // Deletion replaces updates to the same row. Keep those drafts for Undo.
    const deletion: RowDraft = { kind: 'delete', rowIndex, replaced: cells };
    rows[rowIndex] = originalRows[rowIndex];
    return { rows, changes: [...pending.filter(change => change.rowIndex !== rowIndex), deletion] };
  }
  if (!insert) throw new Error('Select source columns from one table and refresh the schema.');
  const edits = new Map<string, CellEdit>();
  if (command === 'clone') {
    // Capture any staged source edits, without inheriting the source key.
    for (const cell of cells) {
      const field = insert.editable.find(c => c.name === cell.column);
      if (!field?.sourceName || !insert.copy.has(field.sourceName)) continue;
      edits.set(cell.column, cell.useDefault ? { action: 'default' } : { value: cell.newValue });
    }
  }
  const draft: NewRow = command === 'clone'
    ? { kind: 'clone', sourceIndex: rowIndex, rowIndex: rows.length, edits: Object.fromEntries(edits) }
    : { kind: 'insert', rowIndex: rows.length, edits: {} };
  rows.push(newRowValues(draft, result.columns, insert, originalRows));
  return { rows, changes: [...pending, draft] };
}

export function stageGridEdits(result: QueryResult, originalRows: Row[], pending: StagedChange[], rowIndex: number,
  edits: Record<string, CellEdit>, insert: InsertTarget | null) {
  const drafts = pending.filter(isRowDraft);
  const draft = drafts.find(change => change.rowIndex === rowIndex);
  if (!draft) {
    const { row, changes } = stageCellEdits(result, originalRows[rowIndex], pending.filter(isCellChange), rowIndex, edits);
    return { row, changes: [...changes, ...drafts] };
  }
  if (draft.kind === 'delete' || !insert) return null;
  const next = { ...draft, edits: { ...draft.edits, ...edits } };
  for (const [name, edit] of Object.entries(edits)) {
    if ('action' in edit && edit.action === 'reset') delete next.edits[name];
  }
  return { row: newRowValues(next, result.columns, insert, originalRows), changes: pending.map(change => change === draft ? next : change) };
}

function matchRow(target: EditTarget, row: Row, guard: boolean) {
  const columns = guard ? [...target.keyColumns, ...target.editableColumns] : target.keyColumns;
  return {
    keyColumns: target.key.columns,
    original: Object.fromEntries(columns.map(c => [c.sourceName!, row[c.name]])),
    overwriteChangedCells: !guard
  };
}

export function planChanges(columns: ColumnMeta[], originalRows: Row[], pending: StagedChange[], target: EditTarget | null,
  insert: InsertTarget | null, guard: boolean) {
  const cells = pending.filter(isCellChange);
  const drafts = pending.filter(isRowDraft);
  if (!target && (cells.length || drafts.some(d => d.kind !== 'insert'))) throw new Error('A complete row key is required.');
  const updates: RowUpdate[] = [];
  const rowIndices: number[] = [];
  // Read every clone source before any of the original rows can change.
  for (const draft of drafts) {
    if (draft.kind === 'delete') continue;
    if (!insert) throw new Error('Refresh the schema and run this query again before inserting.');
    const values = new Map<string, unknown>();
    const copy = new Set(draft.kind === 'clone' ? insert.copy : []);
    for (const [name, edit] of Object.entries(draft.edits)) {
      const col = insert.editable.find(c => c.name === name);
      if (!col) throw new Error(`Column ${name} cannot be inserted.`);
      copy.delete(col.sourceName!);
      if ('value' in edit) values.set(col.sourceName!, edit.value);
    }
    const missing = insert.columns.filter(c => requiresValue(c) && !copy.has(c.sourceName!) && values.get(c.sourceName!) == null);
    if (missing.length) {
      const hidden = missing.some(c => !columns.includes(c));
      throw new Error(`Row ${draft.rowIndex + 1} needs a value for ${missing.map(c => c.name).join(', ')}.${hidden ? ' Include these columns in the query.' : ''}`);
    }
    if (draft.kind === 'clone' && target) {
      const source = originalRows[draft.sourceIndex];
      const sameKey = target.keyColumns.every(column => {
        const name = column.sourceName!;
        return copy.has(name) || (values.has(name) && sameCellValue(source[column.name], values.get(name), column, true, true));
      });
      if (sameKey) throw new Error(`Row ${draft.rowIndex + 1} needs a new key. Change at least one of ${target.keyColumns.map(c => c.name).join(', ')}.`);
    }
    const returning = columns.map(c => c.sourceName!);
    updates.push({
      schema: insert.schema, table: insert.table, values: Object.fromEntries(values),
      ...(draft.kind === 'insert'
        ? { action: { kind: 'insert' as const, returning }, original: {}, keyColumns: [] }
        : { action: { kind: 'clone' as const, copy: [...copy], returning }, ...matchRow(target!, originalRows[draft.sourceIndex], guard) })
    });
    rowIndices.push(draft.rowIndex);
  }
  if (target) {
    updates.push(...buildRowUpdates(target, originalRows, cells, guard));
    rowIndices.push(...new Set(cells.map(c => c.rowIndex)));
    for (const draft of drafts) {
      if (draft.kind !== 'delete') continue;
      updates.push({ schema: target.schema, table: target.table, action: { kind: 'delete' }, values: {},
        ...matchRow(target, originalRows[draft.rowIndex], guard) });
      rowIndices.push(draft.rowIndex);
    }
  }
  return { updates, rowIndices };
}

export function appliedRows(result: QueryResult, updates: RowUpdate[], rowIndices: number[], returned: ApplyUpdatesResult['defaultValues']) {
  const rows = result.rows.slice();
  const deleted = new Set<number>();
  for (const [i, update] of updates.entries()) {
    const index = rowIndices[i];
    if (update.action?.kind === 'delete') {
      deleted.add(index);
      continue;
    }
    const names = update.action?.returning ?? update.defaultColumns;
    if (!names?.length) continue;
    const values = returned?.[i];
    if (!values || names.some(name => !Object.hasOwn(values, name))) return null;
    rows[index] = { ...rows[index] };
    for (const column of result.columns) {
      if (column.sourceName && names.includes(column.sourceName)) rows[index][column.name] = values[column.sourceName];
    }
  }
  return rows.filter((_, index) => !deleted.has(index));
}

export function summarizeChanges(updates: RowUpdate[]) {
  return ['insert', 'clone', 'update', 'delete'].flatMap(kind => {
    const count = updates.filter(u => (u.action?.kind ?? 'update') === kind).length;
    return count ? [`${count} ${kind}${count === 1 ? '' : 's'}`] : [];
  }).join(' · ');
}
