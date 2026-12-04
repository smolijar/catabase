import assert from 'node:assert/strict';
import test from 'node:test';
import { sqlSuggestions } from '../src/lib/sqlSuggestions.ts';
import type { SchemaForeignKey, SchemaItem } from '../src/lib/types.ts';

function table(schema: string, name: string, columns: string[], visibleInSearchPath: boolean, foreignKeys: SchemaForeignKey[] = []): SchemaItem {
  return {
    schema, name, kind: 'table', visibleInSearchPath, foreignKeys,
    columns: columns.map((name) => ({ name, typeName: 'text', nullable: true, generated: false, primaryKey: name === 'id' }))
  };
}

const ledger = table('ledger', 'accounts', ['id', 'ledger_only'], false);
const accounts = table('public', 'accounts', ['id', 'user_id', 'balance'], true, [{
  name: 'accounts_user_id_fkey', columns: ['user_id'],
  referencedSchema: 'public', referencedTable: 'users', referencedColumns: ['id']
}]);
const users = table('public', 'users', ['id', 'payment_account_id', 'payment_card_id'], true, [
  { name: 'payment_account_fkey', columns: ['payment_account_id'], referencedSchema: 'public', referencedTable: 'accounts', referencedColumns: ['id'] },
  { name: 'payment_card_fkey', columns: ['payment_card_id'], referencedSchema: 'public', referencedTable: 'accounts', referencedColumns: ['id'] }
]);
const other = table('public', 'jobs', ['from_email', 'free_credit', 'job_id'], true);
const catalog = [ledger, accounts, users, other];

function complete(source: string, items = catalog) {
  const offset = source.indexOf('|');
  assert.notEqual(offset, -1);
  return sqlSuggestions(source.replace('|', ''), offset, items).sort((a, b) => a.sortText.localeCompare(b.sortText));
}

test('FROM lists tables from the catalog and prioritizes names visible without a schema', () => {
  const choices = complete('select * from |');
  assert.equal(choices[0].label, 'accounts');
  assert.equal(choices[0].documentation, 'public.accounts');
  assert.deepEqual(choices.filter((choice) => choice.label === 'accounts').map((choice) => choice.insertText), ['accounts']);
  assert.ok(choices.some((choice) => choice.label === 'ledger.accounts'));
  assert.ok(choices.every((choice) => choice.kind === 'relation' || choice.kind === 'schema'));
  assert.deepEqual(complete('select * from ledger.|').map((choice) => choice.insertText), ['accounts']);
  assert.ok(complete('select * from accounts a\njoin |').some((choice) => choice.insertText === 'users'));
});

test('a partial FROM after a wildcard takes priority over similarly named catalog columns', () => {
  for (const sql of ['select * fr|', 'select a.* FR|', 'select distinct * |']) {
    assert.deepEqual(complete(sql).map((choice) => choice.insertText), ['from'], sql);
  }
  assert.ok(complete('select balance * fr| from accounts').some((choice) => choice.kind === 'column'));
});

test('an empty projection suggests columns from the FROM relation, ahead of the table name', () => {
  const choices = complete('select | from accounts');
  assert.deepEqual(choices.slice(0, 3).map((choice) => choice.insertText), ['balance', 'id', 'user_id']);
  assert.ok(choices.filter((choice) => choice.kind === 'column').every((choice) => choice.detail.startsWith('public.accounts ')));
});

test('a SELECT qualifier resolves its alias from the FROM clause after the cursor', () => {
  const choices = complete('select a.| from accounts a');
  assert.deepEqual(choices.map((choice) => choice.insertText), ['balance', 'id', 'user_id']);
  assert.ok(choices.every((choice) => choice.kind === 'column'));
});

test('LEFT, LEFT OUTER and INNER use JOIN to finish the clause', () => {
  for (const modifier of ['left ', 'left outer ', 'inner ']) {
    assert.deepEqual(complete(`select * from accounts a\n${modifier}j|`).map((choice) => choice.insertText), ['join']);
  }
});

test('a join suggests the existing source’s FK to the new table first and keeps other real links', () => {
  const source = 'select * from accounts a\nleft join users u |';
  const choices = complete(source);
  assert.deepEqual(choices.map((choice) => choice.insertText), [
    'on a.user_id = u.id', 'on u.payment_account_id = a.id', 'on u.payment_card_id = a.id'
  ]);
  const first = choices[0];
  assert.deepEqual(first.replacement, { start: source.indexOf('|'), end: source.indexOf('|') });
  assert.match(first.documentation ?? '', /accounts_user_id_fkey/);
  assert.equal(complete('select * from accounts a join public.users u o|')[0].insertText, 'on a.user_id = u.id');
});

test('ORDER BY after a dot offers only columns of the resolved alias', () => {
  assert.deepEqual(complete('select * from accounts a\norder by a.|').map((choice) => choice.insertText), ['balance', 'id', 'user_id']);
});

test('schema resolution respects a different search path and explicit qualification', () => {
  const ledgerFirst = [{ ...ledger, visibleInSearchPath: true }, { ...accounts, visibleInSearchPath: false }, users];
  assert.deepEqual(complete('select a.| from accounts a', ledgerFirst).map((choice) => choice.insertText), ['id', 'ledger_only']);
  assert.deepEqual(complete('select a.| from public.accounts a', ledgerFirst).map((choice) => choice.insertText), ['balance', 'id', 'user_id']);
  assert.ok(!complete('select * from accounts a join users u |', ledgerFirst).some((choice) => choice.kind === 'join'));
  assert.ok(!complete('select * from |', [ledger]).some((choice) => choice.insertText === 'accounts'));
});
