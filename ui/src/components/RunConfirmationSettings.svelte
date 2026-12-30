<script lang="ts">
  import Dropdown from './Dropdown.svelte';
  import Switch from './Switch.svelte';
  import { askBeforeRun, setConfirmation } from '../lib/executionReview';
  import type { Confirmation } from '../lib/executionReview';
  import type { ConnectionRecord } from '../lib/types';

  export let connections: ConnectionRecord[];
  export let activeId: string | null;
  export let revision: number;
  export let onError: (message: string) => void;

  let selectedId = '';
  $: options = connections.map(c => ({ value: c.id, label: c.name, description: c.username + '@' + c.database }));
  $: current = connections.find(c => c.id === selectedId) ?? connections.find(c => c.id === activeId) ?? connections[0];
  $: prompts = readPrompts(current, revision);

  function readPrompts(target: ConnectionRecord | undefined, _revision: number) {
    return target ? { autoBatch: askBeforeRun(target, 'autoBatch'), smartOutside: askBeforeRun(target, 'smartOutside') } : null;
  }

  function change(kind: Confirmation, enabled: boolean) {
    try { setConfirmation(current, kind, enabled); }
    catch { onError('Could not save confirmation preferences.'); }
    prompts = readPrompts(current, revision);
  }
</script>

{#if current && prompts}
  <section class="settings-card">
    <div class="settings-card-head"><strong>Run confirmations</strong></div>
    <Dropdown value={current.id} {options} ariaLabel="Confirmation settings for connection" onSelect={id => selectedId = id} />
    <div>
      <Switch label="Auto-commit batches" checked={prompts.autoBatch} onChange={v => change('autoBatch', v)} />
      <p>Show one warning before a batch runs and commits each statement separately.</p>
    </div>
    <div>
      <Switch label="Smart commit exceptions" checked={prompts.smartOutside} onChange={v => change('smartOutside', v)} />
      <p>Ask before running commands that must commit immediately, such as <code>CREATE INDEX CONCURRENTLY</code>.</p>
    </div>
  </section>
{/if}

<style>
  .settings-card p { margin-top: 4px; }
  code { font-size: 11px; }
</style>
