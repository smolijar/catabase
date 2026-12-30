use std::{
    collections::HashMap,
    ops::Range,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod, Runtime};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_postgres::{
    CancelToken, Client as TokioPgClient, Config as PgConfig, NoTls, Row, SimpleQueryMessage,
    config::SslMode,
    types::{FromSql, Kind, Type},
};
use tokio_postgres_rustls::MakeRustlsConnect;
use uuid::Uuid;

use crate::{
    ConnectionFields, CoreError, QueryStage, ReflectionCache, RowKey, StatementObserver,
    StatementRange,
    row_keys::load_row_keys,
    sql::{auto_limit_clause, auto_limit_sql},
    sql_safety::batch_has_simple_boundaries,
};

pub type PgClient = TokioPgClient;
pub type PgPool = Pool;
pub type PooledPgClient = deadpool_postgres::Client;
pub type PgCancelToken = CancelToken;

pub(crate) const MAX_QUERY_PAGE_SIZE: usize = 10_000;

mod arrays;
mod interval;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnMeta {
    pub name: String,
    pub source_name: Option<String>,
    pub type_oid: u32,
    pub type_name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_enum: bool,
    pub table_oid: Option<u32>,
    pub table_schema: Option<String>,
    pub table_name: Option<String>,
    pub column_id: Option<i16>,
    pub nullable: Option<bool>,
    pub generated: bool,
    #[serde(default)]
    pub identity: bool,
    #[serde(default)]
    pub has_default: bool,
    pub primary_key: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryResult {
    pub columns: Vec<ColumnMeta>,
    #[serde(default)]
    pub row_keys: Vec<RowKey>,
    pub rows: Vec<Value>,
    pub row_count: usize,
    pub duration_ms: u128,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timings: Option<QueryTimings>,
    pub auto_limited: bool,
    pub has_more: bool,
    #[serde(default)]
    pub json_values_as_text: bool,
}

impl QueryResult {
    pub fn command(row_count: usize, duration_ms: u128) -> Self {
        Self {
            columns: Vec::new(),
            row_keys: Vec::new(),
            rows: Vec::new(),
            row_count,
            duration_ms,
            timings: None,
            auto_limited: false,
            has_more: false,
            json_values_as_text: false,
        }
    }
}

/// Monotonic client-side spans, not PostgreSQL's EXPLAIN execution time.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryTimings {
    pub prepare_ms: f64,
    pub metadata_ms: f64,
    pub execute_fetch_ms: f64,
    pub decode_ms: f64,
    pub total_ms: f64,
    #[serde(default)]
    pub prepare_mode: PrepareMode,
    pub metadata_source: MetadataSource,
    pub metadata_queries: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandTimings>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PrepareMode {
    #[default]
    Separate,
    Combined,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum MetadataSource {
    Cache,
    Refreshed,
    NotNeeded,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandTimings {
    /// Connection lookup/pool checkout, transaction routing and cancellation setup/cleanup.
    pub setup_ms: f64,
    pub history_ms: f64,
    /// Excludes response serialization/IPC, which happens after the command returns.
    pub total_ms: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionStats {
    pub active: i64,
    pub idle: i64,
    pub pool_size: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaTree {
    pub schemas: Vec<SchemaItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaItem {
    pub schema: String,
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub table_oid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_in_search_path: Option<bool>,
    pub columns: Vec<SchemaColumn>,
    #[serde(default)]
    pub row_keys: Vec<RowKey>,
    #[serde(default)]
    pub foreign_keys: Vec<SchemaForeignKey>,
    #[serde(default)]
    pub indexes: Vec<SchemaIndex>,
    #[serde(default)]
    pub constraints: Vec<SchemaConstraint>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SchemaForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub referenced_schema: String,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaIndex {
    pub name: String,
    pub definition: String,
    pub primary_key: bool,
    pub unique: bool,
    pub valid: bool,
    #[serde(default)]
    pub partial: bool,
    #[serde(default)]
    pub key_columns: Vec<String>,
    #[serde(default)]
    pub included_columns: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaConstraint {
    pub name: String,
    pub kind: String,
    pub columns: Vec<String>,
    pub definition: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaColumn {
    pub name: String,
    #[serde(default)]
    pub column_id: i16,
    #[serde(default)]
    pub type_oid: u32,
    pub type_name: String,
    pub nullable: bool,
    pub generated: bool,
    #[serde(default)]
    pub identity: bool,
    #[serde(default)]
    pub has_default: bool,
    pub primary_key: bool,
}

pub async fn test_connection(fields: &ConnectionFields) -> Result<(), CoreError> {
    let client = connect_client(fields).await?;
    client.simple_query("SELECT 1").await?;
    Ok(())
}

pub async fn checkout_pool_client(pool: &PgPool) -> Result<PooledPgClient, CoreError> {
    pool.get().await.map_err(|error| match error {
        deadpool_postgres::PoolError::Backend(_)
        | deadpool_postgres::PoolError::Timeout(deadpool_postgres::TimeoutType::Create) => {
            CoreError::PostgresConnect(error)
        }
        error => CoreError::message(format!("postgres pool error: {error}")),
    })
}

pub fn create_pool(fields: &ConnectionFields, pool_size: u32) -> Result<PgPool, CoreError> {
    fields.options.validate()?;
    let connect_timeout = Duration::from_secs(fields.options.connect_timeout_seconds.into());
    let mut config = postgres_config(fields);
    let max_size = pool_size.clamp(1, 32) as usize;
    let manager_config = ManagerConfig {
        // A held manual transaction is never returned to the pool. Any client
        // that is returned must shed an abandoned/failed transaction before reuse.
        recycling_method: RecyclingMethod::Custom("ROLLBACK; RESET statement_timeout; RESET lock_timeout; RESET default_transaction_read_only".to_string()),
    };

    if fields.ssl {
        config.ssl_mode(SslMode::Require);
        let manager = Manager::from_config(config, make_tls_connector(), manager_config);
        Pool::builder(manager)
            .max_size(max_size)
            .runtime(Runtime::Tokio1)
            .wait_timeout(Some(connect_timeout))
            .create_timeout(Some(connect_timeout))
            .recycle_timeout(Some(connect_timeout))
            .build()
            .map_err(|error| CoreError::message(format!("postgres pool error: {error}")))
    } else {
        config.ssl_mode(SslMode::Disable);
        let manager = Manager::from_config(config, NoTls, manager_config);
        Pool::builder(manager)
            .max_size(max_size)
            .runtime(Runtime::Tokio1)
            .wait_timeout(Some(connect_timeout))
            .create_timeout(Some(connect_timeout))
            .recycle_timeout(Some(connect_timeout))
            .build()
            .map_err(|error| CoreError::message(format!("postgres pool error: {error}")))
    }
}

pub async fn execute_query(
    fields: &ConnectionFields,
    sql: &str,
    offset: usize,
    page_size: usize,
) -> Result<QueryResult, CoreError> {
    let client = connect_client(fields).await?;
    execute_on_client(&client, sql, offset, page_size).await
}

pub async fn execute_on_client(
    client: &PgClient,
    sql: &str,
    offset: usize,
    page_size: usize,
) -> Result<QueryResult, CoreError> {
    execute_on_client_cancellable(client, sql, offset, page_size, None).await
}

pub async fn execute_on_client_cancellable(
    client: &PgClient,
    sql: &str,
    offset: usize,
    page_size: usize,
    cancelled: Option<&AtomicBool>,
) -> Result<QueryResult, CoreError> {
    execute_on_client_with_reflection(
        client,
        sql,
        offset,
        page_size,
        cancelled,
        &ReflectionCache::default(),
    )
    .await
}

pub async fn execute_on_client_with_reflection(
    client: &PgClient,
    sql: &str,
    offset: usize,
    page_size: usize,
    cancelled: Option<&AtomicBool>,
    reflection: &ReflectionCache,
) -> Result<QueryResult, CoreError> {
    execute_on_client_observed(client, sql, offset, page_size, cancelled, reflection, None).await
}

pub async fn execute_on_client_observed(
    client: &PgClient,
    sql: &str,
    offset: usize,
    page_size: impl Into<Option<usize>>,
    cancelled: Option<&AtomicBool>,
    reflection: &ReflectionCache,
    observer: Option<&dyn StatementObserver>,
) -> Result<QueryResult, CoreError> {
    let page_size = page_size
        .into()
        .map(|limit| limit.clamp(1, MAX_QUERY_PAGE_SIZE));
    check_query_cancelled(cancelled)?;
    // Conservative for DDL, DO/CALL, savepoint rollbacks and compound batches.
    // Invalidate before AND after, including failures/partial batch execution.
    let statements = crate::split_statements(sql);
    let invalidates = statements.iter().any(|statement| {
        crate::classify_statement(&statement.text) != crate::StatementKind::SelectLike
    });
    if invalidates {
        reflection.invalidate();
    }
    let start = Instant::now();
    let result = if statements.len() > 1 {
        // Keep PostgreSQL's single-message, implicit-transaction semantics.
        // Splitting this into separate requests would commit partial batches.
        execute_simple(client, sql, statements, start, offset, page_size, observer).await
    } else {
        let limited_sql = page_size.and_then(|limit| auto_limit_sql(sql, offset, limit));
        let exec_sql = limited_sql.as_deref().unwrap_or(sql).trim();
        // Observe the same SQL sent to PostgreSQL, including failed or interrupted requests.
        if let Some(observer) = observer {
            observer.started(exec_sql);
        }
        let result = execute_reflected(
            client,
            exec_sql,
            limited_sql.as_ref().and(page_size),
            cancelled,
            reflection,
            observer,
        )
        .await;
        if let Some(observer) = observer {
            observer.progress(QueryStage::SavingHistory);
            observer.finished(exec_sql, result.as_ref(), start.elapsed().as_millis());
        }
        result
    };
    if invalidates {
        reflection.invalidate();
    }
    result
}

async fn execute_reflected(
    client: &PgClient,
    exec_sql: &str,
    applied_limit: Option<usize>,
    cancelled: Option<&AtomicBool>,
    reflection: &ReflectionCache,
    observer: Option<&dyn StatementObserver>,
) -> Result<QueryResult, CoreError> {
    check_query_cancelled(cancelled)?;
    let start = Instant::now();
    let progress = |stage| {
        if let Some(observer) = observer {
            observer.progress(stage);
        }
    };

    // Resolve result types before streaming rows. In tokio-postgres's combined
    // query_typed path, pending rows can block the lookup of a custom type.
    progress(QueryStage::PreparingSql);
    let statement = client.prepare(exec_sql).await?;
    let mut columns = column_metadata(statement.columns());
    let prepared_at = Instant::now();
    check_query_cancelled(cancelled)?;
    progress(QueryStage::LoadingMetadata);
    let enrichment = reflection.enrich(client, &mut columns, cancelled).await?;
    check_query_cancelled(cancelled)?;
    let enriched_at = Instant::now();
    progress(QueryStage::ExecutingSql);
    let stream = client
        .query_raw(&statement, std::iter::empty::<&str>())
        .await?;
    let mut stream = std::pin::pin!(stream);
    let mut rows: Vec<Row> = stream.as_mut().try_collect().await?;
    let affected = if columns.is_empty() && rows.is_empty() {
        stream
            .rows_affected()
            .map(|count| usize::try_from(count).unwrap_or(usize::MAX))
    } else {
        None
    };
    let fetched_at = Instant::now();
    let has_more = applied_limit.is_some_and(|limit| rows.len() > limit);
    if let Some(limit) = applied_limit {
        rows.truncate(limit);
    }

    progress(QueryStage::DecodingRows);
    let rows = rows
        .iter()
        .map(row_to_json)
        .collect::<Result<Vec<_>, _>>()?;
    let decoded_at = Instant::now();
    let total_ms = decoded_at.duration_since(start).as_secs_f64() * 1000.0;
    Ok(QueryResult {
        row_count: affected.unwrap_or(rows.len()),
        columns,
        row_keys: enrichment.keys,
        rows,
        duration_ms: total_ms as u128,
        timings: Some(QueryTimings {
            prepare_ms: prepared_at.duration_since(start).as_secs_f64() * 1000.0,
            metadata_ms: enriched_at.duration_since(prepared_at).as_secs_f64() * 1000.0,
            execute_fetch_ms: fetched_at.duration_since(enriched_at).as_secs_f64() * 1000.0,
            decode_ms: decoded_at.duration_since(fetched_at).as_secs_f64() * 1000.0,
            total_ms,
            prepare_mode: PrepareMode::Separate,
            metadata_source: enrichment.source,
            metadata_queries: enrichment.queries,
            command: None,
        }),
        auto_limited: applied_limit.is_some(),
        has_more,
        json_values_as_text: true,
    })
}

fn column_metadata(columns: &[tokio_postgres::Column]) -> Vec<ColumnMeta> {
    columns
        .iter()
        .map(|column| ColumnMeta {
            name: column.name().to_string(),
            source_name: None,
            type_oid: column.type_().oid(),
            type_name: column.type_().name().to_string(),
            is_enum: matches!(column.type_().kind(), Kind::Enum(_)),
            table_oid: column.table_oid(),
            column_id: column.column_id(),
            table_schema: None,
            table_name: None,
            nullable: None,
            generated: false,
            identity: false,
            has_default: false,
            primary_key: false,
        })
        .collect()
}

pub(crate) fn check_query_cancelled(cancelled: Option<&AtomicBool>) -> Result<(), CoreError> {
    if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(CoreError::Cancelled(
            "Query cancelled before execution.".into(),
        ));
    }
    Ok(())
}

pub fn connection_stats(pool: &PgPool) -> ConnectionStats {
    let status = pool.status();
    ConnectionStats {
        active: status.size.saturating_sub(status.available) as i64,
        idle: status.available as i64,
        pool_size: status.max_size as u32,
    }
}

pub async fn introspect_schema(fields: &ConnectionFields) -> Result<SchemaTree, CoreError> {
    let client = connect_client(fields).await?;
    introspect_schema_on_client(&client).await
}

pub async fn introspect_schema_on_client(client: &PgClient) -> Result<SchemaTree, CoreError> {
    let rows = client
        .query(
            "SELECT
                n.nspname AS schema_name,
                c.relname AS object_name,
                CASE c.relkind
                    WHEN 'r' THEN 'table'
                    WHEN 'p' THEN 'partitioned table'
                    WHEN 'v' THEN 'view'
                    WHEN 'm' THEN 'materialized view'
                    ELSE c.relkind::text
                END AS object_kind,
                a.attname AS column_name,
                pg_catalog.format_type(a.atttypid, a.atttypmod) AS type_name,
                NOT a.attnotnull AS nullable,
                a.attgenerated <> '' AS generated,
                EXISTS (
                    SELECT 1
                    FROM pg_catalog.pg_constraint pk
                    WHERE pk.conrelid = c.oid
                      AND pk.contype = 'p'
                      AND a.attnum = ANY(pk.conkey)
                ) AS primary_key,
                c.oid AS table_oid, a.attnum AS column_id, a.atttypid AS type_oid,
                pg_catalog.pg_table_is_visible(c.oid) AS visible_in_search_path,
                a.attidentity <> '', a.atthasdef
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_attribute a ON a.attrelid = c.oid
             WHERE c.relkind IN ('r', 'p', 'v', 'm')
               AND a.attnum > 0
               AND NOT a.attisdropped
               AND n.nspname NOT IN ('pg_catalog', 'information_schema')
             ORDER BY n.nspname, c.relname, a.attnum",
            &[],
        )
        .await?;

    let mut items: Vec<SchemaItem> = Vec::new();
    for row in rows {
        let schema: String = row.get(0);
        let name: String = row.get(1);
        let kind: String = row.get(2);
        let column = SchemaColumn {
            name: row.get(3),
            column_id: row.get(9),
            type_oid: row.get(10),
            type_name: row.get(4),
            nullable: row.get(5),
            generated: row.get(6),
            identity: row.get(12),
            has_default: row.get(13),
            primary_key: row.get(7),
        };

        if let Some(item) = items
            .iter_mut()
            .find(|item| item.schema == schema && item.name == name)
        {
            item.columns.push(column);
        } else {
            items.push(SchemaItem {
                schema,
                name,
                kind,
                table_oid: row.get(8),
                visible_in_search_path: row.get(11),
                columns: vec![column],
                row_keys: Vec::new(),
                foreign_keys: Vec::new(),
                indexes: Vec::new(),
                constraints: Vec::new(),
            });
        }
    }

    let foreign_keys = client
        .query(
            "SELECT
                n.nspname, c.relname, fk.conname,
                rn.nspname, rc.relname,
                array_agg(a.attname::text ORDER BY k.ordinality),
                array_agg(ra.attname::text ORDER BY k.ordinality)
             FROM pg_constraint fk
             JOIN pg_class c ON c.oid = fk.conrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_class rc ON rc.oid = fk.confrelid
             JOIN pg_namespace rn ON rn.oid = rc.relnamespace
             JOIN LATERAL unnest(fk.conkey, fk.confkey)
                 WITH ORDINALITY AS k(attnum, ref_attnum, ordinality) ON true
             JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum
             JOIN pg_attribute ra ON ra.attrelid = rc.oid AND ra.attnum = k.ref_attnum
             WHERE fk.contype = 'f'
               AND c.relkind IN ('r', 'p')
               AND n.nspname NOT IN ('pg_catalog', 'information_schema')
             GROUP BY fk.oid, n.nspname, c.relname, fk.conname, rn.nspname, rc.relname
             ORDER BY n.nspname, c.relname, fk.conname",
            &[],
        )
        .await?;
    for row in foreign_keys {
        let schema: String = row.get(0);
        let table: String = row.get(1);
        if let Some(item) = items
            .iter_mut()
            .find(|item| item.schema == schema && item.name == table)
        {
            item.foreign_keys.push(SchemaForeignKey {
                name: row.get(2),
                referenced_schema: row.get(3),
                referenced_table: row.get(4),
                columns: row.get(5),
                referenced_columns: row.get(6),
            });
        }
    }
    let table_oids = items.iter().map(|item| item.table_oid).collect::<Vec<_>>();
    let (keys, indexes, constraints) = tokio::join!(
        load_row_keys(client, &table_oids),
        load_schema_indexes(client, &table_oids),
        load_schema_constraints(client, &table_oids)
    );
    for key in keys? {
        if let Some(item) = items
            .iter_mut()
            .find(|item| item.schema == key.schema && item.name == key.table)
        {
            item.row_keys.push(key);
        }
    }
    let mut items_by_oid: HashMap<_, _> = items
        .iter_mut()
        .map(|item| (item.table_oid, item))
        .collect();
    for (oid, index) in indexes? {
        if let Some(item) = items_by_oid.get_mut(&oid) {
            item.indexes.push(index);
        }
    }
    for (oid, constraint) in constraints? {
        if let Some(item) = items_by_oid.get_mut(&oid) {
            item.constraints.push(constraint);
        }
    }
    Ok(SchemaTree { schemas: items })
}

async fn load_schema_indexes(
    client: &PgClient,
    table_oids: &[u32],
) -> Result<Vec<(u32, SchemaIndex)>, CoreError> {
    if table_oids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = client
        .query(
            "SELECT i.indrelid, idx.relname, pg_catalog.pg_get_indexdef(i.indexrelid),
                    i.indisprimary, i.indisunique, i.indisvalid, cols.keys, cols.included,
                    i.indpred IS NOT NULL
             FROM pg_catalog.pg_index i
             JOIN pg_catalog.pg_class idx ON idx.oid = i.indexrelid
             CROSS JOIN LATERAL (
                 SELECT
                     COALESCE(array_agg(a.attname::text ORDER BY k.position)
                         FILTER (WHERE k.position <= i.indnkeyatts), ARRAY[]::text[]) AS keys,
                     COALESCE(array_agg(a.attname::text ORDER BY k.position)
                         FILTER (WHERE k.position > i.indnkeyatts), ARRAY[]::text[]) AS included
                 FROM unnest(i.indkey) WITH ORDINALITY AS k(attnum, position)
                 JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                 WHERE a.attnum > 0 AND NOT a.attisdropped
             ) cols
             WHERE i.indrelid = ANY($1::oid[])
             ORDER BY i.indrelid, i.indisprimary DESC, i.indexrelid::regclass::text",
            &[&table_oids],
        )
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some((
                row.get(0),
                SchemaIndex {
                    name: row.get(1),
                    definition: row.get::<_, Option<String>>(2)?,
                    primary_key: row.get(3),
                    unique: row.get(4),
                    valid: row.get(5),
                    partial: row.get(8),
                    key_columns: row.get(6),
                    included_columns: row.get(7),
                },
            ))
        })
        .collect())
}

async fn load_schema_constraints(
    client: &PgClient,
    table_oids: &[u32],
) -> Result<Vec<(u32, SchemaConstraint)>, CoreError> {
    if table_oids.is_empty() {
        return Ok(Vec::new());
    }
    // Attribute number 0 represents a whole-row reference in a CHECK expression.
    let rows = client
        .query(
            "SELECT con.conrelid, con.conname,
                    CASE con.contype WHEN 'c' THEN 'check' ELSE 'unique' END,
                    pg_catalog.pg_get_constraintdef(con.oid),
                    ARRAY(
                        SELECT a.attname::text
                        FROM pg_catalog.pg_attribute a
                        WHERE a.attrelid = con.conrelid AND a.attnum > 0 AND NOT a.attisdropped
                          AND (a.attnum = ANY(con.conkey) OR 0 = ANY(con.conkey))
                        ORDER BY pg_catalog.array_position(con.conkey, a.attnum), a.attnum
                    )
             FROM pg_catalog.pg_constraint con
             WHERE con.conrelid = ANY($1::oid[]) AND con.contype IN ('c', 'u')
             ORDER BY con.conrelid, con.conname",
            &[&table_oids],
        )
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some((
                row.get(0),
                SchemaConstraint {
                    name: row.get(1),
                    kind: row.get(2),
                    definition: row.get::<_, Option<String>>(3)?,
                    columns: row.get(4),
                },
            ))
        })
        .collect())
}

pub async fn get_ddl(
    fields: &ConnectionFields,
    schema: &str,
    name: &str,
) -> Result<String, CoreError> {
    let client = connect_client(fields).await?;
    get_ddl_on_client(&client, schema, name).await
}

pub async fn get_ddl_on_client(
    client: &PgClient,
    schema: &str,
    name: &str,
) -> Result<String, CoreError> {
    let row = client
        .query_one(
            "SELECT c.oid, c.relkind
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = $1 AND c.relname = $2",
            &[&schema, &name],
        )
        .await?;
    let object_oid: u32 = row.get(0);
    let relkind: i8 = row.get(1);
    let ident = format!("{}.{}", quote_ident(schema), quote_ident(name));

    if relkind as u8 as char == 'v' || relkind as u8 as char == 'm' {
        let view = client
            .query_one("SELECT pg_get_viewdef($1::oid, true)", &[&object_oid])
            .await?;
        let definition: String = view.get(0);
        return Ok(format!("CREATE VIEW {ident} AS\n{definition};"));
    }

    let columns = client
        .query(
            "SELECT
                a.attname,
                pg_catalog.format_type(a.atttypid, a.atttypmod),
                a.attnotnull,
                pg_get_expr(ad.adbin, ad.adrelid) AS default_expr,
                a.attgenerated <> '' AS generated
             FROM pg_attribute a
             LEFT JOIN pg_attrdef ad ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum
             WHERE a.attrelid = $1::oid
               AND a.attnum > 0
               AND NOT a.attisdropped
             ORDER BY a.attnum",
            &[&object_oid],
        )
        .await?;
    let mut lines = Vec::new();
    for row in columns {
        let mut line = format!(
            "  {} {}",
            quote_ident(row.get::<_, String>(0).as_str()),
            row.get::<_, String>(1)
        );
        if let Some(default_expr) = row.get::<_, Option<String>>(3) {
            let generated: bool = row.get(4);
            if generated {
                line.push_str(&format!(" GENERATED ALWAYS AS ({default_expr}) STORED"));
            } else {
                line.push_str(&format!(" DEFAULT {default_expr}"));
            }
        }
        if row.get::<_, bool>(2) {
            line.push_str(" NOT NULL");
        }
        lines.push(line);
    }

    let index_sql = load_schema_indexes(client, &[object_oid])
        .await?
        .into_iter()
        .map(|(_, index)| index.definition)
        .collect::<Vec<_>>()
        .join(";\n");

    let mut ddl = format!("CREATE TABLE {ident} (\n{}\n);", lines.join(",\n"));
    if !index_sql.is_empty() {
        ddl.push_str("\n\n");
        ddl.push_str(&index_sql);
        ddl.push(';');
    }
    Ok(ddl)
}

struct BatchSegment {
    statement: StatementRange,
    sent: Range<usize>,
    inserted_limit: Option<Range<usize>>,
}

fn prepare_batch(
    sql: &str,
    statements: Vec<StatementRange>,
    offset: usize,
    page_size: Option<usize>,
) -> (String, Vec<BatchSegment>) {
    let page_size = page_size.filter(|_| batch_has_simple_boundaries(sql));
    let mut sent_sql = String::with_capacity(sql.len());
    let mut segments = Vec::with_capacity(statements.len());
    let mut previous_end = 0;
    for statement in statements {
        sent_sql.push_str(&sql[previous_end..statement.start]);
        let start = sent_sql.len();
        let source = &sql[statement.start..statement.end];
        let inserted_limit = if let Some((at, clause)) =
            page_size.and_then(|limit| auto_limit_clause(source, offset, limit))
        {
            sent_sql.push_str(&source[..at]);
            let insertion_start = sent_sql.len();
            sent_sql.push_str(&clause);
            let insertion_end = sent_sql.len();
            sent_sql.push_str(&source[at..]);
            Some(insertion_start..insertion_end)
        } else {
            sent_sql.push_str(source);
            None
        };
        previous_end = statement.end;
        segments.push(BatchSegment {
            statement,
            sent: start..sent_sql.len(),
            inserted_limit,
        });
    }
    sent_sql.push_str(&sql[previous_end..]);
    (sent_sql, segments)
}

/// Execute an approved, independent batch on a single idle connection. Wait
/// for ReadyForQuery (including deferred errors) before recording success or
/// starting the next statement. No automatic retry is safe on this path.
pub async fn execute_separately(
    client: &PgClient,
    sql: &str,
    offset: usize,
    page_size: Option<usize>,
    cancelled: Option<&AtomicBool>,
    reflection: &ReflectionCache,
    observer: &dyn StatementObserver,
) -> Result<QueryResult, CoreError> {
    crate::validate_transaction_sql(sql)?;
    let statements = crate::split_statements(sql);
    if statements.len() < 2 || !batch_has_simple_boundaries(sql) {
        return Err(CoreError::message(
            "Cannot safely split this batch. Run the statements individually.",
        ));
    }
    let page_size = page_size.map(|size| size.clamp(1, MAX_QUERY_PAGE_SIZE));
    let mut total = QueryTimings {
        prepare_ms: 0.0,
        metadata_ms: 0.0,
        execute_fetch_ms: 0.0,
        decode_ms: 0.0,
        total_ms: 0.0,
        prepare_mode: PrepareMode::Separate,
        metadata_source: MetadataSource::NotNeeded,
        metadata_queries: 0,
        command: None,
    };
    let mut last = QueryResult::command(0, 0);
    for range in statements {
        check_query_cancelled(cancelled)?;
        let limited = page_size.and_then(|size| auto_limit_sql(&range.text, offset, size));
        let sent = limited.as_deref().unwrap_or(&range.text);
        let invalidates =
            crate::classify_statement(&range.text) != crate::StatementKind::SelectLike;
        if invalidates {
            reflection.invalidate();
        }
        let start = Instant::now();
        observer.started(sent);
        let result = execute_reflected(
            client,
            sent,
            limited.as_ref().and(page_size),
            cancelled,
            reflection,
            Some(observer),
        )
        .await;
        if invalidates {
            reflection.invalidate();
        }
        observer.progress(QueryStage::SavingHistory);
        last = match result {
            Ok(result) => result,
            Err(error) => {
                let position = original_error_position(&error).map(|pos| {
                    let before = sql[..range.start].chars().count();
                    let mut local = pos.saturating_sub(1);
                    if let Some((at, clause)) = limited
                        .as_ref()
                        .and_then(|_| auto_limit_clause(&range.text, offset, page_size?))
                    {
                        local -= local
                            .saturating_sub(range.text[..at].chars().count())
                            .min(clause.len());
                    }
                    before + local + 1
                });
                observer.batch_error(&range, sent, &error, start.elapsed().as_millis(), position);
                return Err(error);
            }
        };
        if let Some(t) = &last.timings {
            total.prepare_ms += t.prepare_ms;
            total.metadata_ms += t.metadata_ms;
            total.execute_fetch_ms += t.execute_fetch_ms;
            total.decode_ms += t.decode_ms;
            total.total_ms += t.total_ms;
            total.metadata_queries += t.metadata_queries;
            if t.metadata_source != MetadataSource::NotNeeded {
                total.metadata_source = t.metadata_source;
            }
        }
        observer.batch_result(&range, sent, &mut last);
    }
    last.duration_ms = total.total_ms as u128;
    last.timings = Some(total);
    Ok(last)
}

fn original_error_position(error: &CoreError) -> Option<usize> {
    let CoreError::Postgres(pg) = error else {
        return None;
    };
    match pg.as_db_error()?.position()? {
        tokio_postgres::error::ErrorPosition::Original(position) => Some(*position as usize),
        _ => None, // Internal positions refer to a function's own SQL.
    }
}

async fn execute_simple(
    client: &PgClient,
    sql: &str,
    statements: Vec<StatementRange>,
    start: Instant,
    offset: usize,
    page_size: Option<usize>,
    observer: Option<&dyn StatementObserver>,
) -> Result<QueryResult, CoreError> {
    let (sent_sql, segments) = prepare_batch(sql, statements, offset, page_size);
    let mut index = 0;
    let mut statement_start = start;
    if let Some(observer) = observer {
        observer.started(sent_sql[segments[0].sent.clone()].trim());
        observer.progress(QueryStage::ExecutingBatch);
    }
    let messages = client.simple_query_raw(&sent_sql).await?;
    let mut messages = std::pin::pin!(messages);
    let mut columns = Vec::new();
    let mut rows = Vec::new();
    let mut last = QueryResult::command(0, 0);
    let mut history_time = Duration::ZERO;
    loop {
        let message = match messages.try_next().await {
            Ok(Some(message)) => message,
            Ok(None) => break,
            Err(error) => {
                let error = CoreError::from(error);
                let sent_position = original_error_position(&error);
                let sent_byte = sent_position.and_then(|position| {
                    sent_sql
                        .char_indices()
                        .map(|(byte, _)| byte)
                        .chain(std::iter::once(sent_sql.len()))
                        .nth(position.saturating_sub(1))
                });
                // PostgreSQL parses the entire batch before executing it. An
                // initial syntax error can belong to a later statement.
                let failed = sent_byte
                    .filter(|_| index == 0)
                    .and_then(|byte| {
                        segments
                            .iter()
                            .find(|segment| byte < segment.sent.end)
                            .or_else(|| segments.last())
                    })
                    .or_else(|| segments.get(index));
                if let (Some(observer), Some(failed)) = (observer, failed) {
                    let original_position = sent_byte.map(|byte| {
                        let added_bytes: usize = segments
                            .iter()
                            .filter_map(|segment| segment.inserted_limit.as_ref())
                            .map(|limit| byte.saturating_sub(limit.start).min(limit.len()))
                            .sum();
                        sql[..byte - added_bytes].chars().count() + 1
                    });
                    observer.batch_error(
                        &failed.statement,
                        sent_sql[failed.sent.clone()].trim(),
                        &error,
                        statement_start.elapsed().as_millis(),
                        original_position,
                    );
                }
                return Err(error);
            }
        };
        match message {
            SimpleQueryMessage::RowDescription(description) => {
                // SimpleColumn exposes only the name. Leave the PostgreSQL
                // type and source column unknown.
                columns = description
                    .iter()
                    .map(|column| ColumnMeta {
                        name: column.name().to_string(),
                        source_name: None,
                        type_oid: 0,
                        type_name: String::new(),
                        is_enum: false,
                        table_oid: None,
                        table_schema: None,
                        table_name: None,
                        column_id: None,
                        nullable: None,
                        generated: false,
                        identity: false,
                        has_default: false,
                        primary_key: false,
                    })
                    .collect();
            }
            SimpleQueryMessage::Row(row) => {
                let mut object = serde_json::Map::new();
                for (index, column) in row.columns().iter().enumerate() {
                    object.insert(
                        column.name().to_string(),
                        row.get(index).map(Value::from).unwrap_or(Value::Null),
                    );
                }
                rows.push(Value::Object(object));
            }
            SimpleQueryMessage::CommandComplete(affected) => {
                let segment = segments.get(index);
                let applied_limit = segment
                    .filter(|segment| segment.inserted_limit.is_some())
                    .and(page_size);
                let has_more = applied_limit.is_some_and(|limit| rows.len() > limit);
                if let Some(limit) = applied_limit {
                    rows.truncate(limit);
                }
                last = QueryResult {
                    columns: std::mem::take(&mut columns),
                    // Some commands (e.g. EXPLAIN) return rows without a count
                    // in the completion tag. Use the rows we actually received.
                    row_count: if applied_limit.is_some() || affected == 0 {
                        rows.len()
                    } else {
                        affected as usize
                    },
                    rows: std::mem::take(&mut rows),
                    auto_limited: applied_limit.is_some(),
                    has_more,
                    ..QueryResult::command(0, statement_start.elapsed().as_millis())
                };
                let save_start = Instant::now();
                if let (Some(observer), Some(segment)) = (observer, segment) {
                    observer.batch_result(
                        &segment.statement,
                        sent_sql[segment.sent.clone()].trim(),
                        &mut last,
                    );
                }
                history_time += save_start.elapsed();
                index += 1;
                statement_start = Instant::now();
                if let (Some(observer), Some(segment)) = (observer, segments.get(index)) {
                    observer.started(sent_sql[segment.sent.clone()].trim());
                }
            }
            _ => {}
        }
    }

    let total_ms = start.elapsed().saturating_sub(history_time).as_secs_f64() * 1000.0;
    last.duration_ms = total_ms as u128;
    last.timings = Some(QueryTimings {
        prepare_ms: 0.0,
        metadata_ms: 0.0,
        execute_fetch_ms: total_ms,
        decode_ms: 0.0,
        total_ms,
        prepare_mode: PrepareMode::Separate,
        metadata_source: MetadataSource::NotNeeded,
        metadata_queries: 0,
        command: None,
    });
    Ok(last)
}

pub async fn connect_client(fields: &ConnectionFields) -> Result<PgClient, CoreError> {
    fields.options.validate()?;
    let mut config = postgres_config(fields);
    let timeout = Duration::from_secs(fields.options.connect_timeout_seconds.into());

    if fields.ssl {
        config.ssl_mode(SslMode::Require);
        let (client, connection) =
            tokio::time::timeout(timeout, config.connect(make_tls_connector()))
                .await
                .map_err(|_| CoreError::message("Connection timed out during setup."))??;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(client)
    } else {
        config.ssl_mode(SslMode::Disable);
        let (client, connection) = tokio::time::timeout(timeout, config.connect(NoTls))
            .await
            .map_err(|_| CoreError::message("Connection timed out during setup."))??;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(client)
    }
}

fn postgres_config(fields: &ConnectionFields) -> PgConfig {
    let mut config = PgConfig::new();
    config
        .host(&fields.host)
        .port(fields.port)
        .user(&fields.username)
        .dbname(&fields.database)
        .application_name("catabase")
        .connect_timeout(Duration::from_secs(
            fields.options.connect_timeout_seconds.into(),
        ));
    let parameters = fields.options.startup_parameters();
    if !parameters.is_empty() {
        config.options(parameters);
    }
    if let Some(password) = &fields.password {
        config.password(password);
    }
    config
}

pub async fn cancel_query_token(token: PgCancelToken, ssl: bool) -> Result<(), CoreError> {
    if ssl {
        token.cancel_query(make_tls_connector()).await?;
    } else {
        token.cancel_query(NoTls).await?;
    }
    Ok(())
}

fn make_tls_connector() -> MakeRustlsConnect {
    let certs = rustls_native_certs::load_native_certs();
    let mut root_store = rustls::RootCertStore::empty();
    root_store.add_parsable_certificates(certs.certs);
    let tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();
    MakeRustlsConnect::new(tls_config)
}

pub(crate) fn row_to_json(row: &Row) -> Result<Value, CoreError> {
    let mut object = serde_json::Map::new();
    for (index, column) in row.columns().iter().enumerate() {
        object.insert(
            column.name().to_string(),
            cell_to_json(row, index, column.type_())?,
        );
    }
    Ok(Value::Object(object))
}

fn cell_to_json(row: &Row, index: usize, ty: &Type) -> Result<Value, CoreError> {
    if matches!(ty.kind(), Kind::Enum(_)) {
        return match row.try_get::<_, Option<EnumLabel<'_>>>(index) {
            Ok(Some(label)) => Ok(Value::String(label.0.into())),
            Ok(None) => Ok(Value::Null),
            Err(error) => Err(CoreError::message(format!(
                "Failed to decode a value of enum type {} after executing the SQL ({error}).",
                ty.name()
            ))),
        };
    }
    if matches!(ty.kind(), Kind::Array(_)) {
        return Ok(match row.try_get::<_, Option<arrays::PgArray>>(index) {
            Ok(Some(value)) => Value::String(value.0),
            Ok(None) => Value::Null,
            Err(_) => Value::String(format!("<{}>", ty.name())),
        });
    }
    macro_rules! get_optional {
        ($type:ty) => {
            row.try_get::<usize, Option<$type>>(index)
                .ok()
                .flatten()
                .map(|value| json!(value))
                .unwrap_or(Value::Null)
        };
    }

    Ok(match *ty {
        Type::BOOL => get_optional!(bool),
        Type::INT2 => get_optional!(i16),
        Type::INT4 => get_optional!(i32),
        Type::INT8 => row
            .try_get::<_, Option<i64>>(index)
            .ok()
            .flatten()
            .map(|value| Value::String(value.to_string()))
            .unwrap_or(Value::Null),
        Type::NUMERIC => row
            .try_get::<_, Option<ExactNumeric>>(index)
            .ok()
            .flatten()
            .map(|value| Value::String(value.0))
            .unwrap_or(Value::Null),
        Type::FLOAT4 => get_optional!(f32),
        Type::FLOAT8 => get_optional!(f64),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => get_optional!(String),
        Type::UUID => row
            .try_get::<usize, Option<Uuid>>(index)
            .ok()
            .flatten()
            .map(|value| Value::String(value.to_string()))
            .unwrap_or(Value::Null),
        Type::JSON | Type::JSONB => row
            .try_get::<usize, Option<RawJson>>(index)
            .ok()
            .flatten()
            .map(|value| Value::String(value.0))
            .unwrap_or(Value::Null),
        Type::DATE => row
            .try_get::<usize, Option<NaiveDate>>(index)
            .ok()
            .flatten()
            .map(|value| Value::String(value.to_string()))
            .unwrap_or(Value::Null),
        Type::TIMESTAMP => row
            .try_get::<usize, Option<NaiveDateTime>>(index)
            .ok()
            .flatten()
            .map(|value| Value::String(value.to_string()))
            .unwrap_or(Value::Null),
        Type::TIMESTAMPTZ => row
            .try_get::<usize, Option<DateTime<Utc>>>(index)
            .ok()
            .flatten()
            .map(|value| Value::String(value.to_rfc3339()))
            .unwrap_or(Value::Null),
        Type::INTERVAL => row
            .try_get::<_, Option<interval::PgInterval>>(index)?
            .map_or(Value::Null, |value| Value::String(value.to_string())),
        _ => row
            .try_get::<usize, Option<String>>(index)
            .ok()
            .flatten()
            .map(Value::String)
            .unwrap_or(Value::String(format!("<{}>", ty.name()))),
    })
}

fn quote_ident(input: &str) -> String {
    format!("\"{}\"", input.replace('"', "\"\""))
}

/// PostgreSQL NUMERIC uses base-10,000 digits. Decode directly into text to avoid
/// passing exact decimals or large integers through JavaScript's IEEE-754 Number.
struct ExactNumeric(String);

struct RawJson(String);

struct EnumLabel<'a>(&'a str);

impl<'a> FromSql<'a> for EnumLabel<'a> {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        // PostgreSQL's enum_send writes the label in the binary format too.
        // The server can add or rename labels after the driver caches the type.
        Ok(Self(std::str::from_utf8(raw)?))
    }

    fn accepts(ty: &Type) -> bool {
        matches!(ty.kind(), Kind::Enum(_))
    }
}

impl<'a> FromSql<'a> for RawJson {
    fn from_sql(
        ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let text = if *ty == Type::JSONB {
            if raw.first() != Some(&1) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Unsupported JSONB format",
                )
                .into());
            }
            &raw[1..]
        } else {
            raw
        };
        Ok(Self(std::str::from_utf8(text)?.to_string()))
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::JSON || *ty == Type::JSONB
    }
}

impl<'a> FromSql<'a> for ExactNumeric {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        decode_numeric(raw).map(Self).map_err(Into::into)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }
}

fn decode_numeric(raw: &[u8]) -> Result<String, std::io::Error> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Invalid PostgreSQL numeric value",
        )
    };
    if raw.len() < 8 {
        return Err(invalid());
    }
    let count = u16::from_be_bytes([raw[0], raw[1]]) as usize;
    let weight = i16::from_be_bytes([raw[2], raw[3]]) as i32;
    let sign = u16::from_be_bytes([raw[4], raw[5]]);
    let scale = u16::from_be_bytes([raw[6], raw[7]]) as usize;
    match sign {
        0xc000 => return Ok("NaN".into()),
        0xd000 => return Ok("Infinity".into()),
        0xf000 => return Ok("-Infinity".into()),
        0 | 0x4000 => {}
        _ => return Err(invalid()),
    }
    if raw.len() != 8 + count * 2 {
        return Err(invalid());
    }
    let digits = raw[8..]
        .chunks_exact(2)
        .map(|part| u16::from_be_bytes([part[0], part[1]]))
        .collect::<Vec<_>>();
    if digits.iter().any(|digit| *digit > 9999) {
        return Err(invalid());
    }
    let digit_at = |power: i32| -> u16 {
        let index = weight - power;
        if index < 0 {
            0
        } else {
            digits.get(index as usize).copied().unwrap_or(0)
        }
    };
    let mut integer = String::new();
    if weight < 0 {
        integer.push('0');
    } else {
        for power in (0..=weight).rev() {
            integer.push_str(&format!("{:04}", digit_at(power)));
        }
        let trimmed = integer.trim_start_matches('0');
        integer = if trimmed.is_empty() {
            "0".into()
        } else {
            trimmed.to_string()
        };
    }
    if scale > 0 {
        let mut fraction = String::new();
        for index in 1..=scale.div_ceil(4) {
            fraction.push_str(&format!("{:04}", digit_at(-(index as i32))));
        }
        fraction.truncate(scale);
        integer.push('.');
        integer.push_str(&fraction);
    }
    if sign == 0x4000 {
        integer.insert(0, '-');
    }
    Ok(integer)
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    #[test]
    fn legacy_schema_items_default_to_empty_keys_indexes_and_constraints() {
        let item: SchemaItem = serde_json::from_value(json!({
            "schema": "public", "name": "properties", "kind": "table", "columns": []
        }))
        .unwrap();
        assert!(item.foreign_keys.is_empty());
        assert!(item.indexes.is_empty());
        assert!(item.constraints.is_empty());
    }

    #[test]
    fn foreign_key_wire_metadata_preserves_ordered_composite_column_pairs() {
        let key = SchemaForeignKey {
            name: "parent_fk".into(),
            columns: vec!["parent_id".into(), "tenant_id".into()],
            referenced_schema: "pms".into(),
            referenced_table: "parents".into(),
            referenced_columns: vec!["id".into(), "tenant".into()],
        };
        let encoded = serde_json::to_value(&key).unwrap();
        assert_eq!(encoded["referencedSchema"], "pms");
        assert_eq!(encoded["columns"], json!(["parent_id", "tenant_id"]));
        assert_eq!(encoded["referencedColumns"], json!(["id", "tenant"]));
        assert_eq!(
            serde_json::from_value::<SchemaForeignKey>(encoded).unwrap(),
            key
        );
    }
}

#[cfg(test)]
mod numeric_tests {
    use super::*;

    fn numeric(weight: i16, sign: u16, scale: u16, digits: &[u16]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(digits.len() as u16).to_be_bytes());
        bytes.extend_from_slice(&weight.to_be_bytes());
        bytes.extend_from_slice(&sign.to_be_bytes());
        bytes.extend_from_slice(&scale.to_be_bytes());
        for digit in digits {
            bytes.extend_from_slice(&digit.to_be_bytes());
        }
        bytes
    }

    #[test]
    fn numeric_preserves_large_values_scale_and_fractional_zero_groups() {
        assert_eq!(
            decode_numeric(&numeric(4, 0, 0, &[922, 3372, 368, 5477, 5807])).unwrap(),
            "9223372036854775807"
        );
        assert_eq!(
            decode_numeric(&numeric(0, 0x4000, 8, &[12, 3456, 7890])).unwrap(),
            "-12.34567890"
        );
        assert_eq!(
            decode_numeric(&numeric(-2, 0, 8, &[1])).unwrap(),
            "0.00000001"
        );
        assert_eq!(
            decode_numeric(&numeric(2, 0, 2, &[12])).unwrap(),
            "1200000000.00"
        );
        assert_eq!(decode_numeric(&numeric(0, 0, 3, &[])).unwrap(), "0.000");
    }

    #[test]
    fn numeric_handles_special_values_and_rejects_malformed_input() {
        assert_eq!(decode_numeric(&numeric(0, 0xc000, 0, &[])).unwrap(), "NaN");
        assert_eq!(
            decode_numeric(&numeric(0, 0xf000, 0, &[])).unwrap(),
            "-Infinity"
        );
        assert!(decode_numeric(&[0, 0]).is_err());
        assert!(decode_numeric(&numeric(0, 0, 0, &[10000])).is_err());
    }

    #[test]
    fn json_keeps_exact_number_literals_and_literal_null() {
        let raw = br#"{"number":9223372036854775807,"decimal":0.123456789012345678901}"#;
        assert_eq!(
            RawJson::from_sql(&Type::JSON, raw).unwrap().0.as_bytes(),
            raw
        );
        assert_eq!(
            RawJson::from_sql(&Type::JSONB, b"\x01null").unwrap().0,
            "null"
        );
        assert!(RawJson::from_sql(&Type::JSONB, b"\x02{}").is_err());
    }

    #[test]
    fn legacy_results_default_to_decoded_json_values() {
        let result: QueryResult = serde_json::from_value(json!({
            "columns": [], "rows": [{"payload": "null"}], "rowCount": 1,
            "durationMs": 0, "autoLimited": false, "hasMore": false
        }))
        .unwrap();
        assert!(!result.json_values_as_text);
        assert!(result.timings.is_none());
        assert!(result.row_keys.is_empty());
        assert_eq!(result.rows[0]["payload"], "null");
    }

    #[test]
    fn timing_details_keep_fractional_milliseconds_and_use_camel_case() {
        let timing = QueryTimings {
            prepare_ms: 1.25,
            metadata_ms: 0.01,
            execute_fetch_ms: 3.5,
            decode_ms: 0.24,
            total_ms: 5.0,
            prepare_mode: PrepareMode::Separate,
            metadata_source: MetadataSource::Cache,
            metadata_queries: 0,
            command: Some(CommandTimings {
                setup_ms: 2.0,
                history_ms: 1.0,
                total_ms: 8.0,
            }),
        };
        let encoded = serde_json::to_value(&timing).unwrap();
        assert_eq!(encoded["prepareMs"], 1.25);
        assert_eq!(encoded["metadataSource"], "cache");
        assert_eq!(encoded["metadataQueries"], 0);
        assert_eq!(encoded["command"]["historyMs"], 1.0);
        let restored: QueryTimings = serde_json::from_value(encoded).unwrap();
        assert_eq!(restored.total_ms, 5.0);
        assert_eq!(restored.prepare_mode, PrepareMode::Separate);
        let mut legacy = serde_json::to_value(&timing).unwrap();
        legacy.as_object_mut().unwrap().remove("prepareMode");
        let restored: QueryTimings = serde_json::from_value(legacy).unwrap();
        assert_eq!(restored.prepare_mode, PrepareMode::Separate);
    }

    #[test]
    fn cancellation_remains_effective_after_preparation_or_metadata_work() {
        let flag = AtomicBool::new(false);
        assert!(check_query_cancelled(Some(&flag)).is_ok());
        flag.store(true, Ordering::Release);
        let error = check_query_cancelled(Some(&flag)).unwrap_err();
        assert_eq!(error.pg_info().unwrap().code.as_deref(), Some("57014"));
        assert!(check_query_cancelled(None).is_ok());
    }
}
