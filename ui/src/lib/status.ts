export function formatElapsedDuration(ms: number, precision: 1 | 2 = 1): string {
  const durationMs = Number.isFinite(ms) ? Math.max(0, ms) : 0;
  const hours = Math.floor(durationMs / 3_600_000);
  const minutes = Math.floor(durationMs / 60_000) % 60;
  const unitsPerSecond = 10 ** precision;
  const seconds = Math.floor(durationMs % 60_000 * unitsPerSecond / 1000) / unitsPerSecond;
  return `${hours ? `${hours}h ` : ''}${hours || minutes ? `${minutes}m ` : ''}${seconds.toFixed(precision)}s`;
}

export function formatRunningDuration(
  startedAt: number | string | null | undefined,
  nowMs: number
): string {
  const startMs = typeof startedAt === 'string' ? Date.parse(startedAt) : startedAt;
  return formatElapsedDuration(startMs == null ? 0 : nowMs - startMs);
}
