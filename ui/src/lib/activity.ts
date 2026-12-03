import { writable } from 'svelte/store';
import { appendQueryProgress, isQueryProgressStep } from './queryProgress.ts';
import type { QueryProgressStep } from './queryProgress.ts';

const STORAGE_KEY = 'catabase.activity';
const MAX_EVENTS = 200;

export type ActivityCategory = 'clipboard' | 'connection' | 'schema' | 'query';
export type ActivityCompletion = 'completed' | 'failed' | 'cancelled';
export type ActivityStatus = ActivityCompletion | 'running' | 'interrupted';

export interface ActivityEvent {
  id: string;
  category: ActivityCategory;
  title: string;
  subject?: string;
  status: ActivityStatus;
  startedAt: string;
  finishedAt?: string;
  elapsedMs?: number;
  detail?: string;
  progress?: readonly QueryProgressStep[];
}

type ActivityLog = { events: readonly ActivityEvent[]; clearedAt: number | null };

function restoreLog(): ActivityLog {
  try {
    const saved: ActivityEvent[] | ActivityLog | null = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? 'null');
    const savedEvents = Array.isArray(saved) ? saved : saved?.events;
    const clearedAt = Array.isArray(saved) ? null : saved?.clearedAt ?? null;
    const events = (Array.isArray(savedEvents) ? savedEvents : []).slice(-MAX_EVENTS)
      .filter(event => event && typeof event.id === 'string' && typeof event.title === 'string'
        && Number.isFinite(Date.parse(event.startedAt))
        && ['clipboard', 'connection', 'schema', 'query'].includes(event.category)
        && ['running', 'completed', 'failed', 'cancelled', 'interrupted'].includes(event.status))
      .map(({ progress, ...event }): ActivityEvent => {
        const status = event.status === 'running' ? 'interrupted' : event.status;
        const steps = Array.isArray(progress) ? progress.filter(isQueryProgressStep).reduce<readonly QueryProgressStep[]>(appendQueryProgress, []) : [];
        return steps.length ? { ...event, status, progress: steps } : { ...event, status };
      });
    return { events, clearedAt: Number.isSafeInteger(clearedAt) ? clearedAt : null };
  } catch {
    return { events: [], clearedAt: null };
  }
}

let log = restoreLog();
const store = writable(log);
export const activityLog = { subscribe: store.subscribe };

function publish(events: ActivityEvent[], clearedAt = log.clearedAt) {
  log = { events: events.slice(-MAX_EVENTS), clearedAt };
  store.set(log);
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(log));
  } catch {
    // Storage may be unavailable. The current window still has the activity.
  }
}

export function clearActivityLog() {
  // A fresh History response can still contain SQL from before the clear.
  publish([], Date.now());
}

function updateActivity(id: string, update: (event: ActivityEvent) => ActivityEvent) {
  const event = log.events.find(item => item.id === id);
  if (!event) return;
  const next = update(event);
  if (next !== event) publish(log.events.map(item => item === event ? next : item));
}

export function recordQueryActivity(id: string, step: QueryProgressStep) {
  updateActivity(id, event => {
    if (event.category !== 'query') return event;
    const progress = appendQueryProgress(event.progress ?? [], step);
    return progress === event.progress ? event : { ...event, progress };
  });
}

export function startActivity(category: ActivityCategory, title: string, subject?: string, id: string = crypto.randomUUID()) {
  const event: ActivityEvent = {
    id, category, title, subject: subject?.slice(0, 200),
    status: 'running', startedAt: new Date().toISOString()
  };
  const started = performance.now();
  publish([...log.events, event]);
  return (status: ActivityCompletion, detail?: string) => {
    const finishedAt = new Date().toISOString();
    const elapsedMs = Math.round(performance.now() - started);
    updateActivity(id, current => ({
      ...current, status, finishedAt, elapsedMs, detail: detail?.slice(0, 400)
    }));
  };
}
