<script lang="ts">
  import { onMount } from 'svelte';
  import type { AvailableUpdate, UpdateRelease } from '../lib/appUpdates';
  import { api } from '../lib/ipc';
  import { releaseLink, renderReleaseNotes } from '../lib/releaseNotes';
  export let update: AvailableUpdate;
  export let onReleases: () => void;
  let element: HTMLDivElement;
  let mounted = false;
  let changelog: UpdateRelease[] | null = null;
  let loading = false;
  let unavailable = false;
  let error = '';

  $: releases = [
    { version: update.version, notes: changelog?.find(release => release.version === update.version)?.notes ?? update.notes },
    ...(changelog?.filter(release => release.version !== update.version) ?? [])
  ];
  $: rendered = releases.map(release => ({
    ...release,
    html: mounted && release.notes ? renderReleaseNotes(release.notes) : ''
  }));

  async function loadChangelog() {
    if (loading || changelog !== null) return;
    loading = true;
    unavailable = false;
    try {
      changelog = await api.updateChangelog(update.version);
    } catch {
      unavailable = true;
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    mounted = true;
    const click = (event: MouseEvent) => {
      const anchor = (event.target as Element).closest('a');
      if (!anchor?.hasAttribute('href')) return;
      event.preventDefault();
      const url = releaseLink(anchor.getAttribute('href') ?? '');
      if (!url) { error = 'Only links to the Catabase repository can be opened here.'; return; }
      error = '';
      void api.openReleaseLink(url).catch(() => { error = 'Could not open the link in your browser.'; });
    };
    // Delegate from a DOM listener so Markdown anchors keep native link semantics.
    element.addEventListener('click', click);
    return () => element.removeEventListener('click', click);
  });
</script>

<details on:toggle={event => { if (event.currentTarget.open) void loadChangelog(); }}>
  <summary>What’s new</summary>
  {#if loading}
    <p class="changelog-status" role="status">Loading release history…</p>
  {:else if unavailable}
    <p class="changelog-status" role="status">Couldn’t load the full changelog.</p>
    <button class="view-releases" on:click={onReleases}>Open GitHub Releases</button>
  {/if}
  <div class="release-notes" bind:this={element} data-selectable-text>
    {#each rendered as release (release.version)}
      <section class="release">
        <h3 class="release-version">v{release.version}</h3>
        {#if release.notes}
          {#if mounted}{@html release.html}{:else}<pre>{release.notes}</pre>{/if}
        {:else if changelog !== null}
          <p>No release notes were published.</p>
        {/if}
      </section>
    {/each}
  </div>
  {#if error}<p class="error-text" role="alert">{error}</p>{/if}
</details>

<style>
  details { margin: 12px 0; }
  summary { cursor: pointer; }
  details .changelog-status { margin-top: 8px; }
  .view-releases { background: none; border: 0; padding: 0; color: var(--accent); text-decoration: underline; }
  .release-notes { margin-top: 10px; max-height: 260px; overflow: auto; overflow-wrap: anywhere; font-size: 12px; line-height: 18px; padding-right: 6px; }
  .release + .release { margin-top: 14px; padding-top: 12px; border-top: 1px solid var(--line); }
  .release-notes :global(p), .release-notes :global(ul), .release-notes :global(ol), .release-notes :global(blockquote) { margin: 10px 0; }
  .release-notes :global(h1), .release-notes :global(h2), .release-notes :global(h3), .release-notes :global(h4), .release-notes :global(h5), .release-notes :global(h6) { margin: 14px 0 6px; font-size: 13px; line-height: 18px; font-weight: 600; }
  .release-notes :global(ul), .release-notes :global(ol) { padding-left: 20px; }
  .release-notes :global(li) { margin: 4px 0; }
  .release-notes :global(li p) { margin: 4px 0; }
  .release-notes :global(a) { color: var(--accent); text-decoration: underline; text-underline-offset: 2px; }
  .release-notes :global(code) { font-size: 11px; padding: 1px 3px; background: var(--surface-3); border-radius: 2px; }
  .release-notes :global(pre) { padding: 8px; background: var(--surface-0); overflow: auto; white-space: pre; }
  .release-notes :global(pre code) { padding: 0; background: transparent; }
  .release-notes :global(blockquote) { margin-left: 0; padding-left: 10px; border-left: 2px solid var(--line-strong); color: var(--ink-muted); }
  .release-notes :global(table) { border-collapse: collapse; }
  .release-notes :global(th), .release-notes :global(td) { padding: 4px 6px; border: 1px solid var(--line); }
  .release-notes :global(hr) { border: 0; border-top: 1px solid var(--line); }
  .release-notes .release-version { margin: 0 0 6px; }
</style>
