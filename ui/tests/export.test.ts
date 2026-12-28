import assert from 'node:assert/strict';
import test from 'node:test';
import { copyFormats, copyScope, createExportEncoder, defaultExportScope, exportFormats, exportQueryPages, isCopyFormat, serializeRows } from '../src/lib/export.ts';
import type { ColumnMeta, QueryResult } from '../src/lib/types.ts';

function result(types: Record<string, string>, rows: Record<string, unknown>[]): QueryResult {
  const columns: ColumnMeta[] = Object.entries(types).map(([name, typeName]) => ({ name, typeName, typeOid: 0, generated: false, primaryKey: false }));
  return { columns, rows, rowCount: rows.length, durationMs: 0, autoLimited: false, hasMore: false, jsonValuesAsText: true };
}

test('quick copy ignores saved CSV preferences while export keeps CSV', () => {
  assert.deepEqual(copyFormats, ['tsv', 'json']);
  assert.equal(isCopyFormat('csv'), false);
  assert.equal(isCopyFormat(null), false);
  for (const format of copyFormats) assert.ok(isCopyFormat(format));
  assert.ok(exportFormats.includes('csv'));
});

test('the copy menu and confirmation describe loaded rows, the entire result, or just the selection', () => {
  const data = result({ id: 'int4' }, Array.from({ length: 200 }, (_, id) => ({ id })));
  data.hasMore = true;
  assert.deepEqual(copyScope(data, 0, 0), {
    label: '200 loaded rows', hint: 'more available', showQuery: true, moreAvailable: true
  });
  assert.deepEqual(copyScope(data, 12, 4), {
    label: '12 selected cells', hint: '4 rows', showQuery: true, moreAvailable: false
  });
  data.hasMore = false;
  assert.deepEqual(copyScope(data, 1, 1), {
    label: '1 selected cell', hint: '1 row', showQuery: true, moreAvailable: false
  });
  assert.deepEqual(copyScope(data, 0, 0), {
    label: 'All 200 rows', hint: '', showQuery: false, moreAvailable: false
  });
  assert.equal(copyScope(result({ id: 'int4' }, [{ id: 1 }]), 0, 0).label, '1 row');
});

test('copy query results uses all rows regardless of selection and only requests paging for partial results', () => {
  for (const selectedRows of [0, 4]) {
    assert.equal(defaultExportScope('clipboard', true, selectedRows), 'query');
    assert.equal(defaultExportScope('clipboard', false, selectedRows), 'loaded');
  }
  for (const partial of [false, true]) {
    assert.equal(defaultExportScope('file', partial, 4), 'selection');
    assert.equal(defaultExportScope('file', partial, 0), 'loaded');
  }
});

test('JSON columns export nested values with their original exact numeric literals', () => {
  const raw = '{"big":9223372036854775807,"decimal":0.123456789012345678901,"nested":[true,{"x":"a  b"}]}';
  const serialized = serializeRows(result({ payload: 'jsonb', text: 'text', amount: 'numeric' }, [{ payload: raw, text: raw, amount: '0.123456789012345678901' }]), 'json');
  assert.match(serialized, /"payload": \{"big":9223372036854775807,"decimal":0\.123456789012345678901/);
  const parsed = JSON.parse(serialized);
  assert.deepEqual(parsed[0].payload.nested, [true, { x: 'a  b' }]);
  assert.equal(parsed[0].text, raw);
  assert.equal(parsed[0].amount, '0.123456789012345678901');
});

test('JSON literal null is not a string, while text and JSON string scalars remain strings', () => {
  const serialized = serializeRows(result({ jsonNull: 'json', sqlNull: 'jsonb', jsonString: 'json', text: 'text', bool: 'jsonb' }, [
    { jsonNull: 'null', sqlNull: null, jsonString: '"null"', text: 'null', bool: 'false' }
  ]), 'json');
  // Standard row JSON represents both SQL NULL and JSON literal null as null.
  assert.deepEqual(JSON.parse(serialized), [{ jsonNull: null, sqlNull: null, jsonString: 'null', text: 'null', bool: false }]);
});

test('CSV/TSV preserve raw JSON and distinguish JSON literal null from SQL NULL', () => {
  const data = result({ payload: 'jsonb', sqlNull: 'jsonb', jsonNull: 'jsonb', text: 'text' }, [
    { payload: '{"n":9223372036854775807}', sqlNull: null, jsonNull: 'null', text: 'a\rb' }
  ]);
  assert.equal(serializeRows(data, 'csv'), 'payload,sqlNull,jsonNull,text\n"{""n"":9223372036854775807}",,null,"a\rb"');
  assert.equal(serializeRows(data, 'tsv'), 'payload\tsqlNull\tjsonNull\ttext\n"{""n"":9223372036854775807}"\t\tnull\t"a\rb"');
});

test('legacy decoded JSON and invalid raw strings remain valid exported JSON', () => {
  const data = result({ old: 'jsonb', string: 'json', escaped: 'text' }, [
    { old: { nested: [1, 2] }, string: 'plain legacy scalar', escaped: 'line\n"quoted"' },
    { old: 'null, "injected": true', string: '\n [1, 2] \n', escaped: '' }
  ]);
  assert.deepEqual(JSON.parse(serializeRows(data, 'json')), [
    { old: { nested: [1, 2] }, string: 'plain legacy scalar', escaped: 'line\n"quoted"' },
    { old: 'null, "injected": true', string: [1, 2], escaped: '' }
  ]);
  assert.equal(serializeRows(result({ value: 'json' }, []), 'json'), '[]');
});

test('legacy history JSON string scalars remain strings even when they look like raw JSON', () => {
  const data = result({ jsonNullString: 'jsonb', arrayString: 'json', numberString: 'jsonb', object: 'jsonb' }, [
    { jsonNullString: 'null', arrayString: '[1,2]', numberString: '123', object: { nested: [true] } }
  ]);
  delete data.jsonValuesAsText;
  assert.deepEqual(JSON.parse(serializeRows(data, 'json')), data.rows);
  data.jsonValuesAsText = false;
  assert.deepEqual(JSON.parse(serializeRows(data, 'json')), data.rows);
});

test('encoding batches produces one document with one header and preserves empty CSV rows', () => {
  const sample = result({ note: 'text' }, [{ note: 'first\nline' }, { note: '' }, { note: 'third' }]);
  for (const format of ['csv', 'tsv', 'json'] as const) {
    const encoder = createExportEncoder(format);
    const chunks = sample.rows.map(row => encoder.append({ ...sample, rows: [row] }));
    chunks.push(encoder.finish());
    assert.equal(chunks.join(''), serializeRows(sample, format));
  }
  assert.equal(serializeRows(sample, 'csv'), 'note\n"first\nline"\n\nthird');
});

test('paged export waits for each batch, reports offsets, and shrinks the last request to the row limit', async () => {
  const data = result({ id: 'int4' }, Array.from({ length: 12 }, (_, index) => ({ id: index })));
  const calls: string[] = [];
  const progress: Array<{ rows: number; queries: number }> = [];
  const collected = await exportQueryPages(data, { batchSize: 5, rowLimit: 7 }, new AbortController().signal,
    async (offset, batchSize) => {
      calls.push(`fetch ${offset}:${batchSize}`);
      return { ...data, autoLimited: true, hasMore: offset + batchSize < data.rows.length, rows: data.rows.slice(offset, offset + batchSize) };
    },
    async (page) => { calls.push(`write ${page.rows.length}`); },
    (step) => { if (!step.currentPage) progress.push(step); });
  assert.deepEqual(calls, ['fetch 0:5', 'write 5', 'fetch 5:2', 'write 2']);
  assert.deepEqual(progress.map(({ rows, queries }) => [rows, queries]), [[5, 1], [7, 2]]);
  assert.deepEqual(collected, { rows: 7, capped: true });
});

test('paged export stops at the end and discards a page that resolves after cancellation', async () => {
  const data = { ...result({ id: 'int4' }, [{ id: 1 }]), autoLimited: true };
  let writes = 0;
  const write = async () => { writes++; };
  const abort = new AbortController();
  const options = { batchSize: 5, rowLimit: 10 };
  assert.deepEqual(await exportQueryPages(data, options, abort.signal, async () => data, write, () => {}), { rows: 1, capped: false });
  await assert.rejects(exportQueryPages(data, options, abort.signal, async () => {
    abort.abort();
    return data;
  }, write, () => {}), { name: 'AbortError' });
  assert.equal(writes, 1);
});
