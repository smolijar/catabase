<script lang="ts">
  import { tick } from 'svelte';
  import { formatProgressTime, queryStageLabels } from '../lib/queryProgress';
  import type { QueryProgressStep } from '../lib/queryProgress';
  import { formatElapsedDuration } from '../lib/status';

  export let steps: readonly QueryProgressStep[];
  export let elapsedMs: number;
  export let floating = false;

  let viewport: HTMLDivElement;
  $: if (viewport) void followLatest(viewport, steps);

  async function followLatest(element: HTMLDivElement, _steps: readonly QueryProgressStep[]) {
    await tick();
    if (viewport === element) element.scrollTop = element.scrollHeight;
  }
</script>

<div class="query-progress" class:floating role="log" aria-label="Query progress" aria-relevant="additions" bind:this={viewport} data-selectable-text>
  <ol>
    {#each steps as step, index (step)}
      {@const next = steps[index + 1]}
      <li class:current={!next}>
        <span class="offset">+{formatProgressTime(step.elapsedMs)}</span>
        <span>{queryStageLabels[step.stage]}</span>
        <span class="duration" aria-hidden="true">{next ? formatProgressTime(next.elapsedMs - step.elapsedMs) : formatElapsedDuration(elapsedMs - step.elapsedMs)}</span>
      </li>
    {/each}
  </ol>
</div>

<style>
  .query-progress { flex: 0 0 auto; max-height: min(140px, 50%); overflow-y: auto; border-bottom: 1px solid var(--line); background: var(--surface-1); }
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
  ol { display: grid; grid-template-columns: minmax(8ch, max-content) minmax(0, 1fr) minmax(9ch, max-content); column-gap: 12px; margin: 0; padding: 6px 12px; list-style: none; font: 11px/18px var(--font-mono); }
  li { display: grid; grid-column: 1 / -1; grid-template-columns: subgrid; align-items: baseline; color: var(--ink-muted); }
  .offset, .duration { font-variant-numeric: tabular-nums; white-space: nowrap; }
  .offset { color: var(--ink-faint); }
  .duration { text-align: right; }
  .current { color: var(--warn); }
</style>
