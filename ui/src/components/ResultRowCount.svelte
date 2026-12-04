<script module lang="ts">
  export type ResultCountAction = {
    counting: boolean;
    blockedReason: string;
    onGetTotal: () => void;
  };
</script>

<script lang="ts">
  export let loadedRows: number;
  export let hasMore = false;
  export let totalRows: bigint | undefined = undefined;
  export let countAction: ResultCountAction | undefined = undefined;
</script>

<span class="row-count">
  <span aria-live="polite">
    {hasMore || totalRows !== undefined ? `${loadedRows.toLocaleString()} loaded · ` : loadedRows.toLocaleString()}
    {#if totalRows !== undefined}
      <span title="Total at the time of counting">{totalRows.toLocaleString()} total</span>
    {:else if hasMore}more available{/if}
  </span>
  {#if hasMore && countAction && totalRows === undefined}
    <button type="button" aria-haspopup="dialog" disabled={countAction.counting || Boolean(countAction.blockedReason)}
      title={countAction.blockedReason || undefined} on:click={countAction.onGetTotal}>{countAction.counting ? 'Counting…' : 'Get total'}</button>
  {/if}
</span>

<style>
  .row-count { display: inline-flex; align-items: center; flex-wrap: wrap; gap: 2px 6px; }
  button { min-height: 18px; padding: 0 2px; border: 0; background: transparent; color: var(--ink-muted); font: inherit; white-space: nowrap; }
  button:hover:not(:disabled) { background: transparent; color: var(--ink); text-decoration: underline; }
</style>
