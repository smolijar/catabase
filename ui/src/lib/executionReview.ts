import { formatProgressTime } from './queryProgress.ts';
import type { AppError, BatchStatement, CommitMode, ConnectionRecord } from './types';

export type RunRoute = 'standard' | 'autoBatch' | 'smartOutside' | 'manualBlocked' | 'transactionOpen' | 'explicitTransaction' | 'mixed';
export interface QueryPlan {
  mode: CommitMode;
  route: RunRoute;
  command: string | null;
  transactionId: string | null;
  pageSize: number | null;
}
export interface RunReview { plan: QueryPlan; statements: string[] }

export type Confirmation = 'autoBatch' | 'smartOutside';
type Target = Pick<ConnectionRecord, 'id'>;

export function independent(route: RunRoute): route is Confirmation {
  return route === 'autoBatch' || route === 'smartOutside';
}

// Activation changes updatedAt too. Clear the opt-out on edits instead.
function preferenceKey(target: Target, kind: Confirmation) {
  return 'catabase.runConfirmation.' + kind + '.' + target.id;
}

export function askBeforeRun(target: Target, kind: Confirmation): boolean {
  try {
    return localStorage.getItem(preferenceKey(target, kind)) !== 'skip';
  } catch { return true; }
}

export function setConfirmation(target: Target, kind: Confirmation, enabled: boolean) {
  const key = preferenceKey(target, kind);
  if (enabled) localStorage.removeItem(key);
  else localStorage.setItem(key, 'skip');
}

export function resetConfirmations(id: string) {
  for (const kind of ['autoBatch', 'smartOutside'] as const) {
    if (!askBeforeRun({ id }, kind)) setConfirmation({ id }, kind, true);
  }
}

export function reviewDialog(review: RunReview, target: Target, reconnecting: boolean) {
  const { route } = review.plan;
  if (route === 'standard') return !reconnecting && review.statements.length > 2 ? 'batch' : null;
  return independent(route) && !askBeforeRun(target, route) ? null : 'execution';
}

export interface BatchRow {
  sql: string;
  state: 'Committed' | 'Failed' | 'Not run' | 'Cancelled' | 'Unconfirmed';
  durationMs?: number;
  error?: AppError;
}
export interface BatchSummary {
  rows: BatchRow[];
  title: string;
  details: string;
  stopped: boolean;
}

// Only completed statements are known to have committed. An interrupted
// connection can leave the outcome of the in-flight statement unknown.
export function summarizeBatch(planned: string[], recorded: BatchStatement[], error?: AppError): BatchSummary {
  const completed = recorded.filter(item => item.result).length;
  const cancelled = error?.code === '57014';
  const uncertain = error && (!error.code || error.connectionFailure === 'closed');
  const rows = planned.map((sql, index): BatchRow => {
    const item = recorded[index];
    const actual = item?.executedSql ?? item?.statement.text ?? sql;
    if (item?.result) return { sql: actual, state: 'Committed', durationMs: item.durationMs };
    if (index === completed && error && (item || !cancelled)) {
      return { sql: actual, state: uncertain ? 'Unconfirmed' : cancelled ? 'Cancelled' : 'Failed', durationMs: item?.durationMs, error };
    }
    return { sql: actual, state: 'Not run' };
  });
  const skipped = rows.filter(r => r.state === 'Not run').length;
  const elapsed = recorded.reduce((ms, r) => ms + r.durationMs, 0);
  const interrupted = rows[completed];
  const title = !error ? `${completed} statements completed`
    : !interrupted || interrupted.state === 'Not run'
      ? `${cancelled ? 'Cancelled' : 'Stopped'} after ${completed} of ${rows.length} statements`
      : `Stopped at statement ${completed + 1} of ${rows.length}`;
  const details = [`${completed} committed`];
  if (error) {
    if (interrupted && interrupted.state !== 'Not run') details.push(`1 ${interrupted.state.toLowerCase()}`);
    details.push(`${skipped} not run`);
  } else details.push(formatProgressTime(elapsed));
  return { rows, title, details: details.join(' · '), stopped: Boolean(error) };
}
