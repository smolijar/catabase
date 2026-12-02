<script lang="ts">
  import Icon from './Icon.svelte';
  import { shortType } from '../lib/appearance';
  import { sqlIdentifier } from '../lib/sqlCompletion';
  import type { SchemaConstraint, SchemaIndex, SchemaItem } from '../lib/types';

  export let item: SchemaItem;
  export let previewOnly = false;
  export let onQuery: () => void;
  export let onOpenDdl: () => void;

  function columnsLabel(columns: string[]) {
    return columns.map(column => sqlIdentifier(column)).join(', ');
  }

  function uniqueIndexType(index: SchemaIndex) {
    return index.partial ? 'Partial unique index' : 'Unique index';
  }

  function uniquenessBadge(constraints: SchemaConstraint[], indexes: SchemaIndex[], column: string) {
    const uniqueConstraints = constraints.filter(constraint => constraint.kind === 'unique');
    const uniqueIndexes = indexes.filter(index =>
      index.unique && index.valid && !index.primaryKey && index.keyColumns?.includes(column)
      && !uniqueConstraints.some(constraint => constraint.name === index.name)
    );
    if (!uniqueConstraints.length && !uniqueIndexes.length) return null;

    const partialOnly = !uniqueConstraints.length && uniqueIndexes.every(index => index.partial);
    return {
      label: partialOnly ? 'UQ*' : 'UQ',
      title: [
        ...uniqueConstraints.map(constraint => `Unique constraint · ${constraint.name}\n${constraint.definition}`),
        ...uniqueIndexes.map(index => `${uniqueIndexType(index)} · ${index.name}\n${index.definition}`),
      ].join('\n\n'),
    };
  }

  function indexDetails(indexes: SchemaIndex[], column: string) {
    return indexes.flatMap(index => {
      const key = index.keyColumns?.includes(column);
      if (!key && !index.includedColumns?.includes(column)) return [];
      const role = key ? 'Index key' : 'Included column';
      const unique = index.unique && !index.primaryKey ? ` · ${uniqueIndexType(index)}` : '';
      return [`${index.name} · ${role}${unique}${index.valid ? '' : ' · Invalid'}\n${index.definition}`];
    }).join('\n\n');
  }

  $: foreignKeys = (item.foreignKeys ?? []).map(key => {
    const target = `${sqlIdentifier(key.referencedSchema)}.${sqlIdentifier(key.referencedTable)}`;
    return { ...key, mapping: `${columnsLabel(key.columns)} → ${target}(${columnsLabel(key.referencedColumns)})` };
  });
</script>

<details class="schema-item">
  <summary>
    <Icon name="chevron" size={14} />
    <span class="schema-object-name truncate" title={item.name}>{item.name}</span>
    <span class="object-kind">{item.kind}</span>
  </summary>
  <div class="schema-detail">
    {#each item.columns as column (column.name)}
      {@const references = foreignKeys.filter(key => key.columns.includes(column.name))}
      {@const constraints = (item.constraints ?? []).filter(constraint => constraint.columns.includes(column.name))}
      {@const unique = uniquenessBadge(constraints, item.indexes ?? [], column.name)}
      {@const checks = constraints.filter(constraint => constraint.kind === 'check')
        .map(constraint => `${constraint.name}\n${constraint.definition}`).join('\n\n')}
      {@const indexes = indexDetails(item.indexes ?? [], column.name)}
      <div class="column-row">
        <span class="column-label">
          <span class="column-name truncate" title={column.name}>{column.name}</span>
          {#if column.primaryKey}<abbr class="key-tag" title="Primary key">PK</abbr>{/if}
          {#if references.length}<abbr class="key-tag" title={references.map(key => `${key.name}\n${key.mapping}`).join('\n\n')}>FK</abbr>{/if}
          {#if unique}<abbr class="key-tag" title={unique.title}>{unique.label}</abbr>{/if}
          {#if checks}<abbr class="muted-tag" title={`Check constraint\n${checks}`}>CHECK</abbr>{/if}
          {#if indexes}<abbr class="muted-tag" title={indexes}>IDX</abbr>{/if}
          {#if column.generated}<abbr class="muted-tag" title="Generated column">GEN</abbr>{/if}
        </span>
        <small class="truncate" title={`${column.typeName}${column.nullable ? '' : ' · not null'}`}>{shortType(column.typeName)}</small>
      </div>
    {/each}
    {#if foreignKeys.length}
      <details class="metadata-list">
        <summary><Icon name="chevron" size={12} /><span>Foreign keys</span><small>{foreignKeys.length}</small></summary>
        <ul class="metadata-entries">
          {#each foreignKeys as key (key.name)}
            <li>
              <code>{key.name}</code>
              <code class="metadata-definition" data-selectable-text>{key.mapping}</code>
            </li>
          {/each}
        </ul>
      </details>
    {/if}
    {#if item.constraints?.length}
      <details class="metadata-list">
        <summary><Icon name="chevron" size={12} /><span>Constraints</span><small>{item.constraints.length}</small></summary>
        <ul class="metadata-entries">
          {#each item.constraints as constraint (constraint.name)}
            <li>
              <code>{constraint.name}</code>
              <code class="metadata-definition" data-selectable-text>{constraint.definition}</code>
            </li>
          {/each}
        </ul>
      </details>
    {/if}
    {#if item.indexes?.length}
      <details class="metadata-list">
        <summary><Icon name="chevron" size={12} /><span>Indexes</span><small>{item.indexes.length}</small></summary>
        <ul class="indexes">
          {#each item.indexes as index (index.name)}
            <li>
              <details class="index-entry">
                <summary>
                  <Icon name="chevron" size={12} />
                  <code class="truncate" title={index.name}>{index.name}</code>
                  {#if index.primaryKey}<abbr class="key-tag" title="Primary key index">PK</abbr>
                  {:else if index.unique}<span class="muted-tag">{index.partial ? 'Partial unique' : 'Unique'}</span>{/if}
                  {#if !index.valid}<span class="invalid-index" title="PostgreSQL marked this index invalid">Invalid</span>{/if}
                </summary>
                <pre class="index-definition" data-selectable-text>{index.definition}</pre>
              </details>
            </li>
          {/each}
        </ul>
      </details>
    {/if}
    {#if !previewOnly}
      <div class="row-actions"><button class="ddl-button" on:click={onQuery}>Query table</button><button class="ddl-button" on:click={onOpenDdl}>Open DDL</button></div>
    {/if}
  </div>
</details>

<style>
  .schema-item { margin: 0; padding: 0; }
  summary { display: flex; align-items: center; gap: 4px; min-height: 24px; padding: 0 4px; list-style: none; cursor: pointer; border-radius: 4px; }
  summary:hover { background: var(--surface-2); }
  summary::-webkit-details-marker { display: none; }
  summary > :global(.icon) { flex-shrink: 0; }
  details[open] > summary > :global(.icon) { transform: rotate(90deg); }
  .schema-item > summary { min-height: 28px; }
  .truncate { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .schema-object-name { color: var(--ink); font: 12px/16px var(--font-mono); }
  .object-kind { margin-left: auto; color: var(--ink-faint); font-size: 11px; white-space: nowrap; }
  .schema-detail { display: grid; grid-template-columns: minmax(0, 1fr); padding-left: 20px; }
  .column-row { display: flex; align-items: center; gap: 8px; min-height: 28px; padding: 4px 0; font: 12px/16px var(--font-mono); }
  .column-label { display: flex; flex: 1 1 0; flex-wrap: wrap; align-items: center; gap: 2px 4px; min-width: 0; }
  .column-name { max-width: 100%; }
  .column-row small { flex-shrink: 0; max-width: 45%; color: var(--ink-muted); }
  .key-tag, .muted-tag { flex-shrink: 0; padding: 0 3px; border-radius: 2px; font: 11px/16px var(--font-mono); text-decoration: none; }
  .key-tag { background: var(--accent-soft); color: var(--accent); }
  .muted-tag { background: var(--surface-3); color: var(--ink-muted); }
  .metadata-list > summary { color: var(--ink-muted); font-size: 11px; }
  .metadata-list > summary small { margin-left: auto; color: var(--ink-faint); }
  .metadata-list ul { list-style: none; margin: 0 0 4px 10px; padding: 0 0 0 6px; border-left: 1px solid var(--line); }
  .metadata-entries li { display: grid; gap: 2px; padding: 4px; font: 11px/16px var(--font-mono); overflow-wrap: anywhere; }
  .metadata-definition { color: var(--ink-muted); white-space: pre-wrap; }
  .index-entry summary { font: 11px/16px var(--font-mono); }
  .invalid-index { color: var(--danger); flex-shrink: 0; }
  .index-definition { margin: 2px 0 6px 12px; padding: 6px; border-radius: 3px; background: var(--surface-0); font: 11px/16px var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
  .ddl-button { margin-top: 4px; font-size: 11px; padding: 2px 6px; min-height: 24px; }
</style>
