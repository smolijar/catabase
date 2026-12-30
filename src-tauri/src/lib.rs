#[cfg(test)]
mod auto_transaction_tests;
mod clipboard;
mod dalibo;
mod diagnostics;
mod explain;
mod export_file;
mod updater;

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use catabase_core::{
    ApplyUpdatesResult, BatchStatement, ColumnMeta, CommandTimings, CommitMode, ConnectionFields,
    ConnectionInput, ConnectionRecord, ConnectionStats, CoreError, DEFAULT_AUTO_LIMIT_ROWS,
    ForeignKeyLookup, ForeignKeyValues, HistoryPage, HistoryStats, HistoryStorageStats, PgClient,
    PgErrorInfo, PgPool, PooledPgClient, QueryCancellation, QueryPlan, QueryResult, QueryStage,
    ReflectionCache, ResultLimits, RowKey, RowUpdate, SchemaSnapshot, SchemaTree, Settings,
    SkippedHistorySnapshot, StatementHistory, StatementKind, StatementObserver, StatementRange,
    Storage, TransactionActivity, TransactionActivityTracker, build_connection_url as build_url,
    checkout_pool_client, classify_statement, connection_stats as load_connection_stats,
    create_pool, execute_on_client_observed, get_ddl_on_client as load_ddl,
    lookup_foreign_key_values as lookup_fk_values, parse_connection_url as parse_url,
    requires_transaction,
    row_updates::{EditContext, RowUpdatePreview},
    split_editor_statements, split_statements,
    sql::{result_count_sql, row_change_verb, transaction_activity_scope},
    test_connection as test_pg_connection, validate_transaction_sql,
};
use export_file::{ExportFile, ExportFileRequest};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, webview::PageLoadEvent};
use tauri_plugin_window_state::StateFlags;
use tokio::sync::{Mutex, RwLock};

struct AppState {
    storage: Storage,
    active: RwLock<Option<ConnectionRecord>>,
    pool: RwLock<Option<ActivePool>>,
    tx: Mutex<Option<TxSession>>,
    cancels: Mutex<HashMap<String, CancelEntry>>,
    exports: Mutex<HashMap<String, ExportFile>>,
    updates: updater::UpdateState,
    exit_guard_enabled: AtomicBool,
    exit_confirmed: AtomicBool,
}

#[derive(Clone)]
struct ActivePool {
    connection_id: String,
    connection_updated_at: String,
    pool_size: u32,
    pool: PgPool,
    reflection: Arc<ReflectionCache>,
}

struct TxSession {
    history_id: String,
    connection_id: String,
    client: PooledPgClient,
    ssl: bool,
    started_at: String,
    reflection: Arc<ReflectionCache>,
    automatic: bool,
    has_completed_statement: bool,
    activity: TransactionActivityTracker,
}

struct CancelEntry {
    started: bool,
    signal: Arc<QueryCancellation>,
    created_at: Instant,
}

impl CancelEntry {
    fn pending() -> Self {
        Self {
            started: false,
            signal: Arc::new(QueryCancellation::default()),
            created_at: Instant::now(),
        }
    }
}

struct QueryRun<'a> {
    history: &'a StatementHistory<'a>,
    active: &'a ConnectionRecord,
    pool: &'a PgPool,
    reflection: &'a ReflectionCache,
    ssl: bool,
    sql: &'a str,
    query_token: &'a str,
    offset: usize,
    page_size: Option<usize>,
    read_only_replay: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
enum ConnectionFailure {
    Connect,
    Closed,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AppError {
    message: String,
    severity: Option<String>,
    detail: Option<String>,
    hint: Option<String>,
    code: Option<String>,
    position: Option<usize>,
    connection_failure: Option<ConnectionFailure>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    statements: Vec<BatchStatement>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    progress: Vec<diagnostics::QueryProgressStep>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TxStatus {
    active: bool,
    automatic: bool,
    started_at: Option<String>,
    transaction_id: Option<String>,
    row_activity: Option<TransactionActivity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completion: Option<TxCompletion>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum CommitOutcome {
    Pending,
    Committed,
    RolledBack,
    Interrupted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TxCompletion {
    id: String,
    outcome: CommitOutcome,
    #[serde(default)]
    auto_rolled_back: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CommitFeedback {
    outcome: CommitOutcome,
    transaction_id: Option<String>,
    affected_rows: Option<usize>,
    row_verb: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QueryExecution {
    #[serde(flatten)]
    result: QueryResult,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    progress: Vec<diagnostics::QueryProgressStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit_feedback: Option<CommitFeedback>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    history_entry_ids: Vec<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped_history_snapshot: Option<SkippedHistorySnapshot>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    statements: Vec<BatchStatement>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    batch_statements_replayable: bool,
}

impl From<QueryResult> for QueryExecution {
    fn from(result: QueryResult) -> Self {
        Self {
            result,
            progress: Vec::new(),
            commit_feedback: None,
            history_entry_ids: Vec::new(),
            skipped_history_snapshot: None,
            statements: Vec::new(),
            batch_statements_replayable: false,
        }
    }
}

impl QueryExecution {
    fn with_commit_feedback(
        result: QueryResult,
        outcome: CommitOutcome,
        transaction_id: Option<String>,
        row_verb: Option<&'static str>,
    ) -> Self {
        let affected_rows = row_verb.map(|_| result.row_count);
        Self {
            commit_feedback: Some(CommitFeedback {
                outcome,
                transaction_id,
                affected_rows,
                row_verb,
            }),
            ..result.into()
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppliedRows {
    #[serde(flatten)]
    result: ApplyUpdatesResult,
    commit_feedback: CommitFeedback,
}

impl AppliedRows {
    fn new(
        result: ApplyUpdatesResult,
        outcome: CommitOutcome,
        transaction_id: Option<String>,
    ) -> Self {
        let affected_rows = Some(result.updated_rows + result.inserted_rows + result.deleted_rows);
        let verb = match (
            result.updated_rows,
            result.inserted_rows,
            result.deleted_rows,
        ) {
            (_, 0, 0) => "updated",
            (0, _, 0) => "inserted",
            (0, 0, _) => "deleted",
            _ => "affected",
        };
        Self {
            result,
            commit_feedback: CommitFeedback {
                outcome,
                transaction_id,
                affected_rows,
                row_verb: Some(verb),
            },
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelResult {
    cancelled: bool,
    message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryResult {
    result: Option<serde_json::Value>,
}

impl From<CoreError> for AppError {
    fn from(error: CoreError) -> Self {
        let connection_failure = match &error {
            CoreError::PostgresConnect(_) => Some(ConnectionFailure::Connect),
            CoreError::Postgres(error)
                if error.is_closed()
                    || std::error::Error::source(error)
                        .is_some_and(|cause| cause.is::<std::io::Error>()) =>
            {
                Some(ConnectionFailure::Closed)
            }
            _ => None,
        };
        if let Some(PgErrorInfo {
            message,
            severity,
            detail,
            hint,
            code,
            position,
        }) = error.pg_info()
        {
            return Self {
                message,
                severity,
                detail,
                hint,
                code,
                position,
                connection_failure,
                statements: Vec::new(),
                progress: Vec::new(),
            };
        }

        Self {
            message: error.to_string(),
            severity: None,
            detail: None,
            hint: None,
            code: None,
            position: None,
            connection_failure,
            statements: Vec::new(),
            progress: Vec::new(),
        }
    }
}

impl From<std::io::Error> for AppError {
    fn from(error: std::io::Error) -> Self {
        CoreError::from(error).into()
    }
}

#[tauri::command]
async fn list_connections(state: State<'_, AppState>) -> Result<Vec<ConnectionRecord>, AppError> {
    state.storage.list_connections().map_err(Into::into)
}

#[tauri::command]
async fn save_connection(
    app: AppHandle,
    state: State<'_, AppState>,
    input: ConnectionInput,
) -> Result<ConnectionRecord, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let _tx_guard = ensure_no_transaction(&state).await?;
    let record = state
        .storage
        .save_connection(input)
        .map_err(AppError::from)?;
    refresh_active(&state).await?;
    reset_pool(&state).await;
    emit_pool_reset(&app);
    Ok(record)
}

#[tauri::command]
async fn duplicate_connection(
    state: State<'_, AppState>,
    id: String,
) -> Result<ConnectionRecord, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    // A duplicate is inactive configuration only. The existing pool, checked-out
    // transaction and active connection must not be reset by creating it.
    state.storage.duplicate_connection(&id).map_err(Into::into)
}

#[tauri::command]
async fn delete_connection(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let _tx_guard = ensure_no_transaction(&state).await?;
    state
        .storage
        .delete_connection(&id)
        .map_err(AppError::from)?;
    refresh_active(&state).await?;
    reset_pool(&state).await;
    emit_pool_reset(&app);
    Ok(())
}

#[tauri::command]
async fn activate_connection(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<ConnectionRecord, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let _tx_guard = ensure_no_transaction(&state).await?;
    let record = state
        .storage
        .activate_connection(&id)
        .map_err(AppError::from)?;
    *state.active.write().await = Some(record.clone());
    reset_pool(&state).await;
    emit_pool_reset(&app);
    Ok(record)
}

#[tauri::command]
async fn disconnect_connection(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), AppError> {
    let _workspace = state.updates.workspace_operation()?;
    // Serialize against a new operation starting. Refuse active work rather than
    // silently ending a transaction or abandoning a possible write.
    let operations = state.cancels.lock().await;
    if operations.values().any(|entry| entry.started) {
        return Err(
            CoreError::message("Cancel the running operation before disconnecting.").into(),
        );
    }
    let tx = state.tx.try_lock().map_err(|_| {
        CoreError::message("Connection is busy. Try disconnecting again once it is idle.")
    })?;
    if tx
        .as_ref()
        .is_some_and(|session| session.connection_id == id)
    {
        return Err(CoreError::message(
            "Commit or roll back the open transaction before disconnecting.",
        )
        .into());
    }
    let mut pool = state.pool.try_write().map_err(|_| {
        CoreError::message(
            "Connection setup is in progress. Try disconnecting again once it finishes.",
        )
    })?;
    state.storage.deactivate_connection(&id)?;
    let mut active = state.active.write().await;
    if active
        .as_ref()
        .is_some_and(|connection| connection.id == id)
    {
        *active = None;
    }
    if pool.as_ref().is_some_and(|pool| pool.connection_id == id)
        && let Some(pool) = pool.take()
    {
        pool.pool.close();
    }
    drop(active);
    drop(pool);
    drop(tx);
    drop(operations);
    emit_pool_reset(&app);
    Ok(())
}

#[tauri::command]
async fn test_connection(
    state: State<'_, AppState>,
    input: ConnectionInput,
) -> Result<(), AppError> {
    let _workspace = state.updates.workspace_operation()?;
    test_pg_connection(&ConnectionFields::from(&input))
        .await
        .map_err(Into::into)
}

#[tauri::command]
async fn parse_connection_url(input: String) -> Result<ConnectionFields, AppError> {
    parse_url(&input).map_err(Into::into)
}

#[tauri::command]
async fn build_connection_url(fields: ConnectionFields) -> Result<String, AppError> {
    build_url(&fields).map_err(Into::into)
}

#[tauri::command]
async fn get_settings(state: State<'_, AppState>) -> Result<Settings, AppError> {
    state.storage.get_settings().map_err(Into::into)
}

#[tauri::command]
async fn set_result_limits(
    state: State<'_, AppState>,
    limits: ResultLimits,
) -> Result<ResultLimits, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    state.storage.set_result_limits(limits).map_err(Into::into)
}

#[tauri::command]
async fn set_commit_mode(
    state: State<'_, AppState>,
    mode: CommitMode,
) -> Result<CommitMode, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    // Changing the policy only affects later executions. It must never commit
    // or roll back the transaction that is already open.
    let _tx = state.tx.lock().await;
    state.storage.set_commit_mode(mode)?;
    Ok(mode)
}

#[tauri::command]
async fn set_auto_rollback_failed_transactions(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<bool, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    state
        .storage
        .set_auto_rollback_failed_transactions(enabled)?;
    Ok(enabled)
}

#[tauri::command]
async fn set_pool_size(
    app: AppHandle,
    state: State<'_, AppState>,
    pool_size: u32,
) -> Result<u32, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let _tx_guard = ensure_no_transaction(&state).await?;
    let normalized = state
        .storage
        .set_pool_size(pool_size)
        .map_err(AppError::from)?;
    reset_pool(&state).await;
    emit_pool_reset(&app);
    Ok(normalized)
}

#[tauri::command]
async fn split_sql(
    sql: String,
    editor_boundaries: Option<bool>,
) -> Result<Vec<StatementRange>, AppError> {
    let ranges = if editor_boundaries.unwrap_or(true) {
        split_editor_statements(&sql)
    } else {
        split_statements(&sql)
    };
    Ok(ranges
        .into_iter()
        .map(|range| editor_statement_range(&sql, range))
        .collect())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunReview {
    plan: QueryPlan,
    statements: Vec<String>,
}

#[tauri::command]
async fn review_query(state: State<'_, AppState>, sql: String) -> Result<RunReview, AppError> {
    let tx = state.tx.lock().await;
    let settings = state.storage.get_settings()?;
    let limits = settings.result_limits;
    let page_size = limits
        .auto_limit_enabled
        .then_some(limits.auto_limit_rows as usize);
    let statements = split_statements(&sql);
    let plan = QueryPlan::new(
        &sql,
        &statements,
        settings.commit_mode,
        tx.as_ref().map(|t| t.history_id.as_str()),
        page_size,
    )?;
    if statements.len() == 1 {
        return Ok(RunReview {
            plan,
            statements: vec![sql],
        });
    }
    let statements = statements
        .into_iter()
        .map(|s| {
            if plan.runs_separately()
                && let Some(limited) =
                    page_size.and_then(|size| catabase_core::sql::auto_limit_sql(&s.text, 0, size))
            {
                return limited;
            }
            s.text
        })
        .collect();
    Ok(RunReview { plan, statements })
}

fn editor_statement_range(sql: &str, range: StatementRange) -> StatementRange {
    // Monaco offsets are UTF-16 units.
    StatementRange {
        start: sql[..range.start].encode_utf16().count(),
        end: sql[..range.end].encode_utf16().count(),
        text: range.text,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CountRowsRequest {
    history_entry_id: Option<i64>,
}

#[tauri::command]
#[allow(clippy::too_many_arguments)] // Tauri command arguments are the public IPC shape.
async fn execute_query(
    app: AppHandle,
    state: State<'_, AppState>,
    sql: String,
    query_token: String,
    offset: u32,
    page_size: Option<u32>,
    connection_id: Option<String>,
    read_only_replay: Option<bool>,
    capture_batch_results: Option<bool>,
    count_rows: Option<CountRowsRequest>,
    reviewed_plan: Option<QueryPlan>,
) -> Result<QueryExecution, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let sql = if count_rows.is_some() {
        result_count_sql(&sql).ok_or_else(|| {
            CoreError::message(
                "Counting requires one read-only query eligible for automatic paging.",
            )
        })?
    } else {
        sql
    };
    // Capture connection/setup failures too. Statement observers replace this
    // context with the exact statement once execution begins.
    let _diagnostic_query = diagnostics::track_query(&app, &sql);
    let command_start = Instant::now();
    let diagnostic_observer =
        diagnostics::QueryObserver::new(&app).with_progress(&query_token, command_start);
    diagnostic_observer.progress(QueryStage::GettingConnection);
    let read_only_replay = count_rows.is_some() || read_only_replay.unwrap_or(false);
    // Load more and paged exports use an explicit batch size.
    let page_size = if count_rows.is_some() {
        None
    } else if read_only_replay {
        Some(page_size.unwrap_or(DEFAULT_AUTO_LIMIT_ROWS))
    } else {
        let limits = state.storage.result_limits()?;
        limits.auto_limit_enabled.then_some(limits.auto_limit_rows)
    };
    let cancellation = begin_operation(&state, &query_token).await;
    let outcome = async {
        let (active, pool) = cancellation
            .setup(async {
                let active = requested_connection(&state, connection_id.as_deref()).await?;
                ensure_transaction_connection(&state, &active.id).await?;
                let pool = active_pool(&state, &active).await?;
                Ok::<_, AppError>((active, pool))
            })
            .await?;
        let notify = |saved| notify_history(&app, saved);
        let history = StatementHistory::new(&state.storage, &active.id, &notify).with_observer(&diagnostic_observer);
        let history = if capture_batch_results.unwrap_or(false) { history.collect_batch_results() } else { history };
        let result = run_query_with_state(
            &app,
            &state,
            QueryRun {
                history: &history,
                active: &active,
                pool: &pool.pool,
                reflection: &pool.reflection,
                ssl: active.ssl,
                sql: &sql,
                query_token: &query_token,
                offset: offset as usize,
                page_size: page_size.map(|rows| rows as usize),
                read_only_replay,
            },
            reviewed_plan.as_ref(),
        )
        .await;

        let statements: Vec<_> = history.take_batch_results().into_iter()
            .map(|item| BatchStatement {
                statement: editor_statement_range(&sql, item.statement),
                ..item
            })
            .collect();
        match result {
            Ok(mut execution) => {
                execution.history_entry_ids = history.take_saved_ids();
                if statements.is_empty() {
                    execution.skipped_history_snapshot = history.last_skipped_snapshot();
                }
                execution.statements = statements;
                let mut history_ms = history.save_time_ms();
                if let Some(id) = count_rows.and_then(|request| request.history_entry_id)
                    && let Some(total) = execution.result.rows.first()
                        .and_then(|row| row.get("total_rows"))
                        .and_then(serde_json::Value::as_str)
                        .and_then(|value| value.parse::<i64>().ok())
                {
                    let save_started = Instant::now();
                    notify_history(&app, state.storage.save_history_total(id, &active.id, total));
                    history_ms += save_started.elapsed().as_secs_f64() * 1000.0;
                }
                let total_ms = command_start.elapsed().as_secs_f64() * 1000.0;
                if let Some(timings) = execution.result.timings.as_mut() {
                    timings.command = Some(CommandTimings {
                        setup_ms: (total_ms - timings.total_ms - history_ms).max(0.0),
                        history_ms,
                        total_ms,
                    });
                }
                Ok(execution)
            }
            Err(error) => {
                history.rejected(&sql, &error);
                let mut error = AppError::from(error);
                if let Some(position) = history.batch_error_position() {
                    error.position = position;
                }
                error.statements = statements;
                if error.code.as_deref() == Some("25001") && error.hint.is_none() {
                    error.hint = Some("Finish any open transaction, then run this statement by itself in Auto-commit.".into());
                }
                Err(error)
            }
        }
    }
    .await;
    state.cancels.lock().await.remove(&query_token);
    let mut execution = match outcome {
        Ok(execution) => execution,
        Err(mut error) => {
            error.progress = diagnostic_observer.into_steps();
            return Err(error);
        }
    };
    diagnostic_observer.progress(QueryStage::ReturningResults);
    if !read_only_replay {
        execution.progress = diagnostic_observer.into_steps();
    }
    if let Some(command) = execution
        .result
        .timings
        .as_mut()
        .and_then(|timings| timings.command.as_mut())
    {
        let total_ms = command_start.elapsed().as_secs_f64() * 1000.0;
        command.setup_ms += total_ms - command.total_ms;
        command.total_ms = total_ms;
    }
    Ok(execution)
}

#[tauri::command]
async fn preview_row_updates(
    updates: Vec<RowUpdate>,
    columns: Vec<ColumnMeta>,
    key: Option<RowKey>,
    context: EditContext,
) -> Result<RowUpdatePreview, AppError> {
    catabase_core::row_updates::preview_row_updates(&updates, &columns, key.as_ref(), context)
        .map_err(Into::into)
}

#[tauri::command]
async fn apply_row_updates(
    app: AppHandle,
    state: State<'_, AppState>,
    connection_id: String,
    query_token: String,
    updates: Vec<RowUpdate>,
    preview: RowUpdatePreview,
) -> Result<AppliedRows, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let cancellation = begin_operation(&state, &query_token).await;
    let outcome = async {
        let mut tx = cancellation
            .setup(async { Ok::<_, CoreError>(state.tx.lock().await) })
            .await?;
        let active = requested_connection(&state, Some(&connection_id)).await?;
        let mode = state.storage.get_settings()?.commit_mode;
        let reviewed = preview.validate(
            &EditContext {
                connection_id: active.id.clone(),
                connection_updated_at: active.updated_at.clone(),
                transaction_id: tx.as_ref().map(|session| session.history_id.clone()),
                commit_mode: mode,
            },
            &updates,
        )?;
        let notify = |saved| notify_history(&app, saved);
        let diagnostic_observer = diagnostics::QueryObserver::new(&app);
        let history = StatementHistory::new(&state.storage, &active.id, &notify)
            .with_observer(&diagnostic_observer);
        if active.options.read_only {
            return Err(CoreError::message(
                "Cell editing is disabled for this read-only connection.",
            )
            .into());
        }
        if tx.is_none() && mode.opens_transaction(true) {
            let pool = cancellation.setup(active_pool(&state, &active)).await?;
            let run = QueryRun {
                history: &history,
                active: &active,
                pool: &pool.pool,
                reflection: &pool.reflection,
                ssl: active.ssl,
                sql: "BEGIN",
                query_token: &query_token,
                offset: 0,
                page_size: Some(1),
                read_only_replay: false,
            };
            let (session, _) = begin_transaction_session(
                &state.storage,
                &run,
                "BEGIN",
                mode == CommitMode::Smart,
                &cancellation,
            )
            .await?;
            *tx = Some(session);
            let _ = app.emit("tx-changed", transaction_status(tx.as_ref()));
        }
        if let Some(session) = tx.as_mut() {
            check_transaction_connection(&session.connection_id, &active.id)?;
            let transaction_id = session.history_id.clone();
            history.set_transaction(Some(transaction_id.clone()));
            let before = session
                .activity
                .before_write(&session.client, session.ssl, &cancellation, false)
                .await;
            let result = match before {
                Ok(()) => {
                    cancellation
                        .run(
                            &session.client,
                            session.ssl,
                            reviewed.apply(
                                &session.client,
                                true,
                                cancellation.flag(),
                                Some(&history),
                            ),
                        )
                        .await
                }
                Err(error) => Err(error),
            };
            let counts = if result.is_ok() && !session.client.is_closed() {
                session
                    .activity
                    .after_write(&session.client, session.ssl, &cancellation)
                    .await
            } else {
                Ok(())
            };
            state.cancels.lock().await.remove(&query_token);
            if let Err(error) = &result {
                history.interrupted(error);
            }
            // A failed reviewed edit can have successful internal SAVEPOINT
            // commands. Only applied edits count as work in the transaction.
            session.has_completed_statement |= result.is_ok();
            let outcome =
                update_held_transaction(&app, &state, &mut tx, &history, &result, counts).await;
            result
                .map(|result| AppliedRows::new(result, outcome, Some(transaction_id)))
                .map_err(AppError::from)
        } else {
            // Hold the transaction-state lock so another request cannot begin a
            // manual transaction halfway through an independently committed batch.
            let pool = cancellation.setup(active_pool(&state, &active)).await?;
            let client = cancellation.setup(checkout_pool_client(&pool.pool)).await?;
            let history_id = state.storage.start_history_transaction("review")?;
            history.set_transaction(Some(history_id.clone()));
            let result = cancellation
                .run(
                    &client,
                    active.ssl,
                    reviewed.apply(&client, false, cancellation.flag(), Some(&history)),
                )
                .await;
            state.cancels.lock().await.remove(&query_token);
            if let Err(error) = &result {
                history.interrupted(error);
            }
            finish_history(
                &app,
                &state.storage,
                &history_id,
                if must_discard(&result) || client.is_closed() {
                    "interrupted"
                } else if result.is_ok() {
                    "finished"
                } else {
                    "rolledBack"
                },
            );
            release_client(client, &result);
            result
                .map(|result| AppliedRows::new(result, CommitOutcome::Committed, None))
                .map_err(AppError::from)
        }
    }
    .await;
    state.cancels.lock().await.remove(&query_token);
    outcome
}

#[tauri::command]
async fn cancel_query(
    state: State<'_, AppState>,
    query_token: String,
) -> Result<CancelResult, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let mut cancels = state.cancels.lock().await;
    prune_pending_cancels(&mut cancels);
    let entry = cancels
        .entry(query_token)
        .or_insert_with(CancelEntry::pending);
    // Never await network I/O while holding the shared registry. The query
    // owner sends cancellation and owns the bounded cleanup of its client.
    entry.signal.request();
    Ok(CancelResult {
        cancelled: true,
        message: "Cancellation requested.".to_string(),
    })
}

#[tauri::command]
async fn connection_stats(
    state: State<'_, AppState>,
    connection_id: Option<String>,
) -> Result<Option<ConnectionStats>, AppError> {
    let connection_id = match connection_id {
        Some(id) => Some(id),
        None => state
            .active
            .read()
            .await
            .as_ref()
            .map(|connection| connection.id.clone()),
    };
    let Some(connection_id) = connection_id else {
        return Ok(None);
    };
    let cached_pool = state.pool.read().await;
    Ok(cached_connection_stats(
        cached_pool.as_ref(),
        &connection_id,
    ))
}

fn cached_connection_stats(
    cached_pool: Option<&ActivePool>,
    connection_id: &str,
) -> Option<ConnectionStats> {
    // Reading the status bar must never create a pool or connect to another
    // saved database. A missing pool is unavailable, not a zero-usage sample.
    cached_pool
        .filter(|cached| cached.connection_id == connection_id)
        .map(|cached| load_connection_stats(&cached.pool))
}

#[tauri::command]
async fn tx_status(state: State<'_, AppState>) -> Result<TxStatus, AppError> {
    Ok(tx_status_inner(&state).await)
}

#[tauri::command]
async fn tx_commit(app: AppHandle, state: State<'_, AppState>) -> Result<TxStatus, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    finish_tx(&app, &state, "COMMIT").await
}

#[tauri::command]
async fn tx_rollback(app: AppHandle, state: State<'_, AppState>) -> Result<TxStatus, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    finish_tx(&app, &state, "ROLLBACK").await
}

#[tauri::command]
async fn introspect_schema(
    app: AppHandle,
    state: State<'_, AppState>,
    connection_id: Option<String>,
) -> Result<SchemaTree, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let active = requested_connection(&state, connection_id.as_deref()).await?;
    // Reflect uncommitted DDL on the held transaction client, without borrowing
    // its one-client pool or publishing private metadata to the shared cache.
    let mut tx = state.tx.lock().await;
    if let Some(session) = tx
        .as_ref()
        .filter(|session| session.connection_id == active.id)
    {
        let result = session.reflection.refresh(&session.client).await;
        if result.is_err() {
            let notify = |saved| notify_history(&app, saved);
            let history = StatementHistory::new(&state.storage, &active.id, &notify);
            history.set_transaction(Some(session.history_id.clone()));
            update_held_transaction(&app, &state, &mut tx, &history, &result, Ok(())).await;
        }
        return result.map_err(Into::into);
    }
    drop(tx);
    let pool = active_pool(&state, &active).await?;
    let client = checkout_pool_client(&pool.pool)
        .await
        .map_err(AppError::from)?;
    let tree = pool.reflection.refresh(&client).await?;
    if let Err(error) = state.storage.save_schema_snapshot(&active, &tree) {
        eprintln!("Could not cache schema: {error}");
    }
    Ok(tree)
}

#[tauri::command]
async fn load_schema_snapshot(
    state: State<'_, AppState>,
    connection_id: String,
) -> Result<Option<SchemaSnapshot>, AppError> {
    state
        .storage
        .schema_snapshot(&connection_id)
        .map_err(Into::into)
}

#[tauri::command]
async fn foreign_key_values(
    state: State<'_, AppState>,
    connection_id: String,
    query_token: String,
    request: ForeignKeyLookup,
) -> Result<ForeignKeyValues, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let cancelled = begin_operation(&state, &query_token).await;
    let outcome = async {
        let active = requested_connection(&state, Some(&connection_id)).await?;
        // An isolated connection cannot steal, mutate or abort the user's held
        // transaction, even with a one-client pool. Preview committed rows only.
        let pool = create_pool(&ConnectionFields::from(&active), 1)?;
        let client = cancelled.setup(checkout_pool_client(&pool)).await?;
        let outcome = cancelled.run(&client, active.ssl, async {
            if cancelled.flag().load(Ordering::Acquire) {
                return Err(CoreError::Cancelled("Foreign-key preview cancelled.".into()));
            }
            client.batch_execute("BEGIN READ ONLY; SET LOCAL statement_timeout = '5s'; SET LOCAL lock_timeout = '1s'").await?;
            lookup_fk_values(&client, &request).await
        }).await;
        // Late cancellation must never interrupt cleanup or another request.
        state.cancels.lock().await.remove(&query_token);
        if !must_discard(&outcome)
            && let Err(error) = bounded_rollback(&client).await
        {
            drop(PooledPgClient::take(client));
            return Err(AppError::from(error));
        }
        // This preview owns an isolated connection, not the workspace pool.
        drop(PooledPgClient::take(client));
        outcome.map_err(AppError::from)
    }.await;
    state.cancels.lock().await.remove(&query_token);
    outcome
}

#[tauri::command]
async fn get_ddl(
    state: State<'_, AppState>,
    schema: String,
    name: String,
    connection_id: Option<String>,
) -> Result<String, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let active = requested_connection(&state, connection_id.as_deref()).await?;
    let pool = active_pool(&state, &active).await?;
    let client = checkout_pool_client(&pool.pool)
        .await
        .map_err(AppError::from)?;
    load_ddl(&client, &schema, &name).await.map_err(Into::into)
}

#[tauri::command]
async fn history_page(
    state: State<'_, AppState>,
    search: Option<String>,
    offset: u32,
    limit: u32,
) -> Result<HistoryPage, AppError> {
    state
        .storage
        .history_page(search, offset, limit)
        .map_err(Into::into)
}

#[tauri::command]
async fn history_transaction_page(
    state: State<'_, AppState>,
    id: String,
    offset: u32,
    limit: u32,
) -> Result<HistoryPage, AppError> {
    state
        .storage
        .history_transaction_page(&id, offset, limit)
        .map_err(Into::into)
}

#[tauri::command]
async fn history_entries(
    state: State<'_, AppState>,
    ids: Vec<i64>,
) -> Result<Vec<catabase_core::HistoryEntry>, AppError> {
    state.storage.history_entries(&ids).map_err(Into::into)
}

#[tauri::command]
async fn history_stats(state: State<'_, AppState>) -> Result<HistoryStats, AppError> {
    state.storage.history_stats().map_err(Into::into)
}

#[tauri::command]
async fn history_storage_stats(
    state: State<'_, AppState>,
) -> Result<HistoryStorageStats, AppError> {
    state.storage.history_storage_stats().map_err(Into::into)
}

#[tauri::command]
async fn history_get_result(
    state: State<'_, AppState>,
    id: i64,
) -> Result<HistoryResult, AppError> {
    state
        .storage
        .history_result(id)
        .map(|result| HistoryResult { result })
        .map_err(Into::into)
}

#[tauri::command]
async fn history_save_result(
    state: State<'_, AppState>,
    id: i64,
    result: QueryResult,
) -> Result<catabase_core::HistoryEntry, AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let storage = state.storage.clone();
    tauri::async_runtime::spawn_blocking(move || storage.save_history_result(id, &result))
        .await
        .map_err(|error| CoreError::message(error.to_string()))?
        .map_err(Into::into)
}

#[tauri::command]
async fn history_delete(state: State<'_, AppState>, id: i64) -> Result<(), AppError> {
    let _workspace = state.updates.workspace_operation()?;
    state.storage.history_delete(id).map_err(Into::into)
}

#[tauri::command]
async fn history_purge(state: State<'_, AppState>) -> Result<(), AppError> {
    let _workspace = state.updates.workspace_operation()?;
    state.storage.history_purge().map_err(Into::into)
}

#[tauri::command]
async fn save_draft(
    state: State<'_, AppState>,
    tab_kind: String,
    content: String,
) -> Result<(), AppError> {
    let _workspace = state.updates.workspace_operation()?;
    state
        .storage
        .save_draft(&tab_kind, &content)
        .map_err(Into::into)
}

#[tauri::command]
async fn load_draft(
    state: State<'_, AppState>,
    tab_kind: String,
) -> Result<Option<String>, AppError> {
    state.storage.load_draft(&tab_kind).map_err(Into::into)
}

#[tauri::command]
fn enable_exit_guard(state: State<'_, AppState>) {
    state.exit_guard_enabled.store(true, Ordering::Release);
}

#[tauri::command]
fn finish_exit(app: AppHandle, state: State<'_, AppState>) {
    if state.updates.is_installing() {
        return;
    }
    state.exit_confirmed.store(true, Ordering::Release);
    app.exit(0);
}

#[tauri::command]
async fn export_file(
    state: State<'_, AppState>,
    file_id: String,
    request: ExportFileRequest,
) -> Result<(), AppError> {
    let _workspace = state.updates.workspace_operation()?;
    let mut exports = state.exports.lock().await;
    match request {
        ExportFileRequest::Open { path } => {
            if exports.contains_key(&file_id) {
                return Err(CoreError::message("This export file is already open.").into());
            }
            exports.insert(file_id, ExportFile::open(path)?);
        }
        ExportFileRequest::Append { content } => {
            let file = exports
                .get_mut(&file_id)
                .ok_or_else(|| CoreError::message("This export file has closed."))?;
            file.append(&content).await?;
        }
        ExportFileRequest::Finish => {
            let file = exports
                .remove(&file_id)
                .ok_or_else(|| CoreError::message("This export file has closed."))?;
            file.finish().await?;
        }
        ExportFileRequest::Discard => {
            exports.remove(&file_id);
        }
    }
    Ok(())
}

fn emit_pool_reset(app: &AppHandle) {
    let _ = app.emit("pool-reset", ());
}

fn notify_history(app: &AppHandle, saved: Result<(), CoreError>) {
    match saved {
        Ok(()) => {
            let _ = app.emit("history-changed", ());
        }
        Err(error) => {
            // SQL may already have committed. Never report a history-write
            // failure as a query failure, which could encourage a duplicate write.
            let _ = app.emit(
                "history-error",
                format!("SQL execution was not undone, but history could not be saved: {error}"),
            );
        }
    }
}

fn finish_history(app: &AppHandle, storage: &Storage, id: &str, status: &str) {
    notify_history(app, storage.finish_history_transaction(id, status));
}

/// The caller holds the transaction-state lock until this session is installed
/// and the requested statement has run. Keep the same cancellation signal for
/// BEGIN and the statement; a cancellation between them must not be lost.
async fn begin_transaction_session(
    storage: &Storage,
    run: &QueryRun<'_>,
    sql: &str,
    automatic: bool,
    cancellation: &QueryCancellation,
) -> Result<(TxSession, QueryResult), CoreError> {
    let client = cancellation.setup(checkout_pool_client(run.pool)).await?;
    run.history.progress(QueryStage::StartingTransaction);
    let reflection = Arc::new(ReflectionCache::default());
    let history_id =
        storage.start_history_transaction(if automatic { "auto" } else { "manual" })?;
    run.history.set_transaction(Some(history_id.clone()));
    let result = cancellation
        .run(
            &client,
            run.ssl,
            execute_on_client_observed(
                &client,
                sql,
                0,
                1,
                Some(cancellation.flag()),
                &reflection,
                Some(run.history),
            ),
        )
        .await;
    match result {
        Ok(result) => Ok((
            TxSession {
                history_id,
                connection_id: run.active.id.clone(),
                client,
                ssl: run.ssl,
                started_at: chrono::Utc::now().to_rfc3339(),
                reflection,
                automatic,
                has_completed_statement: false,
                activity: TransactionActivityTracker::default(),
            },
            result,
        )),
        Err(error) => {
            run.history.interrupted(&error);
            run.history.finish_transaction("interrupted");
            // BEGIN may have reached PostgreSQL even if its response was lost.
            // Closing the transport rolls back; recycling it would leak a tx.
            drop(PooledPgClient::take(client));
            Err(error)
        }
    }
}

/// Called with the tx lock held. A mode change only controls whether to open a
/// new session; it never replaces or finishes an existing session.
async fn maybe_begin_transaction(
    storage: &Storage,
    tx: &mut Option<TxSession>,
    run: &QueryRun<'_>,
    cancellation: &QueryCancellation,
    needs_transaction: bool,
) -> Result<bool, CoreError> {
    if tx.is_some() {
        return Ok(false);
    }
    let mode = storage.get_settings()?.commit_mode;
    if !mode.opens_transaction(needs_transaction) {
        return Ok(false);
    }
    let (session, _) = begin_transaction_session(
        storage,
        run,
        "BEGIN",
        mode == CommitMode::Smart,
        cancellation,
    )
    .await?;
    *tx = Some(session);
    Ok(true)
}

async fn run_query_with_state(
    app: &AppHandle,
    state: &State<'_, AppState>,
    run: QueryRun<'_>,
    reviewed_plan: Option<&QueryPlan>,
) -> Result<QueryExecution, CoreError> {
    validate_transaction_sql(run.sql)?;
    if run.read_only_replay {
        return execute_read_only_replay(state, &run)
            .await
            .map(QueryExecution::from);
    }
    let cancellation = register_cancel(state, run.query_token).await;
    match classify_statement(run.sql) {
        StatementKind::TxBegin => {
            let mut tx = cancellation
                .setup(async { Ok::<_, CoreError>(state.tx.lock().await) })
                .await?;
            if let Some(session) = tx.as_ref() {
                run.history
                    .set_transaction(Some(session.history_id.clone()));
                return Err(CoreError::message("Transaction already active"));
            }

            let (session, result) =
                begin_transaction_session(&state.storage, &run, run.sql, false, &cancellation)
                    .await?;
            *tx = Some(session);
            drop(tx);
            let _ = app.emit("tx-changed", tx_status_inner(state).await);
            Ok(result.into())
        }
        StatementKind::TxCommit | StatementKind::TxRollback => {
            let (result, completion) = finish_tx_with_sql(
                app,
                state,
                run.sql,
                run.query_token,
                &run.active.id,
                run.history,
            )
            .await?;
            Ok(QueryExecution::with_commit_feedback(
                result,
                completion.outcome,
                Some(completion.id),
                None,
            ))
        }
        _ => {
            let statements = split_statements(run.sql);
            let statement_count = statements.len();
            if statement_count == 0 {
                return Err(CoreError::message("No query to execute."));
            }
            let needs_transaction = requires_transaction(run.sql);
            // Serialize the routing decision with BEGIN/COMMIT and reviewed
            // writes, including the standalone path. A concurrent request must
            // not slip outside a transaction that has just been opened.
            let mut tx = cancellation
                .setup(async { Ok::<_, CoreError>(state.tx.lock().await) })
                .await?;
            let plan = QueryPlan::new(
                run.sql,
                &statements,
                state.storage.get_settings()?.commit_mode,
                tx.as_ref().map(|t| t.history_id.as_str()),
                run.page_size,
            )?;
            plan.check_review(reviewed_plan)?;
            let independent = plan.runs_separately();
            if !independent
                && maybe_begin_transaction(
                    &state.storage,
                    &mut tx,
                    &run,
                    &cancellation,
                    needs_transaction,
                )
                .await?
            {
                // Show the transaction while the first statement is executing,
                // without trying to acquire the lock we already hold.
                let _ = app.emit("tx-changed", transaction_status(tx.as_ref()));
            }
            if let Some(session) = tx.as_mut() {
                check_transaction_connection(&session.connection_id, &run.active.id)?;
                let transaction_id = session.history_id.clone();
                run.history.set_transaction(Some(transaction_id.clone()));
                let (may_write, sets_transaction) = if needs_transaction {
                    transaction_activity_scope(run.sql)
                } else {
                    (false, false)
                };
                let before = if may_write {
                    session
                        .activity
                        .before_write(
                            &session.client,
                            session.ssl,
                            &cancellation,
                            sets_transaction,
                        )
                        .await
                } else {
                    Ok(())
                };
                let result = match before {
                    Ok(()) => session.execute_query(&run, &cancellation).await,
                    Err(error) => Err(error),
                };
                let counts = if may_write && result.is_ok() && !session.client.is_closed() {
                    session
                        .activity
                        .after_write(&session.client, session.ssl, &cancellation)
                        .await
                } else {
                    Ok(())
                };
                let outcome =
                    update_held_transaction(app, state, &mut tx, run.history, &result, counts)
                        .await;
                return result.map(|result| {
                    if needs_transaction {
                        QueryExecution::with_commit_feedback(
                            result,
                            outcome,
                            Some(transaction_id),
                            row_change_verb(run.sql),
                        )
                    } else {
                        result.into()
                    }
                });
            }

            let client = cancellation.setup(checkout_pool_client(run.pool)).await?;
            let batch_id = if statement_count > 1 {
                Some(state.storage.start_history_transaction("batch")?)
            } else {
                None
            };
            run.history.set_transaction(batch_id.clone());
            let separate_batch = independent && statement_count > 1;
            let result = if separate_batch {
                let result = cancellation
                    .run(
                        &client,
                        run.ssl,
                        catabase_core::pg::execute_separately(
                            &client,
                            run.sql,
                            run.offset,
                            run.page_size,
                            Some(cancellation.flag()),
                            run.reflection,
                            run.history,
                        ),
                    )
                    .await;
                if let Err(error) = &result {
                    run.history.interrupted(error);
                }
                result
            } else {
                execute_with_cancel(&run, &client, run.reflection, run.ssl, &cancellation).await
            };
            if let Some(id) = batch_id {
                finish_history(
                    app,
                    &state.storage,
                    &id,
                    if must_discard(&result) || client.is_closed() {
                        "interrupted"
                    } else if result.is_ok() {
                        "finished"
                    } else if separate_batch {
                        "stopped"
                    } else {
                        "rolledBack"
                    },
                );
            }
            release_client(client, &result);
            result.map(|result| {
                let mut execution = if needs_transaction {
                    QueryExecution::with_commit_feedback(
                        result,
                        CommitOutcome::Committed,
                        None,
                        row_change_verb(run.sql),
                    )
                } else {
                    result.into()
                };
                // Only statements from a read-only batch run outside a held
                // transaction can be counted separately from the other statements.
                execution.batch_statements_replayable = statement_count > 1 && !needs_transaction;
                execution
            })
        }
    }
}

fn validate_replay_sql(sql: &str) -> Result<(), CoreError> {
    if split_statements(sql).len() != 1
        || classify_statement(sql) != StatementKind::SelectLike
        || requires_transaction(sql)
    {
        return Err(CoreError::message(
            "Paging, counting and export can only replay one read-only query. Run this SQL explicitly instead.",
        ));
    }
    Ok(())
}

async fn execute_read_only_replay(
    state: &State<'_, AppState>,
    run: &QueryRun<'_>,
) -> Result<QueryResult, CoreError> {
    validate_replay_sql(run.sql)?;
    let cancelled = register_cancel(state, run.query_token).await;
    let tx = cancelled
        .setup(async { Ok::<_, CoreError>(state.tx.lock().await) })
        .await?;
    if tx.is_some() {
        return Err(CoreError::message(
            "Commit or roll back the open transaction before re-running a query for paging, counting or export. You can still save the loaded rows.",
        ));
    }
    let client = cancelled.setup(checkout_pool_client(run.pool)).await?;
    // Enforce read-only in PostgreSQL itself: a SELECT-like WITH statement may
    // contain INSERT/UPDATE/DELETE, which a lexical prefix check cannot detect.
    let result = cancelled
        .run(&client, run.ssl, async {
            run.history.progress(QueryStage::StartingTransaction);
            let begin = client.batch_execute("BEGIN READ ONLY").await;
            match begin {
                Ok(()) if cancelled.flag().load(Ordering::Acquire) => Err(CoreError::Cancelled(
                    "Replay cancelled before execution.".into(),
                )),
                Ok(()) => {
                    execute_on_client_observed(
                        &client,
                        run.sql,
                        run.offset,
                        run.page_size,
                        Some(cancelled.flag()),
                        run.reflection,
                        Some(run.history),
                    )
                    .await
                }
                Err(error) => Err(error.into()),
            }
        })
        .await;
    // No sender remains in flight after run() returns successfully. On timeout
    // close the transport instead of trying ROLLBACK over a stalled connection.
    state.cancels.lock().await.remove(run.query_token);
    if must_discard(&result) {
        drop(PooledPgClient::take(client));
        return result;
    }
    if let Err(error) = bounded_rollback(&client).await {
        drop(PooledPgClient::take(client));
        return Err(error);
    }
    drop(tx);
    result
}

impl TxSession {
    async fn execute_query(
        &mut self,
        run: &QueryRun<'_>,
        cancellation: &QueryCancellation,
    ) -> Result<QueryResult, CoreError> {
        // An automatic BEGIN can share the observer with this query. Only
        // count user statements, including earlier successes in a failed batch.
        let completed_before = run.history.successful_statements();
        let result =
            execute_with_cancel(run, &self.client, &self.reflection, self.ssl, cancellation).await;
        self.has_completed_statement |= run.history.successful_statements() > completed_before;
        result
    }
}

async fn execute_with_cancel(
    run: &QueryRun<'_>,
    client: &PgClient,
    reflection: &ReflectionCache,
    ssl: bool,
    cancelled: &QueryCancellation,
) -> Result<QueryResult, CoreError> {
    let result = cancelled
        .run(
            client,
            ssl,
            execute_on_client_observed(
                client,
                run.sql,
                run.offset,
                run.page_size,
                Some(cancelled.flag()),
                reflection,
                Some(run.history),
            ),
        )
        .await;
    if let Err(error) = &result {
        run.history.interrupted(error);
    }
    // The outer command owns the token for its entire lifetime (including an
    // automatic BEGIN). Removing it here would lose cancellation between phases.
    result
}

async fn transaction_is_aborted(client: &PgClient) -> Result<bool, CoreError> {
    match client.simple_query("SELECT 1").await {
        Ok(_) => Ok(false),
        Err(error) if error.code().is_some_and(|code| code.code() == "25P02") => Ok(true),
        Err(error) => Err(error.into()),
    }
}

async fn commit_error_rolled_back(client: &PgClient, error: &CoreError) -> bool {
    // A server error during COMMIT can leave the session idle (for example
    // a deferred constraint) or still in a failed transaction (invalid SQL).
    error.pg_info().is_some()
        && matches!(
            tokio::time::timeout(Duration::from_secs(2), transaction_is_aborted(client)).await,
            Ok(Ok(false))
        )
}

async fn execute_transaction_end(
    session: &TxSession,
    sql: &str,
    history: &StatementHistory<'_>,
    cancellation: &QueryCancellation,
) -> Result<(QueryResult, CommitOutcome), CoreError> {
    cancellation
        .run(&session.client, session.ssl, async {
            history.progress(QueryStage::EndingTransaction);
            // PostgreSQL accepts COMMIT in an aborted transaction and responds
            // with a ROLLBACK tag. The driver exposes only row counts.
            let rolled_back = classify_statement(sql) == StatementKind::TxRollback
                || transaction_is_aborted(&session.client).await?;
            let outcome = if rolled_back {
                CommitOutcome::RolledBack
            } else {
                CommitOutcome::Committed
            };
            let result = execute_on_client_observed(
                &session.client,
                sql,
                0,
                1,
                Some(cancellation.flag()),
                &session.reflection,
                Some(history),
            )
            .await?;
            Ok((result, outcome))
        })
        .await
}

async fn finish_tx_with_sql(
    app: &AppHandle,
    state: &State<'_, AppState>,
    sql: &str,
    query_token: &str,
    connection_id: &str,
    history: &StatementHistory<'_>,
) -> Result<(QueryResult, TxCompletion), CoreError> {
    let cancellation = register_cancel(state, query_token).await;
    let mut tx = cancellation
        .setup(async { Ok::<_, CoreError>(state.tx.lock().await) })
        .await?;
    if let Some(session) = tx.as_ref() {
        check_transaction_connection(&session.connection_id, connection_id)?;
    }
    let session = tx
        .as_ref()
        .ok_or_else(|| CoreError::message("No active transaction"))?;
    history.set_transaction(Some(session.history_id.clone()));
    let (result, ended) = match execute_transaction_end(session, sql, history, &cancellation).await
    {
        Ok((result, outcome)) => (Ok(result), Some(outcome)),
        Err(error) => {
            history.interrupted(&error);
            let ended = if matches!(error, CoreError::ConnectionDiscarded(_))
                || session.client.is_closed()
            {
                Some(CommitOutcome::Interrupted)
            } else if classify_statement(sql) == StatementKind::TxCommit
                && commit_error_rolled_back(&session.client, &error).await
            {
                Some(CommitOutcome::RolledBack)
            } else {
                None
            };
            (Err(error), ended)
        }
    };
    let completion = if let Some(outcome) = ended {
        Some(complete_transaction(&mut tx, history, outcome))
    } else {
        rollback_failed_transaction(&state.storage, &mut tx, history).await
    };
    if completion.is_some() {
        invalidate_pool_reflection(state, connection_id).await;
    }
    let mut status = transaction_status(tx.as_ref());
    status.completion = completion.clone();
    drop(tx);
    let _ = app.emit("tx-changed", status);
    result.map(|result| {
        (
            result,
            completion.expect("successful transaction end has a completion"),
        )
    })
}

fn must_discard<T>(result: &Result<T, CoreError>) -> bool {
    matches!(result, Err(CoreError::ConnectionDiscarded(_)))
}

fn release_client<T>(client: PooledPgClient, result: &Result<T, CoreError>) {
    if must_discard(result) || client.is_closed() {
        // take() detaches the object from the pool; dropping ClientWrapper
        // aborts its driver task and closes the socket, even with queued SQL.
        drop(PooledPgClient::take(client));
    }
}

fn complete_transaction(
    tx: &mut Option<TxSession>,
    history: &StatementHistory<'_>,
    outcome: CommitOutcome,
) -> TxCompletion {
    let session = tx.take().expect("transaction was held during completion");
    history.finish_transaction(match outcome {
        CommitOutcome::Committed => "finished",
        CommitOutcome::RolledBack => "rolledBack",
        CommitOutcome::Interrupted => "interrupted",
        CommitOutcome::Pending => unreachable!("an ended transaction cannot be pending"),
    });
    if matches!(outcome, CommitOutcome::Interrupted) || session.client.is_closed() {
        drop(PooledPgClient::take(session.client));
    }
    TxCompletion {
        id: session.history_id,
        outcome,
        auto_rolled_back: false,
    }
}

// Keep the routing lock through the probe and cleanup. A failed operation may
// have recovered with a savepoint, so only PostgreSQL's 25P02 warrants rollback.
async fn rollback_failed_transaction(
    storage: &Storage,
    tx: &mut Option<TxSession>,
    history: &StatementHistory<'_>,
) -> Option<TxCompletion> {
    let session = tx.as_ref()?;
    // The preference protects earlier statements. BEGIN itself doesn't count.
    if session.has_completed_statement
        && !storage
            .get_settings()
            .ok()?
            .auto_rollback_failed_transactions
    {
        return None;
    }
    if !matches!(
        tokio::time::timeout(
            Duration::from_secs(2),
            transaction_is_aborted(&session.client)
        )
        .await,
        Ok(Ok(true))
    ) {
        return None;
    }

    // Cleanup must survive cancellation of the original statement. Preserve
    // that error for the caller and record the rollback separately in History.
    history.progress(QueryStage::EndingTransaction);
    history.started("ROLLBACK");
    let start = Instant::now();
    let result = bounded_rollback(&session.client).await;
    let elapsed = start.elapsed().as_millis();
    let result = result.map(|()| QueryResult::command(0, elapsed));
    history.finished("ROLLBACK", result.as_ref(), elapsed);
    let outcome = if result.is_ok() {
        CommitOutcome::RolledBack
    } else {
        CommitOutcome::Interrupted
    };
    let mut completion = complete_transaction(tx, history, outcome);
    completion.auto_rolled_back = result.is_ok();
    Some(completion)
}

async fn update_held_transaction<T>(
    app: &AppHandle,
    state: &State<'_, AppState>,
    tx: &mut Option<TxSession>,
    history: &StatementHistory<'_>,
    result: &Result<T, CoreError>,
    counts: Result<(), CoreError>,
) -> CommitOutcome {
    let session = tx.as_ref().expect("operation ran on a held transaction");
    let connection_id = session.connection_id.clone();
    let completion = if must_discard(result) || counts.is_err() || session.client.is_closed() {
        Some(complete_transaction(
            tx,
            history,
            CommitOutcome::Interrupted,
        ))
    } else if result.is_err() {
        rollback_failed_transaction(&state.storage, tx, history).await
    } else {
        None
    };
    let outcome = completion
        .as_ref()
        .map_or(CommitOutcome::Pending, |c| c.outcome);
    if completion.is_some() {
        invalidate_pool_reflection(state, &connection_id).await;
    }
    let mut status = transaction_status(tx.as_ref());
    status.completion = completion;
    let _ = app.emit("tx-changed", status);
    outcome
}

async fn bounded_rollback(client: &PgClient) -> Result<(), CoreError> {
    tokio::time::timeout(Duration::from_secs(5), client.batch_execute("ROLLBACK"))
        .await
        .map_err(|_| {
            CoreError::ConnectionDiscarded(
                "The database did not respond during cleanup; its session was closed.".into(),
            )
        })?
        .map_err(Into::into)
}

async fn finish_tx(
    app: &AppHandle,
    state: &State<'_, AppState>,
    sql: &str,
) -> Result<TxStatus, AppError> {
    let connection_id = state
        .tx
        .lock()
        .await
        .as_ref()
        .map(|session| session.connection_id.clone())
        .ok_or_else(|| CoreError::message("No active transaction"))?;
    let notify = |saved| notify_history(app, saved);
    let diagnostic_observer = diagnostics::QueryObserver::new(app);
    let history = StatementHistory::new(&state.storage, &connection_id, &notify)
        .with_observer(&diagnostic_observer);
    let token = uuid::Uuid::new_v4().to_string();
    let result = finish_tx_with_sql(app, state, sql, &token, &connection_id, &history).await;
    state.cancels.lock().await.remove(&token);
    if let Err(error) = &result {
        history.rejected(sql, error);
    }
    result
        .map(|(_, completion)| {
            let mut status = transaction_status(None);
            status.completion = Some(completion);
            status
        })
        .map_err(Into::into)
}

async fn active_connection(state: &State<'_, AppState>) -> Result<ConnectionRecord, AppError> {
    if let Some(active) = state.active.read().await.clone() {
        return Ok(active);
    }
    let active = state
        .storage
        .active_connection()
        .map_err(AppError::from)?
        .ok_or_else(|| CoreError::message("No active connection"))?;
    *state.active.write().await = Some(active.clone());
    Ok(active)
}

async fn requested_connection(
    state: &State<'_, AppState>,
    id: Option<&str>,
) -> Result<ConnectionRecord, AppError> {
    match id {
        Some(id) => state.storage.get_connection(id).map_err(AppError::from)?
            .ok_or_else(|| CoreError::message("The connection for this query no longer exists. Select a connection and run it again.").into()),
        None => active_connection(state).await,
    }
}

fn check_transaction_connection(transaction_id: &str, requested_id: &str) -> Result<(), CoreError> {
    if transaction_id != requested_id {
        return Err(CoreError::message(
            "A transaction is open on another connection. Commit or roll it back before querying this connection.",
        ));
    }
    Ok(())
}

async fn ensure_transaction_connection(
    state: &State<'_, AppState>,
    id: &str,
) -> Result<(), AppError> {
    if let Some(session) = state.tx.lock().await.as_ref() {
        check_transaction_connection(&session.connection_id, id)?;
    }
    Ok(())
}

async fn ensure_no_transaction<'a>(
    state: &'a State<'_, AppState>,
) -> Result<tokio::sync::MutexGuard<'a, Option<TxSession>>, AppError> {
    let guard = state.tx.lock().await;
    if guard.is_some() {
        return Err(CoreError::message(
            "Commit or roll back the open transaction before changing connections.",
        )
        .into());
    }
    Ok(guard)
}

fn prune_pending_cancels(cancels: &mut HashMap<String, CancelEntry>) {
    cancels
        .retain(|_, entry| entry.started || entry.created_at.elapsed() < Duration::from_secs(60));
}

async fn begin_operation(state: &State<'_, AppState>, query_token: &str) -> Arc<QueryCancellation> {
    let mut cancels = state.cancels.lock().await;
    prune_pending_cancels(&mut cancels);
    let entry = cancels
        .entry(query_token.to_string())
        .or_insert_with(CancelEntry::pending);
    entry.started = true;
    Arc::clone(&entry.signal)
}

async fn register_cancel(state: &State<'_, AppState>, query_token: &str) -> Arc<QueryCancellation> {
    let mut cancels = state.cancels.lock().await;
    let entry = cancels
        .entry(query_token.to_string())
        .or_insert_with(CancelEntry::pending);
    Arc::clone(&entry.signal)
}

async fn active_pool(
    state: &State<'_, AppState>,
    active: &ConnectionRecord,
) -> Result<ActivePool, AppError> {
    let settings = state.storage.get_settings().map_err(AppError::from)?;

    if let Some(pool_state) = state.pool.read().await.as_ref()
        && pool_state.connection_id == active.id
        && pool_state.connection_updated_at == active.updated_at
        && pool_state.pool_size == settings.pool_size
    {
        return Ok(pool_state.clone());
    }

    let mut pool_state = state.pool.write().await;
    if let Some(existing) = pool_state.as_ref()
        && existing.connection_id == active.id
        && existing.connection_updated_at == active.updated_at
        && existing.pool_size == settings.pool_size
    {
        return Ok(existing.clone());
    }

    let pool =
        create_pool(&ConnectionFields::from(active), settings.pool_size).map_err(AppError::from)?;
    let client = checkout_pool_client(&pool).await.map_err(AppError::from)?;
    drop(client);

    let active_pool = ActivePool {
        connection_id: active.id.clone(),
        connection_updated_at: active.updated_at.clone(),
        pool_size: settings.pool_size,
        pool: pool.clone(),
        reflection: Arc::new(ReflectionCache::default()),
    };
    *pool_state = Some(active_pool.clone());
    Ok(active_pool)
}

async fn invalidate_pool_reflection(state: &State<'_, AppState>, connection_id: &str) {
    if let Some(pool) = state
        .pool
        .read()
        .await
        .as_ref()
        .filter(|pool| pool.connection_id == connection_id)
    {
        pool.reflection.invalidate();
    }
}

async fn reset_pool(state: &State<'_, AppState>) {
    *state.pool.write().await = None;
}

async fn refresh_active(state: &State<'_, AppState>) -> Result<(), AppError> {
    let active = state.storage.active_connection().map_err(AppError::from)?;
    *state.active.write().await = active;
    Ok(())
}

async fn tx_status_inner(state: &State<'_, AppState>) -> TxStatus {
    let tx = state.tx.lock().await;
    transaction_status(tx.as_ref())
}

fn transaction_status(tx: Option<&TxSession>) -> TxStatus {
    let started_at = tx.map(|session| session.started_at.clone());
    TxStatus {
        active: started_at.is_some(),
        automatic: tx.is_some_and(|session| session.automatic),
        started_at,
        transaction_id: tx.map(|session| session.history_id.clone()),
        row_activity: tx.and_then(|session| session.activity.totals()),
        completion: None,
    }
}

fn application_menu(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    let menu = tauri::menu::Menu::default(app)?;
    #[cfg(target_os = "macos")]
    {
        use tauri::menu::{MenuItem, MenuItemKind, PredefinedMenuItem};

        // The macOS predefined Quit action calls Cocoa terminate: directly,
        // bypassing RunEvent::ExitRequested. Replace only that action so both
        // its menu click and Cmd+Q go through the draft-flushing exit handshake.
        let quit_label = PredefinedMenuItem::quit(app, None)?.text()?;
        for item in menu.items()? {
            if let MenuItemKind::Submenu(submenu) = item {
                for (index, item) in submenu.items()?.into_iter().enumerate() {
                    if let MenuItemKind::Predefined(native) = item
                        && native.text()? == quit_label
                    {
                        let quit = MenuItem::with_id(
                            app,
                            "catabase-quit",
                            &quit_label,
                            true,
                            Some("CmdOrCtrl+Q"),
                        )?;
                        submenu.remove(&native)?;
                        submenu.insert(&quit, index)?;
                    }
                }
            }
        }
    }
    Ok(menu)
}

pub fn run() {
    let startup_window_shown = AtomicBool::new(false);
    tauri::Builder::default()
        .menu(application_menu)
        .on_page_load(move |webview, page| {
            if webview.label() == "main"
                && page.event() == PageLoadEvent::Finished
                && !startup_window_shown.swap(true, Ordering::Relaxed)
            {
                let window = webview.window();
                if let Err(error) = window.show().and_then(|()| window.set_focus()) {
                    eprintln!("Could not show the Catabase window: {error}");
                }
            }
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && let Some(state) = window.app_handle().try_state::<AppState>()
                && state.updates.is_installing()
            {
                api.prevent_close();
            }
        })
        .on_menu_event(|app, event| {
            if event.id() == "catabase-quit" {
                app.exit(0);
            }
        })
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_window_state::Builder::default()
                // The startup page owns visibility so the first frame has content.
                .with_state_flags(StateFlags::all() - StateFlags::VISIBLE)
                .build(),
        )
        .setup(|app| {
            updater::setup(app.handle())?;
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            app.manage(Arc::new(diagnostics::Diagnostics::new(
                &data_dir,
                &app.package_info().version.to_string(),
            )));
            let storage = Storage::open(data_dir.join("catabase.sqlite3"))?;
            storage.interrupt_history_transactions()?;
            // Saved defaults are not live sessions after restarting the app.
            if let Some(previous) = storage.active_connection()? {
                storage.deactivate_connection(&previous.id)?;
            }
            app.manage(AppState {
                storage,
                active: RwLock::new(None),
                pool: RwLock::new(None),
                tx: Mutex::new(None),
                cancels: Mutex::new(HashMap::new()),
                exports: Mutex::new(HashMap::new()),
                updates: updater::UpdateState::default(),
                exit_guard_enabled: AtomicBool::new(false),
                exit_confirmed: AtomicBool::new(false),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            clipboard::clipboard_read_text,
            clipboard::clipboard_write_text,
            diagnostics::diagnostics_report,
            diagnostics::acknowledge_diagnostics,
            diagnostics::open_diagnostic_issue,
            updater::updater_status,
            updater::check_for_update,
            updater::update_changelog,
            updater::install_update,
            updater::open_releases,
            updater::open_release_link,
            activate_connection,
            preview_row_updates,
            apply_row_updates,
            build_connection_url,
            cancel_query,
            connection_stats,
            delete_connection,
            disconnect_connection,
            duplicate_connection,
            execute_query,
            explain::explain_query,
            explain::share_explain,
            explain::open_explain_link,
            enable_exit_guard,
            export_file,
            finish_exit,
            get_ddl,
            get_settings,
            history_delete,
            history_get_result,
            history_save_result,
            history_page,
            history_transaction_page,
            history_entries,
            history_purge,
            history_stats,
            history_storage_stats,
            introspect_schema,
            foreign_key_values,
            list_connections,
            load_draft,
            load_schema_snapshot,
            parse_connection_url,
            save_connection,
            save_draft,
            set_commit_mode,
            set_auto_rollback_failed_transactions,
            set_pool_size,
            set_result_limits,
            split_sql,
            review_query,
            test_connection,
            tx_commit,
            tx_rollback,
            tx_status,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build Catabase")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
                let state = app.state::<AppState>();
                if code != Some(tauri::RESTART_EXIT_CODE) && state.updates.is_installing() {
                    api.prevent_exit();
                    return;
                }
                if code != Some(tauri::RESTART_EXIT_CODE)
                    && state.exit_guard_enabled.load(Ordering::Acquire)
                    && !state.exit_confirmed.load(Ordering::Acquire)
                    && app.get_webview_window("main").is_some()
                {
                    // Native Quit bypasses window close handlers. Wait for the
                    // frontend to flush its latest editor snapshot before exit.
                    api.prevent_exit();
                    let _ = app.emit("catabase:request-exit", ());
                }
            } else if matches!(event, tauri::RunEvent::Exit) {
                // Record the accepted exit, after any draft-save/update guards.
                diagnostics::mark_expected_exit(app, diagnostics::ExpectedExit::Quit);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn editor_statement_offsets_use_monaco_utf16_units() {
        let sql = "select 'ž🐈';select '猫';select 1";
        let ranges = split_sql(sql.to_string(), None).await.unwrap();
        assert_eq!(ranges.len(), 3);
        let last_start = sql.rfind("select 1").unwrap();
        assert_eq!(ranges[0].end, "select 'ž🐈';".encode_utf16().count());
        assert_eq!(ranges[1].start, ranges[0].end);
        assert_eq!(ranges[2].start, sql[..last_start].encode_utf16().count());
        assert_eq!(ranges[2].end, sql.encode_utf16().count());
        assert_eq!(ranges[2].text, "select 1");
    }

    #[tokio::test]
    async fn batch_confirmation_counts_the_same_statements_as_postgres_execution() {
        let sql = "SELECT ';🐈';; -- ;\n\nSELECT $$';'$$; /* ; */\nSELECT 3";
        let ranges = split_sql(sql.into(), Some(false)).await.unwrap();
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[1].text, "SELECT $$';'$$;");
        let third = sql.rfind("SELECT 3").unwrap();
        assert_eq!(ranges[2].start, sql[..third].encode_utf16().count());

        let editor = "SELECT 1\n\nSELECT 2\n\nSELECT 3;";
        assert_eq!(split_sql(editor.into(), None).await.unwrap().len(), 3);
        assert_eq!(
            split_sql(editor.into(), Some(false)).await.unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn editor_cursor_on_begin_targets_only_the_transaction_command() {
        let sql = "WITH foo AS (SELECT 'ž🐈' AS value)\n\nSELECT * FROM foo\nORDER BY value\n\n\nbegin\n\n\nSELECT 1";
        let ranges = split_sql(sql.to_string(), None).await.unwrap();
        assert_eq!(ranges.len(), 3);
        let begin_start = sql[..sql.find("begin").unwrap()].encode_utf16().count();
        for cursor in begin_start..begin_start + "begin".len() {
            let target = ranges
                .iter()
                .find(|range| cursor >= range.start && cursor < range.end)
                .unwrap();
            assert_eq!(target.text, "begin");
            assert_eq!(target.start, begin_start);
            assert_eq!(target.end, begin_start + "begin".len());
        }
    }

    #[tokio::test]
    async fn editor_splits_create_unique_index_concurrently_at_end() {
        let select = "select * from batch_rents where id = 'fixture-č🐈'";
        let index = "create unique index CONCURRENTLY if not exists idx_items_access_token on items (access_token)";
        let sql = format!("{select}\n\n\n{index}");
        let cursor = sql.encode_utf16().count();
        let ranges = split_sql(sql, None).await.unwrap();
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].text, select);
        assert_eq!(ranges[0].end, select.encode_utf16().count());
        assert_eq!(ranges[1].start, ranges[0].end + 3);
        assert_eq!(ranges[1].end, cursor);
        assert_eq!(ranges[1].text, index);
    }

    #[tokio::test]
    async fn editor_cursor_at_start_of_grant_excludes_preceding_select() {
        let select = "select * from users where id = 'fixture-č🐈'";
        let grant = "grant usage on schema audit to datastream;";
        let table_grant = "grant select on table audit.log_partitioned to datastream;";
        let publication = "create publication bigquery_stream_partitioned_append_only\n    for table audit.log_partitioned\n    with (publish = 'insert', publish_via_partition_root = true);";
        let sql = format!(
            "{}{select}\n\n\n\n{grant}\n{table_grant}\n\n{publication}",
            "\n".repeat(62)
        );
        let ranges = split_sql(sql.clone(), None).await.unwrap();
        assert_eq!(
            ranges
                .iter()
                .map(|range| range.text.as_str())
                .collect::<Vec<_>>(),
            [select, grant, table_grant, publication]
        );
        let cursor = sql[..sql.find(grant).unwrap()].encode_utf16().count();
        let target = ranges
            .iter()
            .find(|range| cursor >= range.start && cursor < range.end)
            .unwrap();
        assert_eq!(target.text, grant);
        assert_eq!(target.start, cursor);
    }

    #[tokio::test]
    async fn editor_cursor_keeps_select_and_explain_separate() {
        let select = "select pg_sleep(5)";
        let explain = "EXPLAIN (ANALYZE, COSTS, VERBOSE, BUFFERS, FORMAT JSON)\nselect 1;";
        let sql = format!("select 'ž🐈';\n\nbegin\n\n  {select}\n\n\n\n\n\n{explain}");
        let ranges = split_sql(sql.clone(), None).await.unwrap();
        assert_eq!(
            ranges
                .iter()
                .map(|range| range.text.as_str())
                .collect::<Vec<_>>(),
            ["select 'ž🐈';", "begin", select, explain]
        );

        let select_start = sql.find(select).unwrap();
        let cursor = sql[..select_start + select.len()].encode_utf16().count();
        assert_eq!(ranges[2].end, cursor);
        assert!(ranges[3].start > cursor);

        let explain_body = sql.rfind("select 1;").unwrap();
        let cursor = sql[..explain_body].encode_utf16().count();
        assert!(ranges[3].start <= cursor && cursor < ranges[3].end);
    }

    #[test]
    fn replay_rejects_transaction_escape_and_explicit_mutations() {
        assert!(validate_replay_sql("select 1").is_ok());
        assert!(validate_replay_sql("select 1; COMMIT; DELETE FROM accounts").is_err());
        assert!(validate_replay_sql("UPDATE accounts SET name = 'changed' RETURNING *").is_err());
        assert!(validate_replay_sql("BEGIN").is_err());
        // An outer SELECT cannot hide a writing CTE in automatic replay. The
        // server also enforces READ ONLY for the statements we permit.
        assert!(
            validate_replay_sql(
                "WITH changed AS (DELETE FROM accounts RETURNING *) SELECT * FROM changed"
            )
            .is_err()
        );
    }

    #[test]
    fn transaction_connection_must_match_exactly() {
        assert!(check_transaction_connection("source", "source").is_ok());
        assert!(check_transaction_connection("source", "other").is_err());
    }

    #[test]
    fn pool_stats_are_bound_to_the_requested_connection_without_connecting() {
        let pool = create_pool(
            &ConnectionFields {
                name: "unused".into(),
                host: "127.0.0.1".into(),
                port: 5432,
                database: "unused".into(),
                username: "unused".into(),
                password: None,
                ssl: false,
                options: Default::default(),
            },
            5,
        )
        .unwrap();
        let cached = ActivePool {
            connection_id: "source".into(),
            connection_updated_at: "revision".into(),
            pool_size: 5,
            pool,
            reflection: Arc::new(ReflectionCache::default()),
        };

        let stats = cached_connection_stats(Some(&cached), "source").unwrap();
        assert_eq!(stats.active, 0);
        assert_eq!(stats.idle, 0);
        assert_eq!(stats.pool_size, 5);
        assert!(cached_connection_stats(Some(&cached), "other").is_none());
        assert!(cached_connection_stats(None, "source").is_none());
        assert_eq!(cached.pool.status().size, 0);
    }
}
