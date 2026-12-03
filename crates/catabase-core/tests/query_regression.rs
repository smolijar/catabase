use std::{
    error::Error,
    sync::{Mutex, atomic::AtomicBool},
    time::Duration,
};

use catabase_core::{
    ConnectionFields, CoreError, PgClient, QueryResult, QueryStage, ReflectionCache, RowUpdate,
    StatementHistory, StatementObserver, Storage, apply_row_updates, connect_client,
    execute_on_client_observed,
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
