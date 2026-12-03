use std::{error::Error, sync::Mutex, time::Duration};

use catabase_core::{
    ConnectionFields, CoreError, QueryResult, QueryStage, ReflectionCache, StatementHistory,
    StatementObserver, Storage, connect_client, execute_on_client_observed,
};

#[derive(Default)]
struct StageRecorder(Mutex<Vec<QueryStage>>);

impl StatementObserver for StageRecorder {
    fn started(&self, _: &str) {}

    fn finished(&self, _: &str, _: Result<&QueryResult, &CoreError>, _: u128) {}

    fn progress(&self, stage: QueryStage) {
        self.0.lock().unwrap().push(stage);
    }
}

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn cold_enum_query_fetches_all_rows_exactly_once() -> Result<(), Box<dyn Error>> {
    let fields = ConnectionFields {
        host: "127.0.0.1".into(),
        port: std::env::var("CATABASE_TEST_POSTGRES_PORT")?.parse()?,
        database: "catabase_test".into(),
        username: "catabase_test".into(),
        password: Some("catabase_test".into()),
        ..ConnectionFields::default()
    };
    let client = connect_client(&fields).await?;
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
