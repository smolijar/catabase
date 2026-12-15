<script lang="ts">
  import { tick } from 'svelte';
  import { displayTime, logTimestamp } from '../lib/executionLog';
  import { formatProgressTime, queryStageLabels } from '../lib/queryProgress';
  import type { QueryProgressStep } from '../lib/queryProgress';
  import { formatElapsedDuration } from '../lib/status';

  export let steps: readonly QueryProgressStep[];
  export let startedAt: number;
  export let elapsedMs: number;
  export let summary = '';
  export let failed = false;
  export let embedded = false;
  export let floating = false;

  let viewport: HTMLDivElement;
  $: if (viewport && !embedded) void followLatest(viewport, steps);

  async function followLatest(element: HTMLDivElement, _steps: readonly QueryProgressStep[]) {
    await tick();
    if (viewport === element) element.scrollTop = element.scrollHeight;
  }
</script>

{#snippet timestamp(offset: number)}
  {@const at = new Date(startedAt + Math.floor(offset)).toISOString()}
  {#if !floating}<time datetime={at} title={logTimestamp(at)}>{displayTime(at)}</time>{/if}
  <span class="offset">+{formatProgressTime(offset)}</span>
{/snippet}

<div class="query-progress" class:floating class:completed={Boolean(summary)} class:embedded role="log" aria-label="Query progress" aria-relevant="additions" bind:this={viewport} data-selectable-text>
  <ol>
    {#each steps as step, index (step)}
      {@const next = steps[index + 1]}
      {@const current = !next && !summary}
      {@const duration = (next?.elapsedMs ?? elapsedMs) - step.elapsedMs}
      <li class:current>
        {@render timestamp(step.elapsedMs)}
        <span>{queryStageLabels[step.stage]}</span>
        <span class="duration" aria-hidden={current}>{current ? formatElapsedDuration(duration) : formatProgressTime(duration)}</span>
      </li>
    {/each}
    {#if summary}
      <li class="summary" class:failed>
        {@render timestamp(elapsedMs)}
        <strong>{summary}</strong>
      </li>
    {/if}
  </ol>
</div>

<style>
  .query-progress { flex: 0 0 auto; max-height: min(140px, 50%); overflow-y: auto; border-bottom: 1px solid var(--line); background: var(--surface-1); }
  .completed { max-height: 100%; }
  .embedded { max-height: none; overflow: visible; border: 1px solid var(--line); border-radius: 4px; }
  .query-progress.floating {
    position: absolute;
    z-index: 4;
    inset: auto auto 26px 8px;
    width: min(420px, calc(100% - 16px));
    max-height: min(140px, calc(100% - 60px));
    border: 1px solid var(--line);
    border-radius: 6px;
    box-shadow: var(--shadow-pop);
    background: var(--surface-2);
    pointer-events: none;
  }
  ol { display: grid; grid-template-columns: max-content minmax(8ch, max-content) minmax(0, 1fr) minmax(9ch, max-content); column-gap: 12px; margin: 0; padding: 6px 12px; list-style: none; font: 11px/18px var(--font-mono); }
  .floating ol { grid-template-columns: minmax(8ch, max-content) minmax(0, 1fr) minmax(9ch, max-content); }
  li { display: grid; grid-column: 1 / -1; grid-template-columns: subgrid; align-items: baseline; color: var(--ink-muted); }
  time, .offset, .duration { font-variant-numeric: tabular-nums; white-space: nowrap; }
  time, .offset { color: var(--ink-faint); }
  .duration { text-align: right; }
  .current { color: var(--warn); }
  .summary { border-top: 1px solid var(--line); margin-top: 5px; padding-top: 5px; color: var(--ok); }
  .summary strong { grid-column: span 2; font-weight: 600; }
  .summary.failed { color: var(--danger); }
</style>
