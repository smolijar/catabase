import type { QueryPlan, RunReview } from './executionReview';
import { invoke } from '@tauri-apps/api/core';
import type { UpdaterStatus, UpdateCheck, UpdateRelease } from './appUpdates';
import type { ExplainRequest, ExplainResult, ShareExplainRequest } from './explain';
import type { DiagnosticReport } from './diagnostics';
import type { ExportFileRequest } from './export';
import type {
  AppError,
  ApplyUpdatesResult,
  CancelResult,
  ColumnMeta,
  CommitMode,
  ConnectionFields,
  ConnectionInput,
  ConnectionRecord,
  ConnectionStats,
  EditContext,
  HistoryEntry,
  HistoryPage,
  HistoryStats,
  HistoryStorageStats,
  ForeignKeyLookup,
  ForeignKeyValues,
  QueryExecution,
  QueryResult,
  ResultLimits,
  RowKey,
  RowUpdate,
  RowUpdatePreview,
  SchemaSnapshot,
  SchemaTree,
  Settings,
  StatementRange,
  TxStatus
} from './types';

export const api = {
  diagnosticsReport: (currentSession = false) => invoke<DiagnosticReport>('diagnostics_report', { currentSession }),
  acknowledgeDiagnostics: (id: string) => invoke<void>('acknowledge_diagnostics', { id }),
  openDiagnosticIssue: (title: string, body: string) => invoke<void>('open_diagnostic_issue', { title, body }),
  updaterStatus: () => invoke<UpdaterStatus>('updater_status'),
  checkForUpdate: () => invoke<UpdateCheck>('check_for_update'),
  updateChangelog: (version: string) => invoke<UpdateRelease[]>('update_changelog', { version }),
  installUpdate: (version: string) => invoke<void>('install_update', { version }),
  openReleases: () => invoke<void>('open_releases'),
  openReleaseLink: (url: string) => invoke<void>('open_release_link', { url }),
  listConnections: () => invoke<ConnectionRecord[]>('list_connections'),
  saveConnection: (input: ConnectionInput) => invoke<ConnectionRecord>('save_connection', { input }),
  duplicateConnection: (id: string) => invoke<ConnectionRecord>('duplicate_connection', { id }),
  deleteConnection: (id: string) => invoke<void>('delete_connection', { id }),
  activateConnection: (id: string) => invoke<ConnectionRecord>('activate_connection', { id }),
  disconnectConnection: (id: string) => invoke<void>('disconnect_connection', { id }),
  testConnection: (input: ConnectionInput) => invoke<void>('test_connection', { input }),
  parseConnectionUrl: (input: string) => invoke<ConnectionFields>('parse_connection_url', { input }),
  buildConnectionUrl: (fields: ConnectionFields) => invoke<string>('build_connection_url', { fields }),
  getSettings: () => invoke<Settings>('get_settings'),
  setCommitMode: (mode: CommitMode) => invoke<CommitMode>('set_commit_mode', { mode }),
  setAutoRollbackFailedTransactions: (enabled: boolean) => invoke<boolean>('set_auto_rollback_failed_transactions', { enabled }),
  setPoolSize: (poolSize: number) => invoke<number>('set_pool_size', { poolSize }),
  setResultLimits: (limits: ResultLimits) => invoke<ResultLimits>('set_result_limits', { limits }),
  splitSql: (sql: string, editorBoundaries = true) => invoke<StatementRange[]>('split_sql', { sql, editorBoundaries }),
  reviewQuery: (sql: string) => invoke<RunReview>('review_query', { sql }),
  executeQuery: (sql: string, queryToken: string, offset = 0, pageSize?: number, connectionId?: string, readOnlyReplay = false, captureBatchResults = false, reviewedPlan?: QueryPlan) =>
    invoke<QueryExecution>('execute_query', { sql, queryToken, offset, pageSize, connectionId, readOnlyReplay, captureBatchResults, reviewedPlan }),
  countResultRows: (sql: string, queryToken: string, connectionId: string, historyEntryId?: number) =>
    invoke<QueryExecution>('execute_query', { sql, queryToken, offset: 0, connectionId, countRows: { historyEntryId } }),
  explainQuery: (request: ExplainRequest) => invoke<ExplainResult>('explain_query', { request }),
  shareExplain: (request: ShareExplainRequest) => invoke<{ url: string }>('share_explain', { request }),
  openExplainLink: (url: string) => invoke<void>('open_explain_link', { url }),
  previewRowUpdates: (updates: RowUpdate[], columns: ColumnMeta[], key: RowKey | null, context: EditContext) =>
    invoke<RowUpdatePreview>('preview_row_updates', { updates, columns, key, context }),
  applyRowUpdates: (connectionId: string, queryToken: string, updates: RowUpdate[], preview: RowUpdatePreview) =>
    invoke<ApplyUpdatesResult>('apply_row_updates', { connectionId, queryToken, updates, preview }),
  cancelQuery: (queryToken: string) => invoke<CancelResult>('cancel_query', { queryToken }),
  connectionStats: (connectionId?: string) => invoke<ConnectionStats | null>('connection_stats', { connectionId }),
  txStatus: () => invoke<TxStatus>('tx_status'),
  txCommit: () => invoke<TxStatus>('tx_commit'),
  txRollback: () => invoke<TxStatus>('tx_rollback'),
  introspectSchema: (connectionId?: string) => invoke<SchemaTree>('introspect_schema', { connectionId }),
  loadSchemaSnapshot: (connectionId: string) => invoke<SchemaSnapshot | null>('load_schema_snapshot', { connectionId }),
  foreignKeyValues: (connectionId: string, queryToken: string, request: ForeignKeyLookup) =>
    invoke<ForeignKeyValues>('foreign_key_values', { connectionId, queryToken, request }),
  getDdl: (schema: string, name: string, connectionId?: string) => invoke<string>('get_ddl', { schema, name, connectionId }),
  historyPage: (search: string | null, offset = 0, limit = 50) =>
    invoke<HistoryPage>('history_page', { search, offset, limit }),
  historyTransactionPage: (id: string, offset = 0, limit = 50) =>
    invoke<HistoryPage>('history_transaction_page', { id, offset, limit }),
  historyEntries: (ids: number[]) => invoke<HistoryEntry[]>('history_entries', { ids }),
  historyStats: () => invoke<HistoryStats>('history_stats'),
  historyStorageStats: () => invoke<HistoryStorageStats>('history_storage_stats'),
  historyGetResult: (id: number) => invoke<{ result: QueryResult | null }>('history_get_result', { id }),
  historySaveResult: (id: number, result: QueryResult) => invoke<HistoryEntry>('history_save_result', { id, result }),
  historyDelete: (id: number) => invoke<void>('history_delete', { id }),
  historyPurge: () => invoke<void>('history_purge'),
  saveDraft: (tabKind: string, content: string) => invoke<void>('save_draft', { tabKind, content }),
  loadDraft: (tabKind: string) => invoke<string | null>('load_draft', { tabKind }),
  enableExitGuard: () => invoke<void>('enable_exit_guard'),
  finishExit: () => invoke<void>('finish_exit'),
  exportFile: (fileId: string, request: ExportFileRequest) => invoke<void>('export_file', { fileId, request })
};

export function errorMessage(error: unknown): string {
  const appError = error as AppError | undefined;
  if (appError?.message) return appError.message;
  if (error instanceof Error) return error.message;
  return String(error);
}
