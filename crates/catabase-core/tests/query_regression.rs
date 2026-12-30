use std::{
    error::Error,
    sync::{Mutex, atomic::AtomicBool},
    time::Duration,
};

use catabase_core::{
    CommitMode, ConnectionFields, CoreError, PgClient, QueryResult, QueryStage, ReflectionCache,
    RowUpdate, StatementHistory, StatementObserver, Storage, apply_row_updates, connect_client,
    execute_on_client_observed,
    row_updates::{EditContext, RowUpdatePreview, preview_row_updates},
    sql::result_count_sql,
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
async fn reviewed_sql_matches_history_and_rejects_changes_before_the_first_write()
-> Result<(), Box<dyn Error>> {
    let client = fixture_client().await?;
    client.batch_execute(
        "CREATE TEMP TABLE features (id int PRIMARY KEY, deployed bool, note text DEFAULT 'reset',
                                    tags text[], config jsonb);
         INSERT INTO features(id, deployed, tags, config, note)
         SELECT n, true, ARRAY['old'], '{}'::jsonb, NULL FROM generate_series(73, 74) n;
         CREATE TEMP SEQUENCE writes;
         CREATE FUNCTION pg_temp.track_write() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN PERFORM nextval('pg_temp.writes'); RETURN NEW; END $$;
         CREATE TRIGGER count_writes AFTER UPDATE ON features FOR EACH ROW EXECUTE FUNCTION pg_temp.track_write();"
    ).await?;
    let result = execute_on_client_observed(
        &client,
        "SELECT id, deployed AS enabled, note, tags, config FROM features ORDER BY id",
        0,
        200,
        None,
        &ReflectionCache::default(),
        None,
    )
    .await?;
    let key = &result.row_keys[0];
    let context = EditContext {
        connection_id: "fixture".into(),
        connection_updated_at: "revision".into(),
        transaction_id: None,
        commit_mode: CommitMode::Auto,
    };
    let mut updates = [73, 74].map(|id| RowUpdate {
        action: Default::default(),
        schema: key.schema.clone(),
        table: key.table.clone(),
        key_columns: key.columns.clone(),
        values: json!({"deployed":false}).as_object().unwrap().clone(),
        original: json!({"id":id, "deployed":true})
            .as_object()
            .unwrap()
            .clone(),
        default_columns: vec![],
        overwrite_changed_cells: false,
    });
    updates[1].values.insert(
        "config".into(),
        json!(r#"{"dollar":"$1's","big":9007199254740993}"#),
    );
    updates[1].values.insert("tags".into(), json!("{new}"));
    updates[1].default_columns.push("note".into());
    for column in ["config", "tags", "note"] {
        updates[1]
            .original
            .insert(column.into(), result.rows[1][column].clone());
    }
    let review = preview_row_updates(&updates, &result.columns, Some(key), context.clone())?;
    // Simulate the webview round trip. Only the server-built parameterized
    // statements may run, even if a later row in the review is stale.
    let review: RowUpdatePreview = serde_json::from_value(serde_json::to_value(review)?)?;
    assert_eq!(review.statements[0], "BEGIN");
    assert_eq!(
        review.statements[1],
        format!(
            r#"UPDATE "{}"."features"
SET "deployed" = false
WHERE "id" = 73
  AND "deployed" IS NOT DISTINCT FROM true"#,
            key.schema
        )
    );
    assert!(review.statements[2].contains(r#""tags" IS NOT DISTINCT FROM"#));
    assert!(review.statements[2].contains("RETURNING \"note\""));
    assert!(!review.statements[2].contains("jsonb_populate_record"));
    assert_eq!(review.statements[3], "COMMIT");
    let mut stale = updates.clone();
    stale[1].overwrite_changed_cells = true;
    let cancelled = AtomicBool::new(false);
    let error = review
        .validate(&context, &stale)?
        .apply(&client, false, &cancelled, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("review"));
    // Sequence increments survive rollback, so this also detects a partial attempt.
    assert!(
        !client
            .query_one("SELECT is_called FROM pg_temp.writes", &[])
            .await?
            .get::<_, bool>(0)
    );

    let storage = Storage::in_memory()?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, "fixture", &notify);
    let applied = review
        .validate(&context, &updates)?
        .apply(&client, false, &cancelled, Some(&history))
        .await?;
    assert_eq!(applied.updated_rows, 2);
    assert_eq!(applied.default_values[1].as_ref().unwrap()["note"], "reset");
    let entries = storage.history_page(None, 0, 10)?.entries;
    assert!(
        entries
            .iter()
            .rev()
            .map(|entry| &entry.query)
            .eq(&review.statements)
    );
    let row = client
        .query_one(
            "SELECT deployed, config->>'big', tags[1] FROM features WHERE id = 74",
            &[],
        )
        .await?;
    assert!(!row.get::<_, bool>(0));
    assert_eq!(row.get::<_, String>(1), "9007199254740993");
    assert_eq!(row.get::<_, String>(2), "new");

    client.batch_execute("BEGIN").await?;
    let context = EditContext {
        transaction_id: Some("held".into()),
        ..context
    };
    let review = preview_row_updates(&stale[1..], &result.columns, Some(key), context.clone())?;
    assert!(review.statements[0].starts_with("SAVEPOINT "));
    assert_eq!(
        review.statements[2],
        format!("RELEASE {}", review.statements[0])
    );
    assert!(!review.statements[1].contains("IS NOT DISTINCT FROM"));
    review
        .validate(&context, &stale[1..])?
        .apply(&client, true, &cancelled, Some(&history))
        .await?;
    let entries = storage.history_page(None, 0, 3)?.entries;
    assert!(
        entries
            .iter()
            .rev()
            .map(|entry| &entry.query)
            .eq(&review.statements)
    );
    client
        .batch_execute("ALTER TABLE features ALTER COLUMN id TYPE bigint")
        .await?;
    let error = review
        .validate(&context, &stale[1..])?
        .apply(&client, true, &cancelled, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("metadata"));
    client.batch_execute("ROLLBACK").await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn direct_update_and_replayed_preview_preserve_postgres_values() -> Result<(), Box<dyn Error>>
{
    let client = fixture_client().await?;
    client
        .batch_execute(
            "BEGIN;
         CREATE TEMP TABLE typed_edits (id bigint PRIMARY KEY, amount numeric, note text,
             tags text[], raw json, docs json[], payload jsonb, created date);
         INSERT INTO typed_edits VALUES (9223372036854775807, 0, 'old', '[0:1]={one,NULL}',
             'null', ARRAY['{}'::json, NULL], NULL, '2026-01-01');
         SAVEPOINT before_edit",
        )
        .await?;
    let result = execute_on_client_observed(
        &client,
        "SELECT * FROM typed_edits",
        0,
        200,
        None,
        &ReflectionCache::default(),
        None,
    )
    .await?;
    let key = &result.row_keys[0];
    let context = EditContext {
        connection_id: "fixture".into(),
        connection_updated_at: "revision".into(),
        transaction_id: Some("held".into()),
        commit_mode: CommitMode::Manual,
    };
    let amount = "9007199254740993.0000000000000000123";
    let note = "Změna '$1' \\ $12";
    let updates = [RowUpdate {
        action: Default::default(),
        schema: key.schema.clone(),
        table: key.table.clone(),
        key_columns: key.columns.clone(),
        values: json!({
            "amount": amount, "note": note, "tags": ["x,y", "NULL", null, "a\"b\\"],
            "raw": null, "docs": r#"[-1:0]={"null",NULL}"#, "payload": "null", "created": "2026-02-01"
        }).as_object().unwrap().clone(),
        original: result.rows[0].as_object().unwrap().clone(),
        default_columns: vec![],
        overwrite_changed_cells: false,
    }];
    let review = preview_row_updates(&updates, &result.columns, Some(key), context.clone())?;
    let edit = review.validate(&context, &updates)?;
    let cancelled = AtomicBool::new(false);
    // A lower-bound-only change must still invalidate the optimistic check.
    client
        .batch_execute("UPDATE typed_edits SET tags = '[1:2]={one,NULL}'")
        .await?;
    assert!(
        edit.apply(&client, true, &cancelled, None)
            .await
            .unwrap_err()
            .to_string()
            .contains("matched 0 rows")
    );
    for replay in [false, true] {
        client.batch_execute("ROLLBACK TO before_edit").await?;
        if replay {
            assert_eq!(client.execute(&review.statements[1], &[]).await?, 1);
        } else {
            assert_eq!(
                edit.apply(&client, true, &cancelled, None)
                    .await?
                    .updated_rows,
                1
            );
        }
        let row = client
            .query_one(
                "SELECT amount::text, note, tags, raw IS NULL AND payload = 'null'::jsonb
                AND array_lower(docs, 1) = -1 AND docs[-1]::text = 'null'
                AND docs[0] IS NULL AND created = DATE '2026-02-01' FROM typed_edits",
                &[],
            )
            .await?;
        assert_eq!(row.get::<_, String>(0), amount);
        assert_eq!(row.get::<_, String>(1), note);
        assert_eq!(
            row.get::<_, Vec<Option<String>>>(2),
            vec![
                Some("x,y".into()),
                Some("NULL".into()),
                None,
                Some("a\"b\\".into())
            ]
        );
        assert!(row.get::<_, bool>(3));
    }
    client.batch_execute("ROLLBACK").await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn empty_grids_keep_the_statement_count_and_execution_stages() -> Result<(), Box<dyn Error>> {
    let client = fixture_client().await?;
    client
        .batch_execute(
            "CREATE TEMP TABLE activity_rows AS SELECT n FROM generate_series(1, 4) AS n",
        )
        .await?;
    let storage = Storage::in_memory()?;
    let cache = ReflectionCache::default();
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    for (sql, count, verb) in [
        ("UPDATE activity_rows SET n = n + 1", 4, Some("updated")),
        ("DELETE FROM activity_rows WHERE n = 2", 1, Some("deleted")),
        ("DELETE FROM activity_rows WHERE false", 0, Some("deleted")),
        ("SELECT n FROM activity_rows WHERE false", 0, None),
    ] {
        let stages = StageRecorder::default();
        let history = StatementHistory::new(&storage, "fixture", &notify).with_observer(&stages);
        let result =
            execute_on_client_observed(&client, sql, 0, 200, None, &cache, Some(&history)).await?;
        assert!(result.rows.is_empty());
        assert_eq!(result.row_count, count);
        assert_eq!(catabase_core::sql::row_change_verb(sql), verb);
        assert_eq!(result.columns.is_empty(), verb.is_some());
        let stages = stages.0.into_inner().unwrap();
        assert!(stages.contains(&QueryStage::ExecutingSql));
        assert_eq!(stages.last(), Some(&QueryStage::SavingHistory));
    }
    Ok(())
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
        action: Default::default(),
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
    assert_eq!(results[3].row_verb, Some("inserted"));
    assert_eq!(results[4].row_verb, None);
    assert_eq!(results[4].result.as_ref().unwrap().row_count, 1);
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

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn reviewed_grid_inserts_clones_and_deletes_are_atomic() -> Result<(), Box<dyn Error>> {
    use catabase_core::row_updates::RowAction;
    let client = fixture_client().await?;
    client
        .batch_execute(
            "CREATE TEMP TABLE row_edits (
            id int GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
            always_id int GENERATED ALWAYS AS IDENTITY,
            note text NOT NULL DEFAULT 'fresh',
            amount int NOT NULL DEFAULT 9,
            doubled int GENERATED ALWAYS AS (amount * 2) STORED,
            payload jsonb
        );
        INSERT INTO row_edits (note, amount, payload) VALUES
          ('original', 22, '{\"n\":9007199254740993}'), ('remove', 3, NULL), ('edit', 5, NULL);",
        )
        .await?;
    let result = execute_on_client_observed(
        &client,
        "SELECT id AS key, always_id, note, amount, doubled, payload FROM row_edits ORDER BY id",
        0,
        200,
        None,
        &ReflectionCache::default(),
        None,
    )
    .await?;
    assert!(result.columns[0].identity && result.columns[1].identity);
    assert!(result.columns[2].has_default && result.columns[4].generated);
    let key = &result.row_keys[0];
    let context = EditContext {
        connection_id: "fixture".into(),
        connection_updated_at: "v1".into(),
        transaction_id: Some("tx".into()),
        commit_mode: CommitMode::Smart,
    };
    let returning = result
        .columns
        .iter()
        .map(|c| c.source_name.clone().unwrap())
        .collect::<Vec<_>>();
    let insert = RowUpdate {
        schema: key.schema.clone(),
        table: key.table.clone(),
        action: RowAction::Insert {
            returning: returning.clone(),
        },
        key_columns: vec![],
        values: Default::default(),
        original: Default::default(),
        default_columns: vec![],
        overwrite_changed_cells: false,
    };
    let clone = RowUpdate {
        action: RowAction::Clone {
            copy: vec!["amount".into(), "payload".into()],
            returning: returning.clone(),
        },
        key_columns: key.columns.clone(),
        values: json!({"note":"copy '$1"}).as_object().unwrap().clone(),
        original: json!({"id":1,"note":"original"})
            .as_object()
            .unwrap()
            .clone(),
        ..insert.clone()
    };
    let change = RowUpdate {
        action: RowAction::Update,
        original: json!({"id":3,"note":"edit"}).as_object().unwrap().clone(),
        values: json!({"note":"edited"}).as_object().unwrap().clone(),
        ..clone.clone()
    };
    let delete = RowUpdate {
        action: RowAction::Delete,
        original: json!({"id":2,"note":"remove"}).as_object().unwrap().clone(),
        values: Default::default(),
        ..clone.clone()
    };
    for managed in ["id", "always_id", "doubled"] {
        let mut bad = insert.clone();
        bad.values.insert(managed.into(), json!(99));
        assert!(preview_row_updates(&[bad], &result.columns, None, context.clone()).is_err());
        let mut bad_clone = clone.clone();
        bad_clone.action = RowAction::Clone {
            copy: vec![managed.into()],
            returning: returning.clone(),
        };
        assert!(
            preview_row_updates(&[bad_clone], &result.columns, Some(key), context.clone()).is_err()
        );
    }
    assert!(
        preview_row_updates(
            std::slice::from_ref(&delete),
            &result.columns,
            None,
            context.clone()
        )
        .is_err()
    );
    let defaults_only = RowUpdate {
        action: RowAction::Clone {
            copy: vec![],
            returning: returning.clone(),
        },
        values: Default::default(),
        ..clone.clone()
    };
    let updates = [insert, clone, change, delete];
    let review = preview_row_updates(&updates, &result.columns, Some(key), context.clone())?;
    let review: RowUpdatePreview = serde_json::from_value(serde_json::to_value(review)?)?;
    assert!(review.statements[1].contains("DEFAULT VALUES\nRETURNING"));
    assert!(review.statements[2].contains(
        "(\"note\", \"amount\", \"payload\")\nSELECT E'copy ''$1', \"amount\", \"payload\""
    ));
    assert!(review.statements[4].starts_with("DELETE FROM"));
    let cancelled = AtomicBool::new(false);
    client
        .batch_execute("BEGIN; UPDATE row_edits SET note='concurrent' WHERE id=2")
        .await?;
    let validated = review.validate(&context, &updates)?;
    assert!(
        validated
            .apply(&client, true, &cancelled, None)
            .await
            .is_err()
    );
    let unchanged = client
        .query_one(
            "SELECT count(*)::int, max(note) FILTER(WHERE id=3) FROM row_edits",
            &[],
        )
        .await?;
    assert_eq!(unchanged.get::<_, i32>(0), 3);
    assert_eq!(unchanged.get::<_, String>(1), "edit");
    client
        .batch_execute("UPDATE row_edits SET note='remove' WHERE id=2")
        .await?;
    let applied = validated.apply(&client, true, &cancelled, None).await?;
    assert_eq!(
        (
            applied.inserted_rows,
            applied.updated_rows,
            applied.deleted_rows
        ),
        (2, 1, 1)
    );
    let fresh = applied.default_values[0].as_ref().unwrap();
    assert_eq!(fresh["note"], "fresh");
    assert_eq!(fresh["doubled"], 18);
    let copy = applied.default_values[1].as_ref().unwrap();
    assert_ne!(copy["id"], 1);
    assert_ne!(copy["always_id"], 1);
    assert_eq!(copy["doubled"], 44);
    assert_eq!(copy["note"], "copy '$1");
    assert_eq!(copy["payload"], result.rows[0]["payload"]);
    assert!(
        client
            .query("SELECT id FROM row_edits WHERE id=2", &[])
            .await?
            .is_empty()
    );
    let defaults_only = [defaults_only];
    let review = preview_row_updates(&defaults_only, &result.columns, Some(key), context.clone())?;
    let applied = review
        .validate(&context, &defaults_only)?
        .apply(&client, true, &cancelled, None)
        .await?;
    assert_eq!(applied.default_values[0].as_ref().unwrap()["note"], "fresh");
    client.batch_execute("ROLLBACK").await?;
    assert_eq!(
        client.query("SELECT id FROM row_edits", &[]).await?.len(),
        3
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable PostgreSQL fixture in docs/development.md"]
async fn grid_clone_keeps_hidden_values_and_uses_a_new_text_key() -> Result<(), Box<dyn Error>> {
    let client = fixture_client().await?;
    client
        .batch_execute(
            "CREATE TEMP TABLE clone_orders (
            id text PRIMARY KEY, label text NOT NULL, hidden jsonb NOT NULL,
            seq bigint GENERATED ALWAYS AS IDENTITY,
            display_label text GENERATED ALWAYS AS (upper(label)) STORED
        );
        INSERT INTO clone_orders(id, label, hidden)
        VALUES ('pt_old', 'original', '{\"n\":9007199254740993}');",
        )
        .await?;
    let reflection = ReflectionCache::default();
    let schema = reflection.refresh(&client).await?;
    let result = execute_on_client_observed(
        &client,
        "SELECT id AS key, label, seq, display_label FROM clone_orders",
        0,
        200,
        None,
        &reflection,
        None,
    )
    .await?;
    let key = &result.row_keys[0];
    let table = schema
        .schemas
        .iter()
        .find(|t| t.schema == key.schema && t.name == key.table)
        .unwrap();
    assert!(table.columns[3].identity && result.columns[2].identity);
    assert!(table.columns[4].generated && result.columns[3].generated);
    let mut columns = result.columns.clone();
    // The grid supplies the hidden column's catalog identity alongside the projection.
    let mut hidden = serde_json::to_value(&table.columns[2])?;
    hidden["tableOid"] = json!(table.table_oid);
    hidden["sourceName"] = json!("hidden");
    hidden["tableName"] = json!(key.table);
    hidden["tableSchema"] = json!(key.schema);
    columns.push(serde_json::from_value(hidden)?);
    let changes: Vec<RowUpdate> = serde_json::from_value(json!([{
        "schema": key.schema, "table": key.table, "keyColumns": ["id"],
        "action": {"kind":"clone", "copy":["hidden"], "returning":["id","label","seq","display_label"]},
        "original": {"id":"pt_old", "label":"original"},
        "values": {"label":"updated", "id":"pt_new"}
    }, {
        "schema": key.schema, "table": key.table, "action": {"kind":"insert", "returning":["id","label"]},
        "original": {}, "values": {"label":"created", "id":"pt_added", "hidden":"{}"}
    }]))?;
    let context = EditContext {
        connection_id: "fixture".into(),
        connection_updated_at: "v1".into(),
        transaction_id: None,
        commit_mode: CommitMode::Auto,
    };
    let review = preview_row_updates(&changes, &columns, Some(key), context.clone())?;
    let applied = review
        .validate(&context, &changes)?
        .apply(&client, false, &AtomicBool::new(false), None)
        .await?;
    assert_eq!(applied.inserted_rows, 2);
    let cloned = applied.default_values[0].as_ref().unwrap();
    assert_eq!(cloned["id"], "pt_new");
    assert_eq!(cloned["display_label"], "UPDATED");
    assert_ne!(cloned["seq"], result.rows[0]["seq"]);
    assert_eq!(
        applied.default_values[1].as_ref().unwrap()["id"],
        "pt_added"
    );
    let hidden: String = client
        .query_one(
            "SELECT hidden->>'n' FROM clone_orders WHERE id='pt_new'",
            &[],
        )
        .await?
        .get(0);
    assert_eq!(hidden, "9007199254740993");
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable CATABASE_TEST_POSTGRES_PORT"]
async fn independent_batches_commit_in_order_and_stop_at_first_error() -> Result<(), Box<dyn Error>>
{
    let client = fixture_client().await?;
    client
        .batch_execute(
            "CREATE TEMP TABLE standalone_writes(id int UNIQUE DEFERRABLE INITIALLY DEFERRED)",
        )
        .await?;
    let storage = Storage::in_memory()?;
    let cache = ReflectionCache::default();
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, "fixture", &notify).collect_batch_results();
    // A deferred constraint can fail *after* CommandComplete, when committing.
    let sql = "INSERT INTO standalone_writes VALUES(1); SELECT 'ž;🙂' FROM generate_series(1,5); INSERT INTO standalone_writes VALUES(1); INSERT INTO standalone_writes VALUES(2)";
    let error =
        catabase_core::pg::execute_separately(&client, sql, 0, Some(2), None, &cache, &history)
            .await
            .unwrap_err();
    assert_eq!(error.pg_info().unwrap().code.as_deref(), Some("23505"));
    let items = history.take_batch_results();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].row_verb, Some("inserted"));
    let select = items[1].result.as_ref().unwrap();
    assert_eq!(select.rows.len(), 2);
    assert!(select.has_more);
    assert!(items[1].executed_sql.as_ref().unwrap().contains("LIMIT 3"));
    assert!(items[2].result.is_none());
    assert_eq!(history.take_saved_ids().len(), 3);
    let values: Vec<i32> = client
        .query_one("SELECT array_agg(id) FROM standalone_writes", &[])
        .await?
        .get(0);
    assert_eq!(values, vec![1]);

    let history = StatementHistory::new(&storage, "fixture", &notify).collect_batch_results();
    let sql = "SELECT 'ž🙂'; -- between\n SELECT missing_column FROM standalone_writes; SELECT 3;";
    catabase_core::pg::execute_separately(&client, sql, 0, Some(2), None, &cache, &history)
        .await
        .unwrap_err();
    assert_eq!(
        history.batch_error_position(),
        Some(Some(
            sql.split("missing_column").next().unwrap().chars().count() + 1
        ))
    );
    assert_eq!(history.take_batch_results().len(), 2);
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable CATABASE_TEST_POSTGRES_PORT"]
async fn concurrent_indexes_do_not_share_a_transaction_block() -> Result<(), Box<dyn Error>> {
    let client = fixture_client().await?;
    let name = format!("catabase_index_{}", uuid::Uuid::new_v4().simple());
    // Temporary tables bypass PostgreSQL's concurrent index restrictions.
    client
        .batch_execute(&format!(
            "CREATE TABLE {name}(job_id bigint, user_id bigint)"
        ))
        .await?;
    let sql = format!(
        "create index concurrently if not exists {name}_job on {name}(job_id) where job_id is not null;\ncreate unique index concurrently if not exists {name}_user on {name}(user_id) where user_id is not null;"
    );
    let storage = Storage::in_memory()?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, "fixture", &notify).collect_batch_results();
    let cache = ReflectionCache::default();
    let err = client.batch_execute(&sql).await.unwrap_err();
    assert_eq!(err.code().unwrap().code(), "25001");
    let result =
        catabase_core::pg::execute_separately(&client, &sql, 0, Some(200), None, &cache, &history)
            .await;
    let valid: i64 = client
        .query_one(
            "SELECT count(*) FROM pg_index WHERE indrelid = $1::text::regclass AND indisvalid AND indisready",
            &[&name],
        )
        .await?
        .get(0);
    client.batch_execute(&format!("DROP TABLE {name}")).await?;
    result?;
    assert_eq!(valid, 2);
    let results = history.take_batch_results();
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|r| r.result.is_some()));
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable CATABASE_TEST_POSTGRES_PORT"]
async fn separate_batch_honors_cancel_between_statements() -> Result<(), Box<dyn Error>> {
    let client = fixture_client().await?;
    let storage = Storage::in_memory()?;
    let cancel = AtomicBool::new(false);
    let notify =
        |_: Result<(), CoreError>| cancel.store(true, std::sync::atomic::Ordering::Release);
    let history = StatementHistory::new(&storage, "fixture", &notify).collect_batch_results();
    let sql = "CREATE TEMP TABLE cancel_batch(id int); INSERT INTO cancel_batch VALUES (1)";
    let result = catabase_core::pg::execute_separately(
        &client,
        sql,
        0,
        None,
        Some(&cancel),
        &ReflectionCache::default(),
        &history,
    )
    .await;
    assert!(matches!(result, Err(CoreError::Cancelled(_))));
    assert_eq!(history.take_batch_results().len(), 1);
    let n: i64 = client
        .query_one("SELECT count(*) FROM cancel_batch", &[])
        .await?
        .get(0);
    assert_eq!(n, 0);
    Ok(())
}
