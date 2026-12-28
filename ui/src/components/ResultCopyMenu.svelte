<script lang="ts">
  import Dropdown from './Dropdown.svelte';
  import Icon from './Icon.svelte';
  import { copyFormats, isCopyFormat } from '../lib/export';
  import type { CopyFormat, CopyScope, ExportOptions } from '../lib/export';

  export let scope: CopyScope;
  export let format: CopyFormat;
  export let disabled: boolean;
  export let onCopy: (format: CopyFormat) => void;
  export let onExport: (target: ExportOptions['target']) => void;

  const quickOptions = copyFormats.map(value => ({ value, label: `Copy as ${value.toUpperCase()}` }));
  $: options = [
    ...quickOptions,
    ...(scope.showQuery ? [{ value: 'clipboard', label: 'Copy query results…', icon: 'copy' as const, dividerBefore: true }] : []),
    { value: 'file', label: 'Export to file…', icon: 'download' as const, dividerBefore: !scope.showQuery }
  ];
  $: copyLabel = disabled ? 'Copy' : `Copy as ${format.toUpperCase()} · ${scope.label}${scope.hint ? ' · ' + scope.hint : ''}`;

  function choose(action: string) {
    if (isCopyFormat(action)) onCopy(action);
    else if (action === 'clipboard' || action === 'file') onExport(action);
  }
</script>

<div class="result-copy split-button" role="group" aria-label="Copy or export results">
  <button type="button" class="split-button-main" aria-label={copyLabel} title={copyLabel} {disabled} on:click={() => onCopy(format)}>
    <Icon name="copy" size={11} /> Copy
  </button>
  <Dropdown value="" {options} {disabled} compact menuMode iconOnly triggerIcon="chevron-down" ariaLabel="Copy formats and export" onSelect={choose}>
    {#snippet header()}
      <div class="copy-scope" role="presentation">
        <strong>{scope.label}</strong>
        {#if scope.hint}<span>·</span><span class:more={scope.moreAvailable}>{scope.hint}</span>{/if}
      </div>
    {/snippet}
  </Dropdown>
</div>

<style>
  .copy-scope { display: flex; align-items: center; gap: 5px; min-width: 215px; font-size: 12px; line-height: 18px; padding: 5px 8px 8px; margin-bottom: 2px; border-bottom: 1px solid var(--line); color: var(--ink-muted); }
  .copy-scope strong { color: var(--ink); font-weight: 500; }
  .copy-scope .more { color: var(--accent); }
</style>
