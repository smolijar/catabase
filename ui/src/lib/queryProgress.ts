import { formatElapsedDuration } from './status.ts';
import type { QueryResult } from './types';

export const queryStageLabels = {
  gettingConnection: 'Get database connection',
  startingTransaction: 'Begin transaction',
  endingTransaction: 'Finish transaction',
  preparingSql: 'Prepare SQL and resolve result types',
  loadingMetadata: 'Load column metadata',
  executingSql: 'Execute SQL and fetch rows',
  decodingRows: 'Decode rows',
  savingHistory: 'Save to History',
  executingBatch: 'Execute batch and save statements',
  requestingCancellation: 'Request cancellation',
  returningResults: 'Return results to workspace'
};

export type QueryProgressStep = { stage: keyof typeof queryStageLabels; elapsedMs: number };
export type QueryProgressUpdate = QueryProgressStep & { queryToken: string };
export interface QueryTimeline {
  startedAt: number;
  elapsedMs: number;
  steps: readonly QueryProgressStep[];
}
export interface QueryActivity extends QueryTimeline {
  summary: string;
  failed: boolean;
}

const MAX_STEPS = 20;

export function isQueryProgressStep(value: unknown): value is QueryProgressStep {
  if (!value || typeof value !== 'object') return false;
  const step = value as Partial<QueryProgressStep>;
  return typeof step.stage === 'string' && Object.hasOwn(queryStageLabels, step.stage)
    && typeof step.elapsedMs === 'number' && Number.isFinite(step.elapsedMs) && step.elapsedMs >= 0;
}

export function appendQueryProgress(steps: readonly QueryProgressStep[], step: QueryProgressStep): readonly QueryProgressStep[] {
  const last = steps.at(-1);
  if (last && (step.elapsedMs < last.elapsedMs || step.stage === last.stage)) return steps;
  return [...steps.slice(1 - MAX_STEPS), step];
}

export function finishQueryProgress(live: QueryTimeline, recorded?: readonly QueryProgressStep[]): QueryTimeline {
  // The response includes all native stages, even if the webview hasn't
  // delivered the corresponding events yet. Cancellation starts in the UI.
  const steps = recorded?.length
    ? [...recorded, ...live.steps.filter(step => step.stage === 'requestingCancellation')]
        .sort((a, b) => a.elapsedMs - b.elapsedMs)
    : live.steps;
  return { ...live, steps, elapsedMs: Math.max(live.elapsedMs, steps.at(-1)?.elapsedMs ?? 0) };
}

// Capture the original outcome before paging or cell edits change the grid.
export function queryActivity(timeline: QueryTimeline, result: QueryResult | null, verb = result?.commitFeedback?.rowVerb): QueryActivity {
  if (!result) return { ...timeline, summary: 'Query failed', failed: true };
  const count = verb ? result.commitFeedback?.affectedRows ?? result.rowCount : result.rowCount;
  const action = verb ?? (result.columns.length || result.rows.length ? 'returned' : count ? 'affected' : null);
  const summary = action
    ? `${count.toLocaleString()} ${count === 1 ? 'row' : 'rows'} ${action}${result.hasMore ? ' · more available' : ''}`
    : 'Statement completed';
  return { ...timeline, summary, failed: false };
}

export function formatProgressTime(ms: number): string {
  return ms < 1000 ? `${Math.floor(ms)} ms` : formatElapsedDuration(ms, 2);
}
