<script lang="ts">
  import Modal from './Modal.svelte';
  import Icon from './Icon.svelte';
  import SqlPreview from './SqlPreview.svelte';
  import { commitModeLabels } from '../lib/commitMode';
  import { independent } from '../lib/executionReview';
  import type { RunReview } from '../lib/executionReview';
  import type { ConnectionRecord } from '../lib/types';
  import type { ConnectionAppearance } from '../lib/appearance';

  export let review: RunReview;
  export let connection: ConnectionRecord;
  export let appearance: ConnectionAppearance | undefined;
  export let themeKey: string;
  export let onClose: () => void;
  export let onConfirm: (skip: boolean) => void;
  export let onChangeMode: () => void;
  let skip = false;
  let shown = 5;
  $: ({ plan, statements } = review);
  $: ({ mode, route, command } = plan);
  $: many = statements.length > 1;
  $: allowed = independent(route);
  $: n = many ? statements.length + ' statements' : 'this statement';
  $: title = ({
    standard: 'Review SQL',
    autoBatch: 'Run ' + n + ' separately?',
    smartOutside: 'Run ' + n + ' outside a transaction?',
    manualBlocked: 'Manual commit can’t run this SQL',
    transactionOpen: 'Finish the open transaction first',
    mixed: 'Run these statements in separate steps',
    explicitTransaction: 'Move the command outside the transaction'
  })[route];
</script>

<Modal label={title} {onClose}>
  <div class="modal confirm-run" data-conn={appearance?.color ?? 'none'}>
    <h2>{title}</h2>
    <div class="target">
      <Icon name="database" size={15}/><strong>{connection.name}</strong>
      <span class="user">{connection.username}@{connection.database}</span>
      {#if appearance?.environment}<span class="env">{appearance.environment}</span>{/if}
      <span class="mode">{commitModeLabels[mode]}</span>
    </div>
    <div class="notice" class:blocked={!allowed}>
      <svg aria-hidden="true" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
      {#if allowed}
        <path d="M10.3 4a2 2 0 0 1 3.4 0l8 14a2 2 0 0 1-1.7 3H4a2 2 0 0 1-1.7-3Z"/><path d="M12 9v5M12 17v.2"/>
      {:else}
        <circle cx="12" cy="12" r="9.5"/><path d="M12 7v6M12 16.8v.2"/>
      {/if}
      </svg>
      <div>
        {#if route === 'autoBatch'}
          <strong>Each successful statement commits immediately.</strong>
          <p>Catabase runs the statements in order and stops at the first error. Earlier changes stay committed.</p>
        {:else if route === 'smartOutside'}
          <strong>{#if command}<code>{command}</code>{:else}Some of these commands{/if} can’t run inside a transaction block.</strong>
          {#if command === 'CREATE INDEX CONCURRENTLY' && statements.length === 2}
            <p>Catabase builds one index at a time and stops at the first error. Each index commits immediately, so if the second fails, the first stays in place.</p>
          {:else if many}
            <p>Catabase runs the statements in order and commits each one immediately. If a statement fails, execution stops and earlier changes stay committed.</p>
          {:else}
            <p>This statement commits immediately. You won’t get a separate Commit or Rollback step.</p>
          {/if}
        {:else if route === 'manualBlocked'}
          <strong>{#if command}<code>{command}</code>{:else}Some of these commands{/if} can’t run inside a transaction block.</strong>
          <p>Switching to Auto-commit changes your workspace setting. No SQL will run until you click Run.</p>
        {:else if route === 'transactionOpen'}
          <strong>Nothing ran. Your transaction is still open.</strong>
          <p>{#if command}<code>{command}</code>{:else}Some of these commands{/if} must run outside a transaction block. Review your pending changes, then commit or roll them back before trying again.</p>
        {:else if route === 'mixed'}
          <strong>Nothing ran. This selection mixes commands with different transaction requirements.</strong>
          <p>Run {#if command}<code>{command}</code>{:else}the commands that require immediate commits{/if} separately. Finish any open transaction first. Other writes still need your approval.</p>
        {:else}
          <strong>Nothing ran. The selection includes explicit transaction control.</strong>
          <p>Run {#if command}<code>{command}</code>{:else}these commands{/if} separately. Changing the commit mode won’t override an explicit transaction in your SQL.</p>
        {/if}
      </div>
    </div>
    <ol aria-label="SQL to review" class="sql-list">
      {#each statements.slice(0, shown) as sql, i}
        <li class:single={!many}>
          {#if many}<span class="number">{i+1}</span>{/if}
          <SqlPreview {sql} {themeKey}/>
        </li>
      {/each}
      {#if statements.length > shown}
        <li class="single"><button on:click={() => shown += 5}>Show more ({statements.length - shown} remaining)</button></li>
      {/if}
    </ol>
    <div class="footer">
      {#if allowed}
        <label><input type="checkbox" bind:checked={skip} />
          <span>Don’t show this again<small>{route === 'autoBatch'?'Auto-commit batches':'Smart commit exceptions'} on {connection.name}</small></span>
        </label>
      {/if}
      <div class="row-actions">
        <!-- svelte-ignore a11y_autofocus -->
        <button autofocus on:click={onClose}>{allowed || route === 'manualBlocked' ? 'Cancel' : 'Back to editor'}</button>
        {#if allowed}
          <button class="primary" on:click={() => onConfirm(skip)}><Icon name="play" size={14}/>{many ? 'Run separately' : 'Run and commit'}</button>
        {:else if route === 'manualBlocked'}
          <button class="primary" on:click={onChangeMode}>Switch to Auto-commit</button>
        {/if}
      </div>
    </div>
  </div>
</Modal>

<style>
  .confirm-run {grid-template-columns:minmax(0,1fr);gap:14px;padding:20px 22px 18px}
  h2{font-size:18px;line-height:24px}
  .target {display:flex;align-items:center;gap:8px;flex-wrap:wrap;font-size:13px;line-height:18px;color:var(--ink-muted);min-width:0}
  .target :global(svg){color:var(--accent)}
  .target strong{color:var(--ink);font-weight:500;overflow-wrap:anywhere}
  .user{font:11.5px/17px var(--font-mono);overflow-wrap:anywhere}
  .env{background:var(--accent-soft);color:var(--accent);border-radius:2px;padding:0 5px;font:11px/17px var(--font-mono)}
  .mode{margin-left:auto;font-size:12px;line-height:18px;color:var(--ink-muted)}
  .notice {display:grid;grid-template-columns:17px minmax(0,1fr);gap:10px;padding:11px 12px;color:var(--warn);background:var(--warn-soft);border-radius:4px;border:1px solid color-mix(in srgb,var(--warn) 21%,transparent)}
  .notice.blocked{color:var(--info);background:var(--info-soft);border-color:color-mix(in srgb,var(--info) 20%,transparent)}
  .notice svg{margin-top:1px}
  .notice strong {display:block;font-weight:600;line-height:19px}
  .notice code{font:500 12px/18px var(--font-mono)}
  .notice p{font-size:13px;line-height:19px;color:var(--ink);margin-top:3px;max-width:95ch}
  .sql-list{min-width:0;padding:0;list-style:none;border:1px solid var(--line);border-radius:4px;background:var(--surface-1);margin:0;max-height:min(37vh,320px);overflow:auto}
  li{padding:10px 12px;display:grid;grid-template-columns:15px minmax(0,1fr);gap:12px;align-items:start}
  li.single{grid-template-columns:minmax(0,1fr)}
  li+li{border-top:1px solid var(--line)}
  .number{font:11.5px/19px var(--font-mono);color:var(--ink-faint);user-select:none;text-align:center}
  li :global(pre){margin:0;font:12.5px/19px var(--font-mono);white-space:pre-wrap;overflow-wrap:anywhere}
  .footer{display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;padding-top:1px}
  label{cursor:pointer;display:flex;align-items:flex-start;gap:9px;color:var(--ink);line-height:17px;font-size:12.5px}
  label input{appearance:none;display:grid;place-items:center;cursor:pointer;width:14px;height:14px;margin:2px 0 0;border-radius:3px;padding:0;background:var(--surface-1);border:1px solid var(--line-strong);flex:0 0 14px}
  label input:checked{background:var(--accent);border-color:var(--accent)}
  label input:checked:after{content:'';border:solid var(--on-accent);border-width:0 1.8px 1.8px 0;width:4px;height:8px;transform:translateY(-1px) rotate(45deg)}
  small{display:block;color:var(--ink-muted);font-size:11.5px;margin-top:1px}
  .footer .row-actions{margin-left:auto;justify-content:flex-end}
  .footer button{padding:5px 13px;min-height:32px}
  .footer .primary {gap:5px}
  @media(max-width:620px){.confirm-run{padding:15px;gap:12px}.user{display:none}.footer{gap:16px}.target{gap:5px}.mode{font-size:11px}.notice p{max-width:none}}
</style>
