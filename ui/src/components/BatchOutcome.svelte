<script lang="ts">
  import SqlPreview from './SqlPreview.svelte';
  import { formatProgressTime } from '../lib/queryProgress';
  import Icon from './Icon.svelte';
  import type { BatchSummary } from '../lib/executionReview';
  export let summary: BatchSummary;
  export let themeKey: string;
  let shown = 50;
</script>

<section class="execution" aria-label="Statement results" data-selectable-text>
  <div class="summary" class:failed={summary.stopped} role="status">
    <Icon name={summary.stopped ? 'close' : 'check'} size={17} />
    <strong>{summary.title}</strong><span>{summary.details}</span>
  </div>
  <ol>
    {#each summary.rows.slice(0, shown) as row, i}
      <li class:committed={row.state === 'Committed'} class:failed={row.state === 'Failed'}
        class:waiting={row.state === 'Not run'} class:running={row.state === 'Cancelled' || row.state === 'Unconfirmed'}>
        <span class="num">{i + 1}</span>
        <span class="state">
          {#if row.state === 'Not run'}<span class="dash">–</span>
          {:else}<Icon name={row.state === 'Committed' ? 'check' : 'close'} size={14}/>{/if}
          {row.state}
        </span>
        <div>
          <SqlPreview sql={row.sql} {themeKey} />
          {#if row.error}
            <div class="reason">{row.error.message} {#if row.error.code}<span>{row.error.code}</span>{/if}</div>
            {#if row.state === 'Unconfirmed'}<div>Verify the outcome before retrying.</div>{/if}
          {/if}
        </div>
        <div class="time">{row.durationMs != null ? formatProgressTime(row.durationMs) : ''}</div>
      </li>
    {/each}
  </ol>
  {#if summary.rows.length > shown}
    <button on:click={() => shown += 50}>Show more ({summary.rows.length - shown} remaining)</button>
  {/if}
</section>

<style>
  .execution{overflow:auto;min-width:0}
  .summary{display:flex;align-items:center;gap:8px;flex-wrap:wrap;padding:9px 16px;border-bottom:1px solid var(--line);font-size:13px;background:var(--surface-0);color:var(--ok)}
  .summary strong{font-weight:600}
  .summary span{color:var(--ink-muted);font:11.5px/18px var(--font-mono);margin-left:7px}
  ol{margin:0;padding:0;list-style:none}
  li{padding:10px 15px;display:grid;grid-template-columns:16px minmax(100px,max-content) minmax(0,1fr) max-content;gap:13px;align-items:baseline;border-bottom:1px solid var(--line);font-size:12px}
  .state{display:flex;gap:6px;align-items:center;font-weight:500;line-height:19px;color:inherit}
  .num,.time{font:11.5px/18px var(--font-mono);color:var(--ink-faint)}
  .dash{width:14px;text-align:center}
  .committed{color:var(--ok)}
  .failed{color:var(--danger)}
  .waiting{color:var(--ink-muted)}
  .waiting :global(pre){opacity:.65}
  .running{color:var(--warn)}
  .reason{color:inherit;margin-top:5px;font:11.5px/18px var(--font-mono);overflow-wrap:anywhere}
  .reason span{display:inline-block;margin-left:4px;padding:0 4px;font-size:11px;background:var(--danger-soft);border-radius:3px}
  li :global(pre){color:var(--ink);font:12.5px/19px var(--font-mono);margin:0;white-space:pre-wrap;overflow-wrap:anywhere}
  @media(max-width:680px){li{grid-template-columns:12px minmax(0,1fr) max-content;gap:5px 9px}li>div:not(.time){grid-row:2;grid-column:2 / -1}.summary span{margin-left:0}}
</style>
