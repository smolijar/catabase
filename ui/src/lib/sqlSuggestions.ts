import { sqlCompletionContext, sqlIdentifier, sqlJoinSuggestions } from './sqlCompletion.ts';
import type { SchemaItem } from './types';

export interface SqlSuggestion {
  kind: 'snippet' | 'keyword' | 'schema' | 'relation' | 'column' | 'join';
  label: string;
  insertText: string;
  detail: string;
  sortText: string;
  documentation?: string;
  replacement?: { start: number; end: number };
}

const KEYWORDS = [
  'SELECT', 'FROM', 'WHERE', 'JOIN', 'LEFT JOIN', 'RIGHT JOIN', 'FULL JOIN', 'INNER JOIN', 'ON',
  'GROUP BY', 'ORDER BY', 'HAVING', 'LIMIT', 'OFFSET', 'INSERT INTO', 'VALUES', 'UPDATE', 'SET',
  'DELETE FROM', 'CREATE TABLE', 'ALTER TABLE', 'DROP TABLE', 'WITH', 'AS', 'RETURNING', 'DISTINCT',
  'UNION', 'CASE', 'WHEN', 'THEN', 'ELSE', 'END', 'AND', 'OR', 'NOT', 'NULL', 'IS NULL',
  'IS NOT NULL', 'LIKE', 'ILIKE', 'IN', 'BETWEEN', 'EXISTS', 'TRUE', 'FALSE'
];

const SNIPPETS = [
  { label: 'select statement', insertText: 'select ${1:*}\nfrom ${2:table}\nlimit ${3:100};' },
  { label: 'insert row', insertText: 'insert into ${1:table} (${2:columns})\nvalues (${3:values});' },
  { label: 'update rows', insertText: 'update ${1:table}\nset ${2:column} = ${3:value}\nwhere ${4:condition};' },
  { label: 'delete rows', insertText: 'delete from ${1:table}\nwhere ${2:condition};' },
  { label: 'cte query', insertText: 'with ${1:name} as (\n  ${2:select * from table}\n)\nselect *\nfrom ${1:name};' }
];

function keywordSuggestion(keyword: string): SqlSuggestion {
  return { kind: 'keyword', label: keyword, insertText: keyword.toLowerCase(), detail: 'SQL keyword', sortText: `1_${keyword}` };
}

function syntaxSuggestions(): SqlSuggestion[] {
  return [
    ...SNIPPETS.map((snippet, index): SqlSuggestion => ({
      ...snippet, kind: 'snippet', detail: 'SQL snippet', sortText: `0_${index}`
    })),
    ...KEYWORDS.map(keywordSuggestion)
  ];
}

function tableSuggestions(items: SchemaItem[], qualified: boolean): SqlSuggestion[] {
  return items.map((item) => {
    const label = qualified ? `${item.schema}.${item.name}` : item.name;
    return {
      kind: 'relation', label,
      insertText: qualified ? `${sqlIdentifier(item.schema)}.${sqlIdentifier(item.name)}` : sqlIdentifier(item.name),
      detail: item.kind, documentation: `${item.schema}.${item.name}`,
      sortText: `${qualified ? '3' : '2'}_${label}`
    };
  });
}

function catalogRelations(items: SchemaItem[]): SqlSuggestion[] {
  const legacyCounts = new Map<string, number>();
  const visible = new Set<string>();
  for (const item of items) {
    if (item.visibleInSearchPath === true) visible.add(item.name);
    if (item.visibleInSearchPath === undefined) legacyCounts.set(item.name, (legacyCounts.get(item.name) ?? 0) + 1);
  }
  const bare = items.filter((item) => item.visibleInSearchPath === true
    || (item.visibleInSearchPath === undefined && !visible.has(item.name) && legacyCounts.get(item.name) === 1));
  return [
    ...tableSuggestions(bare, false),
    ...tableSuggestions(items, true),
    ...[...new Set(items.map((item) => item.schema))].map((schema): SqlSuggestion => ({
      kind: 'schema', label: schema, insertText: sqlIdentifier(schema), detail: 'schema', sortText: `4_${schema}`
    }))
  ];
}

function columnSuggestions(items: SchemaItem[]): SqlSuggestion[] {
  return items.flatMap((item) => item.columns.map((column): SqlSuggestion => ({
    kind: 'column', label: column.name, insertText: sqlIdentifier(column.name),
    detail: `${item.schema}.${item.name} column (${column.typeName})`, sortText: `5_${column.name}`
  })));
}

function collectSuggestions(sql: string, offset: number, items: SchemaItem[]): SqlSuggestion[] {
  const context = sqlCompletionContext(sql, offset, items);
  switch (context.kind) {
    case 'none': return [];
    case 'keyword': return [keywordSuggestion(context.keyword)];
    case 'relation': return catalogRelations(items);
    case 'qualified': return [...tableSuggestions(context.tables, false), ...columnSuggestions(context.columns)];
  }

  const joins = sqlJoinSuggestions(sql, offset, items);
  if (joins.length) return joins.map((join, index) => ({
    kind: 'join', label: join.label, insertText: join.insertText, detail: 'Foreign key', documentation: join.detail,
    replacement: { start: join.replaceStart, end: join.replaceEnd }, sortText: `0_join_${index.toString().padStart(3, '0')}`
  }));
  if (context.kind === 'expression') return context.references.map(({ qualified, ...reference }) => ({
    ...reference, sortText: `${reference.kind === 'relation' ? '2' : qualified ? '1' : '0'}_${reference.label}`
  }));
  return [...syntaxSuggestions(), ...catalogRelations(items), ...columnSuggestions(items)];
}

export function sqlSuggestions(sql: string, offset: number, items: SchemaItem[]): SqlSuggestion[] {
  const seen = new Set<string>();
  return collectSuggestions(sql, offset, items).filter((item) => {
    const key = `${item.kind}:${item.label}:${item.insertText}`;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}
