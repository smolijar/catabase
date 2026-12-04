<script module lang="ts">
  type Monaco = typeof import('monaco-editor/esm/vs/editor/editor.api');
  let loading: Promise<Monaco> | undefined;

  function loadMonaco() {
    loading ??= Promise.all([
      import('monaco-editor/esm/vs/editor/editor.api'),
      import('monaco-editor/esm/vs/language/json/monaco.contribution')
    ]).then(([monaco]) => {
      // The inspector validates the original draft before staging it.
      monaco.languages.json.jsonDefaults.setModeConfiguration({ tokens: true });
      return monaco;
    }).catch(error => {
      loading = undefined;
      throw error;
    });
    return loading;
  }
</script>

<script lang="ts">
  import { onMount } from 'svelte';
  import type { editor as MonacoEditor } from 'monaco-editor';
  import { literalTextAttributes } from '../lib/textInput';

  export let label: string;
  export let draft: string;
  export let disabled: boolean;
  export let invalid: boolean;
  export let onChange: (value: string) => void;

  let host: HTMLDivElement;
  let input: HTMLTextAreaElement | undefined;
  let monaco: Monaco | undefined;
  let editor: MonacoEditor.IStandaloneCodeEditor | undefined;
  let composing = false;

  onMount(() => {
    let disposed = false;
    void loadMonaco().then(loaded => {
      if (!disposed) monaco = loaded;
    }, error => console.warn('Could not load JSON highlighting', error));
    return () => {
      disposed = true;
      editor?.dispose();
    };
  });

  $: if (monaco && host && !editor && !composing) mountEditor(monaco);
  $: if (editor && editor.getValue() !== draft) editor.setValue(draft);
  $: editor?.updateOptions({ ariaLabel: label, readOnly: disabled, domReadOnly: disabled });

  function mountEditor(monaco: Monaco) {
    const focusedInput = input && document.activeElement === input ? input : undefined;
    const next = monaco.editor.create(host, {
      value: draft,
      language: 'json',
      ariaLabel: label,
      readOnly: disabled,
      domReadOnly: disabled,
      automaticLayout: true,
      fontFamily: 'JetBrains Mono, SFMono-Regular, Menlo, Consolas, monospace',
      fontSize: 12,
      lineHeight: 18,
      fontLigatures: false,
      padding: { top: 8, bottom: 8 },
      lineNumbers: 'off',
      lineDecorationsWidth: 0,
      folding: false,
      guides: { indentation: false },
      bracketPairColorization: { enabled: false },
      minimap: { enabled: false },
      renderLineHighlight: 'none',
      overviewRulerLanes: 0,
      scrollBeyondLastLine: false,
      wordWrap: 'on',
      wrappingIndent: 'none',
      tabFocusMode: true,
      autoIndent: 'none',
      autoClosingBrackets: 'never',
      autoClosingQuotes: 'never',
      autoSurround: 'never',
      wordBasedSuggestions: 'off',
      quickSuggestions: false
    });
    editor = next;
    next.onDidChangeModelContent(event => {
      if (!event.isFlush && !composing) publishDraft();
    });
    next.onDidCompositionStart(() => { composing = true; });
    next.onDidCompositionEnd(() => { composing = false; publishDraft(); });
    const model = next.getModel();
    if (focusedInput && model && !disabled) {
      const start = model.getPositionAt(focusedInput.selectionStart);
      const end = model.getPositionAt(focusedInput.selectionEnd);
      next.setSelection(monaco.Range.fromPositions(start, end));
      next.setScrollTop(focusedInput.scrollTop);
      next.revealPosition(end);
      next.focus();
    }
  }

  function publishDraft() {
    const value = editor?.getValue();
    if (!disabled && value !== undefined && value !== draft) onChange(value);
  }

  export function focusInput() {
    if (disabled) return false;
    if (editor) editor.focus();
    else if (input) {
      input.focus();
      input.setSelectionRange(0, 0);
    }
    else return false;
    return true;
  }
</script>

<div class="json-value-editor" class:invalid aria-invalid={invalid} data-language="json">
  <div class="json-editor-host" bind:this={host}></div>
  {#if !editor}
    <textarea {...literalTextAttributes} bind:this={input} aria-label={label} aria-invalid={invalid} value={draft} {disabled}
      on:input={(event) => { if (!(event instanceof InputEvent && event.isComposing)) onChange(event.currentTarget.value); }}
      on:compositionstart={() => { composing = true; }}
      on:compositionend={(event) => { onChange(event.currentTarget.value); composing = false; }}></textarea>
  {/if}
</div>

<style>
  .json-value-editor { position: relative; min-height: 100px; height: 100px; resize: vertical; overflow: auto; border: 1px solid var(--line-strong); border-radius: 4px; background: var(--surface-1); }
  .json-value-editor:focus-within { outline: 2px solid var(--focus); outline-offset: 1px; }
  .json-value-editor.invalid { border-color: var(--danger); }
  /* Keep the native resize corner clear of the editor's scrollbar. */
  .json-editor-host { position: absolute; inset: 0 0 9px 8px; }
  textarea { position: relative; display: block; width: 100%; height: calc(100% - 9px); margin: 0; padding: 8px; resize: none; border: 0; border-radius: 0; background: var(--surface-1); color: var(--ink); font: 12px/18px var(--font-mono); }
  textarea:focus-visible { outline: none; }
</style>
