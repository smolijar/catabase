<script lang="ts">
  import Modal from './Modal.svelte';
  import type { TransactionActivity } from '../lib/types';

  export let activity: TransactionActivity;
  export let detailsOpen = false;

  const operations = ['inserted', 'updated', 'deleted'] as const;
  const countsNote = 'Counts include writes from triggers and cascades, and work rolled back to a savepoint.';

  function tableCount(count: number) {
    return `${count.toLocaleString()} ${count === 1 ? 'table' : 'tables'}`;
  }

  $: summary = operations.map(operation => {
    const tables = activity.byTable.filter(row => row[operation] > 0).length;
    const count = `${activity[operation].toLocaleString()} ${operation}`;
    return tables ? `${count} in ${tableCount(tables)}` : count;
  }).join(' · ');
</script>

<span role="status" title={countsNote}>{summary}</span>
{#if activity.tables > 0}
  <button class="status-link table-count" aria-haspopup="dialog" title="Show row changes by table" on:click={() => (detailsOpen = true)}>
    {tableCount(activity.tables)} affected
  </button>
{/if}

{#if detailsOpen}
  <Modal label="Transaction row changes" onClose={() => (detailsOpen = false)}>
    <div class="modal">
      <div class="panel-head"><h2>Transaction row changes</h2><button on:click={() => (detailsOpen = false)}>Close</button></div>
      <table class="table-activity">
        <thead>
          <tr><th scope="col">Table</th><th scope="col">Inserted</th><th scope="col">Updated</th><th scope="col">Deleted</th></tr>
        </thead>
        <tbody>
          {#each activity.byTable as row}
            <tr>
              <th scope="row"><code>{row.table}</code></th>
              <td>{row.inserted.toLocaleString()}</td>
              <td>{row.updated.toLocaleString()}</td>
              <td>{row.deleted.toLocaleString()}</td>
            </tr>
          {/each}
        </tbody>
      </table>
      <p>{countsNote}</p>
    </div>
  </Modal>
{/if}

<style>
  .table-count { text-decoration: underline; text-underline-offset: 3px; }
  .table-activity { width: 100%; border-collapse: collapse; }
  .table-activity :is(th, td) { padding: 6px 8px; border-bottom: 1px solid var(--line); text-align: right; }
  .table-activity th:first-child { width: 100%; text-align: left; overflow-wrap: anywhere; }
  .table-activity thead { color: var(--ink-muted); }
  .table-activity th { font-weight: 500; }
  .table-activity td { white-space: nowrap; }
</style>
