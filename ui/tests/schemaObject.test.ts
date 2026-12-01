import assert from 'node:assert/strict';
import { after, before, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import type { ViteDevServer } from 'vite';
import type { SchemaItem } from '../src/lib/types.ts';

let server: ViteDevServer;
let renderObject: (item: SchemaItem) => string;
const table: SchemaItem = {
  schema: 'public', name: 'packet_orders', kind: 'table',
  columns: ['tenant_id', 'customer_id', 'label'].map(name => ({
    name, typeName: 'bigint', primaryKey: name === 'tenant_id', nullable: false, generated: false,
  })),
};

before(async () => {
  server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { middlewareMode: true, watch: null, hmr: false, ws: false }, appType: 'custom' });
  const { default: SchemaObject } = await server.ssrLoadModule('/src/components/SchemaObject.svelte');
  const { render } = await server.ssrLoadModule('svelte/server');
  renderObject = item => render(SchemaObject, { props: { item, onQuery() {}, onOpenDdl() {} } }).body;
});

after(async () => { await server?.close(); });

test('marks each component of a composite foreign key and keeps the declared order', () => {
  const html = renderObject({ ...table, foreignKeys: [{
    name: 'packet_orders_customer_fk', columns: ['customer_id', 'tenant_id'],
    referencedSchema: 'Billing Core', referencedTable: 'customers', referencedColumns: ['id', 'tenant_id'],
  }] });
  assert.equal((html.match(/>FK<\/abbr>/g) ?? []).length, 2);
  assert.match(html, />PK<\/abbr>/);
  assert.match(html, /customer_id, tenant_id → "Billing Core"\.customers\(id, tenant_id\)/);
});

test('shows index definitions as text and omits empty metadata groups', () => {
  const html = renderObject({ ...table, indexes: [{
    name: 'label_idx', primaryKey: false, unique: true, valid: false,
    definition: "CREATE UNIQUE INDEX label_idx ON public.packet_orders (lower(label)) WHERE label <> '<unsafe>'",
  }] });
  assert.match(html, />Indexes<\/span>/);
  assert.match(html, />Unique<\/span>/);
  assert.match(html, />Invalid<\/span>/);
  assert.match(html, /lower\(label\).*WHERE label.*&lt;unsafe>/);
  assert.doesNotMatch(html, /<unsafe>/);
  assert.doesNotMatch(html, />IDX<\/abbr>/);
  assert.doesNotMatch(renderObject(table), />Indexes<|>Foreign keys<|>Constraints</);
});

test('labels composite constraints and differentiates index keys from included columns', () => {
  const html = renderObject({
    ...table,
    constraints: [
      { name: 'order_customer_key', kind: 'unique', columns: ['customer_id', 'tenant_id'], definition: 'UNIQUE (customer_id, tenant_id) INCLUDE (label)' },
      { name: 'order_customer_check', kind: 'check', columns: ['customer_id', 'tenant_id'], definition: 'CHECK (customer_id > tenant_id)' },
    ],
    indexes: [
      {
        name: 'order_customer_key', primaryKey: false, unique: true, valid: true,
        keyColumns: ['customer_id', 'tenant_id'], includedColumns: ['label'],
        definition: 'CREATE UNIQUE INDEX order_customer_key ON public.packet_orders (customer_id, tenant_id) INCLUDE (label)',
      },
      {
        name: 'label_unique_idx', primaryKey: false, unique: true, valid: true, keyColumns: ['label'],
        definition: 'CREATE UNIQUE INDEX label_unique_idx ON public.packet_orders (label)',
      },
    ],
  });
  const rows = html.match(/<div class="column-row\b[^>]*>[\s\S]*?<\/div>/g) ?? [];
  assert.equal(rows.length, 3);
  for (const row of rows.slice(0, 2)) {
    assert.match(row, />UQ<\/abbr>/);
    assert.match(row, />CHECK<\/abbr>/);
    assert.match(row, />IDX<\/abbr>/);
    assert.match(row, /order_customer_key · Index key/);
  }
  assert.match(rows[2], />IDX<\/abbr>/);
  assert.match(rows[2], /order_customer_key · Included column/);
  assert.match(rows[2], /label_unique_idx · Index key/);
  assert.match(rows[2], />UQ<\/abbr>/);
  assert.match(rows[2], /Unique index · label_unique_idx/);
  assert.doesNotMatch(rows[2], /Unique constraint · order_customer_key|>CHECK<\/abbr>/);
  assert.match(html, />Constraints<\/span>/);
});

test('marks a partial unique index on its key columns with the predicate in the tooltip', () => {
  const partialIndex = {
    name: 'idx_label_unique', primaryKey: false, unique: true, valid: true, partial: true,
    keyColumns: ['label'], includedColumns: ['customer_id'],
    definition: 'CREATE UNIQUE INDEX idx_label_unique ON public.packet_orders (label) INCLUDE (customer_id) WHERE (tenant_id <> 3)',
  };
  const invalidIndex = {
    name: 'idx_customer_invalid', primaryKey: false, unique: true, valid: false, keyColumns: ['customer_id'],
    definition: 'CREATE UNIQUE INDEX idx_customer_invalid ON public.packet_orders (customer_id)',
  };
  const html = renderObject({ ...table, indexes: [partialIndex, invalidIndex] });
  const rows = html.match(/<div class="column-row\b[^>]*>[\s\S]*?<\/div>/g) ?? [];
  assert.equal(rows.length, 3);
  assert.doesNotMatch(rows[0], />IDX<\/abbr>|>UQ\*?<\/abbr>/);
  assert.match(rows[1], />IDX<\/abbr>/);
  assert.doesNotMatch(rows[1], />UQ\*?<\/abbr>/);
  assert.match(rows[2], />UQ\*<\/abbr>/);
  assert.match(rows[2], /Partial unique index · idx_label_unique[\s\S]*WHERE \(tenant_id &lt;> 3\)/);
});
