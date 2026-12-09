use std::{
    error::Error,
    sync::{Mutex, atomic::AtomicBool},
    time::Duration,
};

use catabase_core::{
    ConnectionFields, CoreError, PgClient, QueryResult, QueryStage, ReflectionCache, RowUpdate,
    StatementHistory, StatementObserver, Storage, apply_row_updates, connect_client,
    execute_on_client_observed, sql::result_count_sql,
};
use serde_json::json;

#[derive(Default)]
struct StageRecorder(Mutex<Vec<QueryStage>>);

impl StatementObserver for StageRecorder {
    fn started(&self, _: &str) {}

    fn finished(&self, _: &str, _: Result<&QueryResult, &CoreError>, _: u128) {}

    fn progress(&self, stage: QueryStage) {
        self.0.lock().unwrap().push(stage);
    }
}

async fn fixture_client() -> Result<PgClient, Box<dyn Error>> {
    let fields = ConnectionFields {
        host: "127.0.0.1".into(),
        port: std::env::var("CATABASE_TEST_POSTGRES_PORT")?.parse()?,
        database: "catabase_test".into(),
        username: "catabase_test".into(),
        password: Some("catabase_test".into()),
        ..ConnectionFields::default()
    };
    Ok(connect_client(&fields).await?)
}

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn interval_results_match_postgres_text_and_keep_array_values() -> Result<(), Box<dyn Error>>
{
    let client = fixture_client().await?;
    client.batch_execute("SET IntervalStyle = postgres").await?;
    let cache = ReflectionCache::default();
    let sql = "SELECT duration, duration::text AS server_text, ARRAY[duration, NULL] AS durations
               FROM (VALUES
                 (1, TIMESTAMPTZ '2026-12-07 17:26:10.123456+00' - TIMESTAMPTZ '2026-12-07 11:00:00+00'),
                 (2, INTERVAL '1 year 2 mons -3 days +26:04:05.123456'),
                 (3, INTERVAL '-1 mon +2 days -00:00:00.000001'),
                 (4, INTERVAL '0'),
                 (5, NULL::interval)
               ) AS samples(id, duration) ORDER BY id";
    let result = execute_on_client_observed(&client, sql, 0, 200, None, &cache, None).await?;
    assert_eq!(result.columns[0].type_name, "interval");
    assert_eq!(result.rows.len(), 5);
    assert_eq!(result.rows[0]["duration"], "06:26:10.123456");
    for row in result.rows {
        assert_eq!(row["duration"], row["server_text"]);
        let array = match row["server_text"].as_str() {
            Some(duration) => format!(r#"{{"{duration}",NULL}}"#),
            None => "{NULL,NULL}".into(),
        };
        assert_eq!(row["durations"], array);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn count_reports_the_full_query_cardinality_instead_of_the_loaded_page()
-> Result<(), Box<dyn Error>> {
    let client = fixture_client().await?;
    let reflection = ReflectionCache::default();
    let source = "WITH sample AS (SELECT i % 12 AS bucket FROM generate_series(1, 200) AS t(i) ORDER BY i LIMIT 120)
                  SELECT bucket FROM sample WHERE bucket > 3 GROUP BY bucket HAVING count(*) = 10
                  UNION ALL SELECT 99 ORDER BY bucket; -- counted as one statement";
    let page = execute_on_client_observed(&client, source, 0, 3, None, &reflection, None).await?;
    assert_eq!(page.row_count, 3);
    assert!(page.has_more);

    client.batch_execute("BEGIN READ ONLY").await?;
    let sql = result_count_sql(source).unwrap();
    let count = execute_on_client_observed(&client, &sql, 0, None, None, &reflection, None).await?;
    assert_eq!(count.rows, [json!({"total_rows": "9"})]);
    assert!(!count.auto_limited);
    client.batch_execute("ROLLBACK").await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn reflected_relations_follow_the_servers_search_path() -> Result<(), Box<dyn Error>> {
    let client = fixture_client().await?;
    client
        .batch_execute(
            "BEGIN;
             CREATE SCHEMA completion_ledger;
             CREATE TABLE public.completion_users (id integer PRIMARY KEY);
             CREATE TABLE public.completion_accounts (user_id integer REFERENCES public.completion_users);
             CREATE TABLE completion_ledger.completion_accounts (ledger_id integer);
             SET LOCAL search_path = public, completion_ledger;",
        )
        .await?;
    let reflection = ReflectionCache::default();
    let public_first = reflection.refresh(&client).await?;
    let public_accounts = public_first
        .schemas
        .iter()
        .find(|item| item.schema == "public" && item.name == "completion_accounts")
        .unwrap();
    assert_eq!(public_accounts.visible_in_search_path, Some(true));
    assert_eq!(public_accounts.foreign_keys[0].columns, ["user_id"]);
    assert_eq!(
        public_first
            .schemas
            .iter()
            .find(|item| item.schema == "completion_ledger" && item.name == "completion_accounts")
            .unwrap()
            .visible_in_search_path,
        Some(false)
    );

    client
        .batch_execute("SET LOCAL search_path = completion_ledger, public")
        .await?;
    let ledger_first = reflection.refresh(&client).await?;
    let accounts: Vec<_> = ledger_first
        .schemas
        .iter()
        .filter(|item| {
            item.name == "completion_accounts" && item.visible_in_search_path == Some(true)
        })
        .collect();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].schema, "completion_ledger");
    assert_eq!(accounts[0].columns[0].name, "ledger_id");
    client.batch_execute("ROLLBACK").await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn cold_enum_query_fetches_all_rows_exactly_once() -> Result<(), Box<dyn Error>> {
    let client = fixture_client().await?;
    client
        .batch_execute(
            "BEGIN;
             CREATE TEMP SEQUENCE catabase_enum_execution_probe;
             CREATE TYPE pg_temp.catabase_enum_probe AS ENUM ('ready');",
        )
        .await?;
    let reflection = ReflectionCache::default();
    let storage = Storage::in_memory()?;
    let stages = StageRecorder::default();
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, "fixture", &notify).with_observer(&stages);

    // Wide rows fill the driver's response buffer while it looks up the cold enum.
    // See https://github.com/rust-postgres/rust-postgres/pull/1348.
    let sql = "SELECT 'ready'::pg_temp.catabase_enum_probe AS status,
                      repeat('x', 8192) AS payload,
                      nextval('pg_temp.catabase_enum_execution_probe') AS execution
               FROM generate_series(1, 128)";
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        execute_on_client_observed(&client, sql, 0, 200, None, &reflection, Some(&history)),
    )
    .await
    .expect("query with an uncached enum should finish")?;
    assert_eq!(result.rows.len(), 128);
    assert_eq!(result.columns[0].type_name, "catabase_enum_probe");
    assert!(result.columns[0].is_enum);
    assert!(result.rows.iter().all(|row| row["status"] == "ready"));
    let executions: i64 = client
        .query_one(
            "SELECT last_value FROM pg_temp.catabase_enum_execution_probe",
            &[],
        )
        .await?
        .get(0);
    assert_eq!(executions, 128, "each row advances the sequence once");
    assert_eq!(
        *stages.0.lock().unwrap(),
        [
            QueryStage::PreparingSql,
            QueryStage::LoadingMetadata,
            QueryStage::ExecutingSql,
            QueryStage::DecodingRows,
            QueryStage::SavingHistory
        ]
    );
    client.batch_execute("ROLLBACK").await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn enum_values_round_trip_and_batch_types_remain_unknown() -> Result<(), Box<dyn Error>> {
    let client = fixture_client().await?;
    client
        .batch_execute(
            "BEGIN;
             CREATE TEMP TABLE enum_rows (id int PRIMARY KEY);
             CREATE TYPE pg_temp.enum_status AS ENUM ('verified', 'NULL', ' k ověření ');
             ALTER TABLE enum_rows ADD COLUMN status pg_temp.enum_status DEFAULT 'verified';
             INSERT INTO enum_rows VALUES (1, 'verified'), (2, 'NULL'), (3, NULL);",
        )
        .await?;
    let cache = ReflectionCache::default();
    let sql = "SELECT id, status, status::text AS label FROM enum_rows ORDER BY id";
    let single = execute_on_client_observed(&client, sql, 0, 200, None, &cache, None).await?;
    assert_eq!(
        single.rows,
        [
            json!({"id": 1, "status": "verified", "label": "verified"}),
            json!({"id": 2, "status": "NULL", "label": "NULL"}),
            json!({"id": 3, "status": null, "label": null})
        ]
    );
    let status = &single.columns[1];
    assert_eq!(status.source_name.as_deref(), Some("status"));
    assert_eq!(status.type_name, "enum_status");
    assert!(status.is_enum);
    assert_eq!(single.columns[2].type_name, "text");
    assert!(!single.columns[2].is_enum);

    let batch = execute_on_client_observed(
        &client,
        &format!("SELECT 1; {sql}"),
        0,
        200,
        None,
        &cache,
        None,
    )
    .await?;
    assert_eq!(batch.rows.len(), single.rows.len());
    for (batch_row, typed_row) in batch.rows.iter().zip(&single.rows) {
        assert_eq!(batch_row["status"], typed_row["status"]);
    }
    assert!(batch.columns.iter().all(|column| {
        column.type_oid == 0 && column.type_name.is_empty() && column.source_name.is_none()
    }));

    let cancelled = AtomicBool::new(false);
    let mut update = RowUpdate {
        schema: status.table_schema.clone().unwrap(),
        table: status.table_name.clone().unwrap(),
        key_columns: vec!["id".into()],
        original: json!({"id": 1, "status": "verified"})
            .as_object()
            .unwrap()
            .clone(),
        values: json!({"status": "invalid"}).as_object().unwrap().clone(),
        default_columns: Vec::new(),
        overwrite_changed_cells: false,
    };
    let invalid = apply_row_updates(&client, std::slice::from_ref(&update), true, &cancelled)
        .await
        .unwrap_err();
    assert!(matches!(
        invalid,
        CoreError::Postgres(error) if error.code().is_some_and(|code| code.code() == "22P02")
    ));

    update.values.insert("status".into(), json!(" k ověření "));
    assert_eq!(
        apply_row_updates(&client, std::slice::from_ref(&update), true, &cancelled)
            .await?
            .updated_rows,
        1
    );
    let edited = execute_on_client_observed(&client, sql, 0, 200, None, &cache, None).await?;
    assert_eq!(edited.rows[0]["status"], " k ověření ");
    assert_eq!(edited.rows[1..], single.rows[1..]);
    assert!(
        apply_row_updates(&client, std::slice::from_ref(&update), true, &cancelled)
            .await
            .is_err(),
        "the original label must still match"
    );

    update
        .original
        .insert("status".into(), json!(" k ověření "));
    update.values.clear();
    update.default_columns = vec!["status".into()];
    let completed = apply_row_updates(&client, &[update], true, &cancelled).await?;
    assert_eq!(
        completed.default_values,
        vec![Some(json!({"status": "verified"}))]
    );
    client.batch_execute("ROLLBACK").await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn batch_limits_each_eligible_statement_and_records_the_sql_sent()
-> Result<(), Box<dyn Error>> {
    let client = fixture_client().await?;
    client
        .batch_execute("CREATE TEMP TABLE batch_limit_rows (n int)")
        .await?;
    let storage = Storage::in_memory()?;
    let cache = ReflectionCache::default();
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, "fixture", &notify).collect_batch_results();
    let select = "SELECT n FROM generate_series(1, 5) AS n ORDER BY n";
    let sql = format!(
        "{select};\n{select} -- trailing comment žába\n;\n{select} LIMIT 4;\n\
         INSERT INTO batch_limit_rows SELECT n FROM generate_series(1, 5) AS n RETURNING n;\n\
         EXPLAIN (ANALYZE, FORMAT JSON) {select};"
    );
    execute_on_client_observed(&client, &sql, 0, 2, None, &cache, Some(&history)).await?;
    let results = history.take_batch_results();
    let entries = storage.history_page(None, 0, 10)?.entries;
    assert_eq!(results.len(), 5);
    assert_eq!(entries.len(), results.len());
    for (index, item) in results.iter().enumerate() {
        assert_eq!(
            item.statement.text,
            sql[item.statement.start..item.statement.end].trim()
        );
        let result = item.result.as_ref().unwrap();
        let saved_query = &entries[entries.len() - 1 - index].query;
        if index < 2 {
            assert!(result.auto_limited && result.has_more);
            assert_eq!(result.row_count, 2);
            assert_eq!(result.rows, [json!({"n": "1"}), json!({"n": "2"})]);
            let executed = item.executed_sql.as_ref().unwrap();
            assert!(executed.starts_with(&format!("{select} LIMIT 3 OFFSET 0")));
            assert_eq!(saved_query, executed);
        } else {
            assert!(!result.auto_limited && !result.has_more);
            assert_eq!(saved_query, &item.statement.text);
        }
    }
    assert_eq!(results[2].result.as_ref().unwrap().rows.len(), 4);
    assert_eq!(results[3].result.as_ref().unwrap().rows.len(), 5);
    let plan = results[4].result.as_ref().unwrap().rows[0]["QUERY PLAN"]
        .as_str()
        .unwrap();
    let plan: serde_json::Value = serde_json::from_str(plan)?;
    assert_eq!(plan[0]["Plan"]["Actual Rows"], 5);

    let disabled = execute_on_client_observed(
        &client,
        &format!("{select}; {select}"),
        0,
        None,
        None,
        &cache,
        None,
    )
    .await?;
    assert!(!disabled.auto_limited && !disabled.has_more);
    assert_eq!(disabled.row_count, 5);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn limited_batch_preserves_atomicity_and_original_error_positions()
-> Result<(), Box<dyn Error>> {
    let client = fixture_client().await?;
    client
        .batch_execute("CREATE TEMP TABLE batch_limit_rollback (n int)")
        .await?;
    let storage = Storage::in_memory()?;
    let cache = ReflectionCache::default();
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, "fixture", &notify).collect_batch_results();
    let sql = "INSERT INTO batch_limit_rollback VALUES (1);\n\
               SELECT 'ž🙂' FROM generate_series(1, 4);\n\
               SELECT missing_column FROM batch_limit_rollback;\n\
               INSERT INTO batch_limit_rollback VALUES (2);";
    let error = execute_on_client_observed(&client, sql, 0, 2, None, &cache, Some(&history))
        .await
        .unwrap_err();
    assert_eq!(error.pg_info().unwrap().code.as_deref(), Some("42703"));
    let expected_position = sql[..sql.find("missing_column").unwrap()].chars().count() + 1;
    assert_eq!(
        history.batch_error_position(),
        Some(Some(expected_position))
    );
    let results = history.take_batch_results();
    assert_eq!(results.len(), 3);
    assert_eq!(results[1].result.as_ref().unwrap().row_count, 2);
    assert!(results[2].result.is_none());
    assert!(
        results[2]
            .statement
            .text
            .starts_with("SELECT missing_column")
    );
    assert!(
        results[2]
            .executed_sql
            .as_ref()
            .unwrap()
            .ends_with("LIMIT 3 OFFSET 0;")
    );
    let count: i64 = client
        .query_one("SELECT count(*) FROM batch_limit_rollback", &[])
        .await?
        .get(0);
    assert_eq!(
        count, 0,
        "the failed batch must roll back its earlier insert"
    );

    let history = StatementHistory::new(&storage, "fixture", &notify).collect_batch_results();
    let syntax_sql = "SELECT 'ž🙂' FROM generate_series(1, 4);\n\
                      SELECT * FROM (SELECT 1) a LEFT JOIN (SELECT 2) b;";
    let syntax_error =
        execute_on_client_observed(&client, syntax_sql, 0, 2, None, &cache, Some(&history))
            .await
            .unwrap_err();
    assert_eq!(
        syntax_error.pg_info().unwrap().code.as_deref(),
        Some("42601")
    );
    let failed = history.take_batch_results();
    assert_eq!(
        failed.len(),
        1,
        "syntax errors abort the batch before any execution"
    );
    assert!(failed[0].statement.text.starts_with("SELECT *"));
    assert_eq!(
        history.batch_error_position(),
        Some(Some(syntax_sql.chars().count()))
    );
    Ok(())
}
