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

export function formatProgressTime(ms: number): string {
  if (ms < 1000) return `${Math.floor(ms)} ms`;
  if (ms < 10_000) return `${(Math.floor(ms / 10) / 100).toFixed(2)} s`;
  return `${Math.floor(ms / 1000)} s`;
}
