<script lang="ts">
  import EditorWorker from 'monaco-editor/esm/vs/editor/editor.worker?worker';
  import * as monaco from 'monaco-editor/esm/vs/editor/editor.api';
  import 'monaco-editor/esm/vs/editor/contrib/snippet/browser/snippetController2';
  import 'monaco-editor/esm/vs/editor/contrib/suggest/browser/suggestController';
  // editor.api omits the standard word movement, selection and deletion commands.
  import 'monaco-editor/esm/vs/editor/contrib/wordOperations/browser/wordOperations';
  // monaco-vim uses insertLineAfter for o and O.
  import 'monaco-editor/esm/vs/editor/contrib/linesOperations/browser/linesOperations';
  import 'monaco-editor/esm/vs/editor/contrib/find/browser/findController';
  import 'monaco-editor/esm/vs/editor/contrib/multicursor/browser/multicursor';
  import 'monaco-editor/esm/vs/basic-languages/sql/sql.contribution';
  import { initVimMode } from 'monaco-vim';
  import { onDestroy, onMount } from 'svelte';
  import { format } from 'sql-formatter';
  import { sqlJoinSuggestions } from '../lib/sqlCompletion';
  import { sqlSuggestions } from '../lib/sqlSuggestions';
  import type { ExecutionTarget, SchemaItem, StatementRange } from '../lib/types';

  export let value = '';
  export let readOnly = false;
  export let fontSize = 13;
  export let vimModeEnabled = false;
  export let themeKey = 'tuxedo:none';
  export let onPosition: (line: number, column: number) => void = () => {};
  export let schemaItems: SchemaItem[] = [];
  export let viewState: monaco.editor.ICodeEditorViewState | null = null;
  export let tabId: string;

  const COMPLETION_KINDS = {
    snippet: monaco.languages.CompletionItemKind.Snippet,
    keyword: monaco.languages.CompletionItemKind.Keyword,
    schema: monaco.languages.CompletionItemKind.Module,
    relation: monaco.languages.CompletionItemKind.Reference,
    column: monaco.languages.CompletionItemKind.Field,
    join: monaco.languages.CompletionItemKind.Reference
  };
  const QUICK_SUGGESTIONS = { other: true, comments: false, strings: false };

  let host: HTMLDivElement;
  let overflowHost: HTMLDivElement | undefined;
  let editor: monaco.editor.IStandaloneCodeEditor | undefined;
  let vimStatus: HTMLDivElement | undefined;
  let vimAdapter: ReturnType<typeof initVimMode> | undefined;
  let vimCommandContext: monaco.editor.IContextKey<boolean> | undefined;
  let vimTyping = false;
  let subscription: monaco.IDisposable | undefined;
  let completionProvider: monaco.IDisposable | undefined;
  let highlights: monaco.editor.IEditorDecorationsCollection | undefined;
  let keydownHandler: ((event: KeyboardEvent) => void) | undefined;
  let cursorSubscription: monaco.IDisposable | undefined;
  const ownerTabId = tabId;

  onMount(() => {
    (window as unknown as { MonacoEnvironment: unknown }).MonacoEnvironment = {
      getWorker: () => new EditorWorker()
    };

    applyTheme(themeKey);

    // Popups need to escape the editor pane's clipping and remain interactive.
    overflowHost = document.createElement('div');
    overflowHost.className = 'monaco-editor sql-editor-widgets';
    document.body.append(overflowHost);
    editor = monaco.editor.create(host, {
      value,
      language: 'sql',
      theme: 'catabase',
      automaticLayout: true,
      fixedOverflowWidgets: true,
      overflowWidgetsDomNode: overflowHost,
      fontFamily: 'JetBrains Mono, SFMono-Regular, Menlo, Consolas, monospace',
      fontSize,
      lineHeight: Math.round(fontSize * 20 / 13),
      fontLigatures: false,
      cursorWidth: 2,
      padding: { top: 8, bottom: 8 },
      renderLineHighlight: 'all',
      // Keep Find/Replace over the text instead of inserting a top view zone.
      find: { addExtraSpaceOnTop: false },
      minimap: { enabled: false },
      readOnly,
      wordBasedSuggestions: 'off',
      scrollBeyondLastLine: false,
      wordWrap: 'on'
    });
    sizeLineNumberGutter();
    if (viewState) editor.restoreViewState(viewState);
    const position = editor.getPosition();
    if (position) onPosition(position.lineNumber, position.column);
    cursorSubscription = editor.onDidChangeCursorPosition(({ position }) => onPosition(position.lineNumber, position.column));

    subscription = editor.onDidChangeModelContent((event) => {
      sizeLineNumberGutter();
      const next = editor?.getValue() ?? '';
      if (next !== value) value = next;
      if (vimCommandMode || event.isFlush) return;
      const suggest = event.changes.some((change) => shouldTriggerSuggest(change.text));
      const checkJoin = event.changes.some((change) => /\s$/.test(change.text));
      if (suggest || checkJoin) {
        window.setTimeout(() => {
          const model = editor?.getModel();
          const position = editor?.getPosition();
          if (suggest || (model && position && sqlJoinSuggestions(model.getValue(), model.getOffsetAt(position), schemaItems).length)) {
            triggerSuggest();
          }
        }, 0);
      }
    });

    // Reserve both Run shortcuts. Vim's o and O call the line actions by ID.
    const runShortcutOverride = monaco.editor.addKeybindingRules([
      { keybinding: monaco.KeyMod.CtrlCmd | monaco.KeyCode.Enter, command: '-editor.action.insertLineAfter' },
      { keybinding: monaco.KeyMod.CtrlCmd | monaco.KeyMod.Shift | monaco.KeyCode.Enter, command: '-editor.action.insertLineBefore' }
    ]);
    vimCommandContext = editor.createContextKey('catabaseVimCommandMode', false);
    // The Vim adapter leaves Tab unhandled. Keep Monaco's focus navigation available.
    const vimIndentContext = 'catabaseVimCommandMode && editorTextFocus && !editorTabMovesFocus';
    editor.addCommand(monaco.KeyCode.Tab, () => {}, vimIndentContext);
    editor.addCommand(monaco.KeyMod.Shift | monaco.KeyCode.Tab, () => {}, vimIndentContext);
    editor.addCommand(monaco.KeyMod.Alt | monaco.KeyCode.Escape, triggerSuggest);
    editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.Space, triggerSuggest);
    keydownHandler = (event) => {
      if (vimCommandMode || !editor?.hasTextFocus()) return;
      const isSuggestShortcut = (event.altKey && event.key === 'Escape') || ((event.metaKey || event.ctrlKey) && event.code === 'Space');
      if (!isSuggestShortcut) return;
      event.preventDefault();
      event.stopPropagation();
      triggerSuggest();
    };
    window.addEventListener('keydown', keydownHandler, true);

    completionProvider = monaco.languages.registerCompletionItemProvider('sql', {
      triggerCharacters: ['.', ' ', '*'],
      provideCompletionItems: (model, position) => {
        const range = completionRange(model, position);
        const suggestions = sqlSuggestions(model.getValue(), model.getOffsetAt(position), schemaItems).map(({ kind, replacement, ...item }) => {
          const itemRange = replacement
            ? monaco.Range.fromPositions(model.getPositionAt(replacement.start), model.getPositionAt(replacement.end))
            : range;
          return {
            ...item,
            kind: COMPLETION_KINDS[kind],
            range: itemRange,
            insertTextRules: kind === 'snippet' ? monaco.languages.CompletionItemInsertTextRule.InsertAsSnippet : undefined
          };
        });
        return { suggestions };
      }
    });

    return () => runShortcutOverride.dispose();
  });

  onDestroy(() => {
    disposeVimMode();
    subscription?.dispose();
    cursorSubscription?.dispose();
    completionProvider?.dispose();
    highlights?.clear();
    if (keydownHandler) window.removeEventListener('keydown', keydownHandler, true);
    editor?.dispose();
    overflowHost?.remove();
    editor = undefined;
    highlights = undefined;
  });

  $: if (editor && editor.getValue() !== value) {
    const position = editor.getPosition();
    editor.setValue(value ?? '');
    if (position) editor.setPosition(position);
  }

  $: if (editor) editor.updateOptions({ readOnly, fontSize, lineHeight: Math.round(fontSize * 20 / 13) });
  $: if (editor) applyTheme(themeKey);
  $: if (editor && vimModeEnabled && vimStatus && !vimAdapter) {
    vimAdapter = initVimMode(editor, vimStatus, undefined, (prompt) => {
      if (prompt instanceof DocumentFragment) {
        const input = prompt.querySelector('input');
        input?.setAttribute('aria-label', 'Vim command line');
        input?.setAttribute('writingsuggestions', 'false');
      }
      return prompt;
    });
    vimAdapter.on('vim-mode-change', ({ mode }: { mode: string }) => {
      vimTyping = mode === 'insert' || mode === 'replace';
    });
  } else if (!vimModeEnabled) disposeVimMode();
  $: vimCommandMode = vimModeEnabled && !vimTyping;
  $: vimCommandContext?.set(vimCommandMode);
  $: if (editor) {
    editor.updateOptions({
      quickSuggestions: vimCommandMode ? false : QUICK_SUGGESTIONS,
      suggestOnTriggerCharacters: !vimCommandMode,
      tabCompletion: vimCommandMode ? 'off' : 'on'
    });
    if (vimCommandMode) editor.trigger('catabase', 'hideSuggestWidget', {});
  }

  function sizeLineNumberGutter() {
    const model = editor?.getModel();
    if (!editor || !model) return;
    // Monaco otherwise uses the entire gutter for digits as the document grows.
    const lineNumbersMinChars = String(model.getLineCount()).length + 2;
    if (editor.getOption(monaco.editor.EditorOption.lineNumbersMinChars) !== lineNumbersMinChars) {
      editor.updateOptions({ lineNumbersMinChars });
    }
  }

  function disposeVimMode() {
    if (!vimAdapter) return;
    const focused = document.activeElement;
    vimAdapter.dispose();
    vimAdapter = undefined;
    vimTyping = false;
    // Closing the Vim prompt refocuses Monaco. Restore focus to the control that turned Vim off.
    if (focused instanceof HTMLElement && focused.isConnected && !host.contains(focused) && focused !== document.activeElement) {
      focused.focus({ preventScroll: true });
    }
  }

  function triggerSuggest() {
    if (!editor || vimCommandMode || readOnly) return;
    editor.trigger('catabase', 'editor.action.triggerSuggest', {});
  }

  function applyTheme(key: string) {
    const style = getComputedStyle(document.documentElement);
    const color = (name: string) => style.getPropertyValue(`--${name}`).trim();
    monaco.editor.defineTheme('catabase', {
      base: key.startsWith('snow') ? 'vs' : 'vs-dark', inherit: true,
      rules: [
        { token: 'keyword', foreground: color('accent').slice(1) },
        { token: 'string', foreground: color('syn-string').slice(1) },
        // Monaco's inherited SQL-specific string rule otherwise wins over "string".
        { token: 'string.sql', foreground: color('syn-string').slice(1) },
        { token: 'string.key.json', foreground: color('syn-function').slice(1) },
        { token: 'string.value.json', foreground: color('syn-string').slice(1) },
        { token: 'keyword.json', foreground: color('syn-literal').slice(1) },
        { token: 'number', foreground: color('syn-number').slice(1) },
        { token: 'predefined', foreground: color('syn-function').slice(1) },
        { token: 'comment', foreground: color('ink-faint').slice(1), fontStyle: 'italic' }
      ],
      colors: {
        'editor.background': color('surface-1'), 'editor.foreground': color('ink'),
        'editorLineNumber.foreground': color('ink-faint'), 'editorLineNumber.activeForeground': color('ink'),
        'editorCursor.foreground': color('accent'), 'editor.lineHighlightBackground': color('surface-2'),
        'editor.lineHighlightBorder': '#00000000', 'editor.selectionBackground': color('selection'),
        'editorWidget.background': color('surface-2'), 'editorWidget.border': color('line-strong'),
        'editorSuggestWidget.background': color('surface-2'), 'editorSuggestWidget.border': color('line-strong'),
        'editorSuggestWidget.foreground': color('ink'), 'editorSuggestWidget.selectedBackground': color('surface-3'),
        'editorHoverWidget.background': color('surface-2'), 'editorHoverWidget.border': color('line-strong'),
        'input.background': color('surface-1'), 'input.foreground': color('ink'), 'input.border': color('line-strong'),
        'inputOption.activeBorder': color('accent'), 'inputOption.activeBackground': color('accent-soft'),
        'focusBorder': color('focus'), 'editorError.foreground': color('danger')
      }
    });
    monaco.editor.setTheme('catabase');
  }

  export function formatSql() {
    if (!editor || readOnly) return;
    const model = editor.getModel();
    if (!model) return;
    const selection = editor.getSelection();
    const range = selection && !selection.isEmpty() ? selection : model.getFullModelRange();
    // One undoable edit; parsing failures leave the draft untouched.
    const formatted = format(model.getValueInRange(range), { language: 'postgresql', keywordCase: 'lower', tabWidth: 2 });
    editor.pushUndoStop();
    editor.executeEdits('format-sql', [{ range, text: formatted }]);
    editor.pushUndoStop();
    editor.focus();
  }

  export function find(replace = false) {
    if (!editor) return;
    editor.focus();
    editor.trigger('catabase', replace && !readOnly ? 'editor.action.startFindReplaceAction' : 'actions.find', {});
  }

  function shouldTriggerSuggest(text: string): boolean {
    if (!editor || readOnly || text.length !== 1) return false;
    const model = editor.getModel();
    const position = editor.getPosition();
    if (!model || !position) return false;
    const prefix = model.getLineContent(position.lineNumber).slice(0, position.column - 1).trimEnd();
    if (text === '*') return /\.\s*\*$/.test(prefix);
    if (/^[A-Za-z0-9_$".]$/.test(text)) return true;
    if (text !== ' ') return false;

    return /\b(select|from|join|where|and|or|by|order|group|update|into|table|set|with|as|on|having|returning)$/i.test(
      prefix
    );
  }

  function completionRange(model: monaco.editor.ITextModel, position: monaco.Position): monaco.IRange {
    const linePrefix = model.getLineContent(position.lineNumber).slice(0, position.column - 1);
    const { lineNumber, column } = position;
    if (/\.\s*\*$/.test(linePrefix)) return new monaco.Range(lineNumber, column - 1, lineNumber, column);
    const prefix = model.getWordUntilPosition(position);
    const end = prefix.word ? model.getWordAtPosition(position)?.endColumn ?? column : column;
    return new monaco.Range(lineNumber, prefix.startColumn, lineNumber, end);
  }

  export async function getExecutionTarget(
    splitSql: (sql: string) => Promise<StatementRange[]>
  ): Promise<ExecutionTarget> {
    const sourceEditor = editor;
    const model = sourceEditor?.getModel();
    if (!sourceEditor || !model) return { sql: value.trim(), start: 0, end: value.length };

    clearHighlights();
    const selections = sourceEditor.getSelections() ?? [];
    const selected = selections
      .filter((selection) => !selection.isEmpty())
      .map((selection) => {
        const text = model.getValueInRange(selection);
        const sql = text.trim();
        const start = model.getOffsetAt(selection.getStartPosition()) + text.length - text.trimStart().length;
        return { sql, start, end: start + sql.length };
      })
      .filter((selection) => selection.sql.length > 0);

    if (selected.length) {
      highlightOffsets(selected.map(({ start, end }) => ({ start, end })));
      const selectedSql = selected.map(selection => selection.sql);
      return {
        sql: selectedSql.join('\n\n'),
        start: selected[0].start,
        end: selected[selected.length - 1].end,
        selectedSql: selectedSql.length > 1 ? selectedSql : undefined
      };
    }

    // Resolve the statement from the buffer and cursor at Run time, even when
    // statement splitting finishes after a tab switch or another edit.
    const buffer = model.getValue();
    const version = model.getVersionId();
    const position = sourceEditor.getPosition() ?? model.getFullModelRange().getStartPosition();
    const cursor = model.getOffsetAt(position);
    const ranges = await splitSql(buffer);
    const canHighlight = editor === sourceEditor && !model.isDisposed() && sourceEditor.getModel() === model && model.getVersionId() === version;
    if (!ranges.length) {
      if (canHighlight) highlightOffsets([{ start: 0, end: buffer.length }]);
      return { sql: buffer.trim(), start: 0, end: buffer.length };
    }

    const containing = ranges.find((range) => cursor >= range.start && cursor < range.end);
    const previous = ranges.filter((range) => range.end <= cursor).at(-1);
    const next = ranges.find((range) => range.start >= cursor);
    const target = containing ?? previous ?? next ?? ranges[0];
    if (canHighlight) highlightOffsets([target]);
    return { sql: target.text.trim(), start: target.start, end: target.end };
  }

  export function clearHighlights() {
    highlights?.clear();
    const model = editor?.getModel();
    if (model) monaco.editor.setModelMarkers(model, 'catabase', []);
  }

  export function getViewState() {
    return editor?.saveViewState() ?? null;
  }

  export function focusEditor() {
    editor?.focus();
  }

  export function getSnapshot() {
    return { tabId: ownerTabId, sql: editor?.getValue() ?? value, viewState: getViewState() };
  }

  export function markError(offset: number, message: string) {
    const model = editor?.getModel();
    if (!model) return;
    const position = model.getPositionAt(Math.max(0, offset));
    monaco.editor.setModelMarkers(model, 'catabase', [
      {
        startLineNumber: position.lineNumber,
        startColumn: position.column,
        endLineNumber: position.lineNumber,
        endColumn: position.column + 1,
        message,
        severity: monaco.MarkerSeverity.Error
      }
    ]);
    editor?.revealPositionInCenter(position);
  }

  function highlightOffsets(ranges: Array<{ start: number; end: number }>) {
    const model = editor?.getModel();
    if (!editor || !model) return;
    highlights = editor.createDecorationsCollection(
      ranges.map((range) => ({
        range: new monaco.Range(
          model.getPositionAt(range.start).lineNumber,
          model.getPositionAt(range.start).column,
          model.getPositionAt(range.end).lineNumber,
          model.getPositionAt(range.end).column
        ),
        options: { inlineClassName: 'execution-highlight' }
      }))
    );
  }
</script>

<div bind:this={host} class="editor-host"></div>
{#if vimModeEnabled}
  <div bind:this={vimStatus} class="vim-status" role="group" aria-label="Vim status and command line"></div>
{/if}
