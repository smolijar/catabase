<script lang="ts">
  import { onDestroy } from 'svelte';
  import HistoryEntryCard from './HistoryEntryCard.svelte';
  import Icon from './Icon.svelte';
  import { api, errorMessage } from '../lib/ipc';
  import { transactionLabel, transactionStatus } from '../lib/history';
  import type { HistoryTransaction, HistoryEntry, ConnectionRecord } from '../lib/types';
  import type { HistorySnapshotCandidate } from '../lib/workspace';
  export let transaction: HistoryTransaction;
  export let connections: ConnectionRecord[];
  export let connectionId: string | null | undefined;
  export let matches: HistoryEntry[] = [];
  export let searching = false;
  export let revision: number;
  export let onCopy: (entry: HistoryEntry) => void;
  export let onCopyLog: (entry: HistoryEntry) => void;
  export let onCopyTransaction: (transaction: HistoryTransaction) => Promise<void>;
  export let onOpenTransaction: (transaction: HistoryTransaction) => void;
  export let onOpen: (entry: HistoryEntry) => void;
  export let onDelete: (id: number) => void;
  export let historySnapshotsToSave: ReadonlyMap<number, HistorySnapshotCandidate>;
  export let savingHistorySnapshots: ReadonlySet<number>;
  export let onSaveSnapshot: (id: number) => void;
  let open = false;
  let entries: HistoryEntry[] = [];
  let total = transaction.statementCount;
  let loading = false;
  let error = '';
  let generation = 0;
  $: if (open && !searching) refresh(transaction.id, revision);
  $: displayed = searching ? [...matches].sort((a, b) => a.id - b.id) : entries;
  onDestroy(() => { generation++; });

  function refresh(id: string, _revision: number) { void load(id); }
  async function load(id: string, append = false) {
    const request = ++generation;
    loading = true;
    error = '';
    try {
      const wanted = append ? 50 : Math.max(50, entries.length);
      const next: HistoryEntry[] = [];
      let count = 0;
      do {
        const page = await api.historyTransactionPage(id, (append ? entries.length : 0) + next.length, Math.min(200, wanted - next.length));
        if (request !== generation) return;
        next.push(...page.entries);
        count = page.total;
        if (!page.entries.length) break;
      } while (next.length < wanted && (append ? entries.length : 0) + next.length < count);
      entries = append ? [...entries, ...next] : next;
      total = count;
    } catch (cause) {
      if (request === generation) error = errorMessage(cause);
    } finally {
      if (request === generation) loading = false;
    }
  }
</script>

<div class="transaction-group">
<details class="history-transaction" bind:open>
  <summary title={`Application transaction ID: ${transaction.id}`}>
    <span class="history-transaction-heading"><strong>{transactionLabel(transaction)}</strong><code>{transaction.id.slice(0, 8)}</code></span>
    <span class="history-transaction-detail" title={connections.find(connection => connection.id === connectionId)?.name ?? 'Unavailable connection'}>{transaction.statementCount} {transaction.statementCount === 1 ? 'statement' : 'statements'} · {transactionStatus(transaction)} · {connections.find(connection => connection.id === connectionId)?.name ?? 'Unavailable connection'}</span>
  </summary>
  {#if open}
    <div class="history-transaction-entries">
      <small class="history-transaction-note">{searching ? 'Matching statements · clear search for full transaction' : 'Execution order · success does not imply commit'}</small>
      {#each displayed as entry (entry.id)}
        <HistoryEntryCard {entry} grouped {connections} {onCopy} {onCopyLog} {onOpen} {onDelete}
          onSaveSnapshot={historySnapshotsToSave.has(entry.id) ? onSaveSnapshot : undefined} savingSnapshot={savingHistorySnapshots.has(entry.id)} />
      {/each}
      {#if !searching}
        {#if error}<p class="error-text" role="alert">{error}</p><button on:click={() => load(transaction.id)}>Retry</button>{/if}
        {#if loading}<small role="status">Loading statements…</small>{/if}
        {#if entries.length < total}<button class="history-more" disabled={loading} on:click={() => load(transaction.id, true)}>Load more statements ({entries.length} of {total})</button>{/if}
      {/if}
    </div>
  {/if}
</details>
  <div class="transaction-actions">
    <button class="history-icon-button" aria-label="Open transaction results" title="Open transaction results" on:click={() => onOpenTransaction(transaction)}><Icon name="open" size={14} /></button>
    <button class="history-icon-button" aria-label="Copy transaction log" title="Copy transaction log" on:click={() => onCopyTransaction(transaction)}><Icon name="copy" size={14} /></button>
  </div>
</div>

<style>
  .transaction-group { position: relative; }
  .transaction-group summary { padding-right: 60px; }
  .transaction-actions { position: absolute; display: flex; top: 4px; right: 4px; }
</style>
