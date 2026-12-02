<script lang="ts">
  import Switch from './Switch.svelte';
  import { literalTextAttributes } from '../lib/textInput';
  import type { ResultLimits } from '../lib/types';

  export let limits: ResultLimits;
  export let disabled = false;
  export let onSave: (limits: ResultLimits) => void;

  const maxRows = 10_000;
  const maxSnapshotKib = 2 ** 32 - 1;
  let { autoLimitEnabled, autoLimitRows, historySnapshotKib } = limits;
  $: autoLimitEnabled = limits.autoLimitEnabled;
  $: autoLimitRows = limits.autoLimitRows;
  $: historySnapshotKib = limits.historySnapshotKib;
  $: valid = Number.isInteger(autoLimitRows) && autoLimitRows >= 1 && autoLimitRows <= maxRows
    && Number.isInteger(historySnapshotKib) && historySnapshotKib >= 0 && historySnapshotKib <= maxSnapshotKib;
  $: changed = autoLimitEnabled !== limits.autoLimitEnabled || autoLimitRows !== limits.autoLimitRows
    || historySnapshotKib !== limits.historySnapshotKib;

  function submit() {
    if (!disabled && valid && changed) onSave({ autoLimitEnabled, autoLimitRows, historySnapshotKib });
  }
</script>

<form class="settings-card" on:submit|preventDefault={submit}>
  <div class="settings-card-head"><strong>Result limits</strong></div>
  <Switch label="Auto-limit query results" bind:checked={autoLimitEnabled} {disabled} />
  <label>
    Rows per batch
    <input {...literalTextAttributes} type="number" min="1" max={maxRows} required bind:value={autoLimitRows} {disabled} />
  </label>
  <p>Auto-limit applies to eligible single-statement queries. Load more uses this batch size.</p>
  <label>
    History snapshot limit (KiB)
    <input {...literalTextAttributes} type="number" min="0" max={maxSnapshotKib} required bind:value={historySnapshotKib} {disabled} />
  </label>
  <p>Larger results keep their SQL and execution details. Set the limit to 0 to skip result snapshots.</p>
  <button type="submit" disabled={disabled || !valid || !changed}>Save result limits</button>
</form>

<style>
  label { display: grid; gap: 4px; color: var(--ink-muted); font-size: 12px; }
  button { justify-self: start; }
</style>
