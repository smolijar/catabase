//! Opt-in tests use the disposable PostgreSQL fixture or the saved localhost
//! `zenbase docker` connection. All writes use session-local temporary tables.
use super::*;

use std::error::Error;

use rusqlite::{Connection, OpenFlags};
use serde_json::json;

const FIXTURE: &str = "catabase_auto_transaction_probe";

fn docker_fields() -> Result<ConnectionFields, Box<dyn Error>> {
    let path = std::env::var("CATABASE_TEST_CONNECTION_STORE")?;
    let storage = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let fields = storage.query_row(
        "SELECT name,host,port,database,username,password_fallback,ssl
         FROM connections WHERE name = 'zenbase docker'",
        [],
        |row| {
            Ok(ConnectionFields {
                name: row.get(0)?,
                host: row.get(1)?,
                port: row.get(2)?,
                database: row.get(3)?,
                username: row.get(4)?,
                password: row.get(5)?,
                ssl: row.get(6)?,
                options: Default::default(),
            })
        },
    )?;
    assert_eq!(fields.name, "zenbase docker");
    assert!(matches!(fields.host.as_str(), "localhost" | "127.0.0.1"));
    assert_eq!(fields.port, 5432);
    assert_eq!(fields.database, "zenbase");
    assert!(!fields.ssl);
    assert!(
        fields.password.is_some(),
        "Use only the saved Docker credential."
    );
    Ok(fields)
}

pub(super) async fn fixture_pool() -> Result<(ConnectionRecord, PgPool), Box<dyn Error>> {
    let fields = if let Ok(port) = std::env::var("CATABASE_TEST_POSTGRES_PORT") {
        ConnectionFields {
            host: "127.0.0.1".into(),
            port: port.parse()?,
            database: "catabase_test".into(),
            username: "catabase_test".into(),
            password: Some("catabase_test".into()),
            ..ConnectionFields::default()
        }
    } else {
        docker_fields()?
    };
    let pool = create_pool(&fields, 1)?;
    let client = checkout_pool_client(&pool).await?;
    client
        .batch_execute(
            "CREATE TEMP TABLE catabase_auto_transaction_probe
                 (id int PRIMARY KEY, value int NOT NULL, note text NOT NULL);
             INSERT INTO catabase_auto_transaction_probe VALUES (1, 10, 'before')",
        )
        .await?;
    drop(client);
    let record = ConnectionRecord {
        id: "docker-auto-transaction-test".into(),
        name: fields.name,
        host: fields.host,
        port: fields.port,
        database: fields.database,
        username: fields.username,
        password: fields.password,
        ssl: fields.ssl,
        options: fields.options,
        is_active: true,
        created_at: String::new(),
        updated_at: String::new(),
    };
    Ok((record, pool))
}

fn query_run<'a>(
    history: &'a StatementHistory<'a>,
    active: &'a ConnectionRecord,
    pool: &'a PgPool,
    reflection: &'a ReflectionCache,
    sql: &'a str,
) -> QueryRun<'a> {
    QueryRun {
        history,
        active,
        pool,
        reflection,
        ssl: false,
        sql,
        query_token: "auto-transaction-test",
        offset: 0,
        page_size: Some(200),
        read_only_replay: false,
    }
}

async fn execute_held(
    session: &TxSession,
    history: &StatementHistory<'_>,
    cancellation: &QueryCancellation,
    sql: &str,
) -> Result<QueryResult, CoreError> {
    cancellation
        .run(
            &session.client,
            session.ssl,
            execute_on_client_observed(
                &session.client,
                sql,
                0,
                200,
                Some(cancellation.flag()),
                &session.reflection,
                Some(history),
            ),
        )
        .await
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL fixture in docs/development.md"]
async fn first_statement_failure_always_rolls_back_after_implicit_or_explicit_begin()
-> Result<(), Box<dyn Error>> {
    let (active, pool) = fixture_pool().await?;
    let storage = Storage::in_memory()?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let reflection = ReflectionCache::default();
    let cancellation = QueryCancellation::default();
    for (mode, sql) in [
        (
            CommitMode::Smart,
            "UPDATE catabase_auto_transaction_probe SET value = 1 / 0",
        ),
        (CommitMode::Manual, "SELECT 1 / 0; SELECT 2"),
        (CommitMode::Auto, "SELECT 1 / 0"),
    ] {
        storage.set_commit_mode(mode)?;
        let history = StatementHistory::new(&storage, &active.id, &notify);
        let run = query_run(&history, &active, &pool, &reflection, sql);
        let mut tx = None;
        if mode == CommitMode::Auto {
            let begin = StatementHistory::new(&storage, &active.id, &notify);
            let begin_run = query_run(&begin, &active, &pool, &reflection, "BEGIN");
            let (session, _) =
                begin_transaction_session(&storage, &begin_run, "BEGIN", false, &cancellation)
                    .await?;
            history.set_transaction(Some(session.history_id.clone()));
            tx = Some(session);
        } else {
            assert!(
                maybe_begin_transaction(
                    &storage,
                    &mut tx,
                    &run,
                    &cancellation,
                    requires_transaction(sql)
                )
                .await?
            );
        }
        let session = tx.as_mut().unwrap();
        let id = session.history_id.clone();
        let error = session
            .execute_query(&run, &cancellation)
            .await
            .unwrap_err();
        let completion = rollback_failed_transaction(&storage, &mut tx, &history)
            .await
            .unwrap();
        assert!(tx.is_none());
        assert!(completion.auto_rolled_back);
        assert_eq!(completion.id, id);
        assert_eq!(error.pg_info().unwrap().code.as_deref(), Some("22012"));
        let entries = storage.history_transaction_page(&id, 0, 50)?.entries;
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].query, "BEGIN");
        assert!(entries[1].is_error);
        assert_eq!(entries[2].query, "ROLLBACK");
        assert_eq!(
            entries[2].transaction.as_ref().unwrap().status,
            "rolledBack"
        );
        let client = checkout_pool_client(&pool).await?;
        client.simple_query("SELECT 1").await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL fixture in docs/development.md"]
async fn later_failures_respect_opt_out_across_runs_and_within_a_batch()
-> Result<(), Box<dyn Error>> {
    let (active, pool) = fixture_pool().await?;
    let storage = Storage::in_memory()?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let reflection = ReflectionCache::default();
    let cancellation = QueryCancellation::default();
    for batch in [false, true] {
        let history = StatementHistory::new(&storage, &active.id, &notify);
        let run = query_run(&history, &active, &pool, &reflection, "SELECT 1");
        let (mut session, _) =
            begin_transaction_session(&storage, &run, "BEGIN", false, &cancellation).await?;
        let sql = if batch {
            "UPDATE catabase_auto_transaction_probe SET value = 99; SAVEPOINT keep_work; SELECT 1 / 0"
        } else {
            session.execute_query(&run, &cancellation).await?;
            "SELECT 1 / 0"
        };
        // A new Run has a fresh observer and may not collect individual results.
        let next = StatementHistory::new(&storage, &active.id, &notify);
        next.set_transaction(Some(session.history_id.clone()));
        let run = query_run(&next, &active, &pool, &reflection, sql);
        session
            .execute_query(&run, &cancellation)
            .await
            .unwrap_err();
        let mut tx = Some(session);
        assert!(
            rollback_failed_transaction(&storage, &mut tx, &next)
                .await
                .is_none()
        );
        let session = tx.unwrap();
        assert!(transaction_is_aborted(&session.client).await?);
        if batch {
            session
                .client
                .batch_execute("ROLLBACK TO SAVEPOINT keep_work")
                .await?;
            let value: i32 = session
                .client
                .query_one("SELECT value FROM catabase_auto_transaction_probe", &[])
                .await?
                .get(0);
            assert_eq!(value, 99);
        }
        execute_transaction_end(&session, "ROLLBACK", &next, &cancellation).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL fixture in docs/development.md"]
async fn automatic_rollback_undoes_prior_writes_and_preserves_the_original_error()
-> Result<(), Box<dyn Error>> {
    let (active, pool) = fixture_pool().await?;
    let storage = Storage::in_memory()?;
    storage.set_auto_rollback_failed_transactions(true)?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let reflection = ReflectionCache::default();
    for (automatic, sql) in [
        (false, "SELECT 1 / 0"),
        (true, "SELECT 1; SELECT 1 / 0; SELECT 2"),
    ] {
        let history = StatementHistory::new(&storage, &active.id, &notify).collect_batch_results();
        let cancellation = QueryCancellation::default();
        let run = query_run(&history, &active, &pool, &reflection, sql);
        let (mut session, _) =
            begin_transaction_session(&storage, &run, "BEGIN", automatic, &cancellation).await?;
        let id = session.history_id.clone();
        let write = query_run(
            &history,
            &active,
            &pool,
            &reflection,
            "UPDATE catabase_auto_transaction_probe SET value = 99",
        );
        session.execute_query(&write, &cancellation).await?;
        let error = session
            .execute_query(&run, &cancellation)
            .await
            .unwrap_err();
        let mut tx = Some(session);
        let completion = rollback_failed_transaction(&storage, &mut tx, &history)
            .await
            .unwrap();
        assert!(tx.is_none());
        assert_eq!(completion.id, id);
        assert!(matches!(completion.outcome, CommitOutcome::RolledBack));
        assert!(completion.auto_rolled_back);
        assert_eq!(error.pg_info().unwrap().code.as_deref(), Some("22012"));
        let entries = storage.history_transaction_page(&id, 0, 50)?.entries;
        assert_eq!(entries.last().unwrap().query, "ROLLBACK");
        assert!(entries[entries.len() - 2].is_error);
        assert_eq!(entries.len(), if automatic { 5 } else { 4 });
        assert!(
            entries
                .iter()
                .all(|entry| entry.transaction.as_ref().unwrap().status == "rolledBack")
        );
        if automatic {
            // Neither cleanup nor unexecuted SQL belongs in the editor's result tabs.
            assert_eq!(history.take_batch_results().len(), 2);
        }
        let client = checkout_pool_client(&pool).await?;
        let value: i32 = client
            .query_one("SELECT value FROM catabase_auto_transaction_probe", &[])
            .await?
            .get(0);
        assert_eq!(value, 10);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL fixture in docs/development.md"]
async fn automatic_rollback_preserves_changes_after_savepoint_recovery()
-> Result<(), Box<dyn Error>> {
    let (active, pool) = fixture_pool().await?;
    let storage = Storage::in_memory()?;
    storage.set_auto_rollback_failed_transactions(true)?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, &active.id, &notify);
    let reflection = ReflectionCache::default();
    let cancellation = QueryCancellation::default();
    let run = query_run(&history, &active, &pool, &reflection, "BEGIN");
    let (session, _) =
        begin_transaction_session(&storage, &run, "BEGIN", true, &cancellation).await?;
    session
        .client
        .batch_execute("UPDATE catabase_auto_transaction_probe SET value = 99; SAVEPOINT edit")
        .await?;
    session
        .client
        .batch_execute("SELECT 1 / 0")
        .await
        .unwrap_err();
    session
        .client
        .batch_execute("ROLLBACK TO SAVEPOINT edit; RELEASE SAVEPOINT edit")
        .await?;
    let mut tx = Some(session);
    assert!(
        rollback_failed_transaction(&storage, &mut tx, &history)
            .await
            .is_none()
    );
    let session = tx.unwrap();
    let value: i32 = session
        .client
        .query_one("SELECT value FROM catabase_auto_transaction_probe", &[])
        .await?
        .get(0);
    assert_eq!(value, 99);
    execute_transaction_end(&session, "ROLLBACK", &history, &cancellation).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL fixture in docs/development.md"]
async fn automatic_begin_keeps_cte_writes_uncommitted_and_records_each_statement()
-> Result<(), Box<dyn Error>> {
    let (active, pool) = fixture_pool().await?;
    let storage = Storage::in_memory()?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, &active.id, &notify);
    let reflection = ReflectionCache::default();
    let sql = "WITH source AS (SELECT id FROM catabase_auto_transaction_probe),
               changed AS (UPDATE catabase_auto_transaction_probe SET value = value + 1
                   WHERE id IN (SELECT id FROM source) RETURNING id, value)
               SELECT * FROM changed";
    let run = query_run(&history, &active, &pool, &reflection, sql);
    let cancellation = QueryCancellation::default();
    let (session, _) =
        begin_transaction_session(&storage, &run, "BEGIN", true, &cancellation).await?;
    assert!(session.automatic);
    let transaction_id = session.history_id.clone();
    let entries = storage.history_transaction_page(&transaction_id, 0, 50)?;
    assert_eq!(entries.total, 1);
    assert_eq!(entries.entries[0].query, "BEGIN");
    assert_eq!(
        entries.entries[0].transaction.as_ref().unwrap().kind,
        "auto"
    );
    assert_eq!(
        entries.entries[0].transaction.as_ref().unwrap().status,
        "active"
    );
    assert_eq!(
        pool.status().available,
        0,
        "The transaction holds its pool client."
    );

    let result = execute_held(&session, &history, &cancellation, sql).await?;
    assert!(
        !result.auto_limited,
        "Writing CTEs must never be paged/replayed."
    );
    assert_eq!(result.rows[0]["value"], json!(11));
    assert_eq!(
        storage
            .history_transaction_page(&transaction_id, 0, 50)?
            .total,
        2
    );
    let read = execute_held(
        &session,
        &history,
        &cancellation,
        "SELECT value FROM catabase_auto_transaction_probe",
    )
    .await?;
    assert_eq!(read.rows[0]["value"], json!(11));
    assert_eq!(
        storage
            .history_transaction_page(&transaction_id, 0, 50)?
            .total,
        3
    );

    execute_held(&session, &history, &cancellation, "ROLLBACK").await?;
    storage.finish_history_transaction(&transaction_id, "rolledBack")?;
    let restored: i32 = session
        .client
        .query_one("SELECT value FROM catabase_auto_transaction_probe", &[])
        .await?
        .get(0);
    assert_eq!(
        restored, 10,
        "No implicit commit may occur after an automatic BEGIN."
    );
    let entries = storage.history_transaction_page(&transaction_id, 0, 50)?;
    assert_eq!(entries.total, 4);
    assert!(entries.entries.iter().all(|entry| {
        let transaction = entry.transaction.as_ref().unwrap();
        transaction.id == transaction_id && transaction.status == "rolledBack"
    }));
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL fixture in docs/development.md"]
async fn reviewed_edits_use_savepoints_inside_automatic_transaction_until_commit()
-> Result<(), Box<dyn Error>> {
    let (active, pool) = fixture_pool().await?;
    let storage = Storage::in_memory()?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, &active.id, &notify);
    let reflection = ReflectionCache::default();
    let run = query_run(&history, &active, &pool, &reflection, "UPDATE");
    let cancellation = QueryCancellation::default();
    let (session, _) =
        begin_transaction_session(&storage, &run, "BEGIN", true, &cancellation).await?;
    let original = execute_held(
        &session,
        &history,
        &cancellation,
        "SELECT * FROM catabase_auto_transaction_probe",
    )
    .await?;
    let update = RowUpdate {
        action: Default::default(),
        schema: original.columns[0].table_schema.clone().unwrap(),
        table: FIXTURE.into(),
        key_columns: vec!["id".into()],
        overwrite_changed_cells: false,
        default_columns: Vec::new(),
        original: original.rows[0].as_object().unwrap().clone(),
        values: json!({"note": "reviewed"}).as_object().unwrap().clone(),
    };
    let context = EditContext {
        connection_id: active.id.clone(),
        connection_updated_at: active.updated_at.clone(),
        transaction_id: Some(session.history_id.clone()),
        commit_mode: CommitMode::Smart,
    };
    let updates = [update];
    let preview = catabase_core::row_updates::preview_row_updates(
        &updates,
        &original.columns,
        Some(&original.row_keys[0]),
        context.clone(),
    )?;
    let reviewed = preview.validate(&context, &updates)?;
    let result = cancellation
        .run(
            &session.client,
            false,
            reviewed.apply(&session.client, true, cancellation.flag(), Some(&history)),
        )
        .await?;
    assert!(result.in_transaction);
    let entries = storage.history_transaction_page(&session.history_id, 0, 50)?;
    assert_eq!(entries.total, 5);
    assert!(
        entries.entries[2..]
            .iter()
            .map(|entry| &entry.query)
            .eq(&preview.statements)
    );
    assert!(entries.entries[2].query.starts_with("SAVEPOINT "));
    assert!(entries.entries[3].query.starts_with("UPDATE "));
    assert!(entries.entries[4].query.starts_with("RELEASE SAVEPOINT "));
    assert!(entries.entries.iter().all(|entry| entry.query != "COMMIT"));

    execute_held(&session, &history, &cancellation, "COMMIT").await?;
    storage.finish_history_transaction(&session.history_id, "finished")?;
    let committed: String = session
        .client
        .query_one("SELECT note FROM catabase_auto_transaction_probe", &[])
        .await?
        .get(0);
    assert_eq!(committed, "reviewed");
    assert_eq!(
        storage
            .history_transaction_page(&session.history_id, 0, 50)?
            .total,
        6
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL fixture in docs/development.md"]
async fn same_cancellation_signal_prevents_write_after_automatic_begin()
-> Result<(), Box<dyn Error>> {
    let (active, pool) = fixture_pool().await?;
    let storage = Storage::in_memory()?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, &active.id, &notify);
    let reflection = ReflectionCache::default();
    let sql = "UPDATE catabase_auto_transaction_probe SET value = 99";
    let run = query_run(&history, &active, &pool, &reflection, sql);
    let cancellation = QueryCancellation::default();
    let (session, _) =
        begin_transaction_session(&storage, &run, "BEGIN", true, &cancellation).await?;
    cancellation.request();
    assert!(matches!(
        execute_held(&session, &history, &cancellation, sql).await,
        Err(CoreError::Cancelled(_))
    ));
    let unchanged: i32 = session
        .client
        .query_one("SELECT value FROM catabase_auto_transaction_probe", &[])
        .await?
        .get(0);
    assert_eq!(unchanged, 10);
    assert_eq!(
        storage
            .history_transaction_page(&session.history_id, 0, 50)?
            .total,
        1
    );
    session.client.batch_execute("ROLLBACK").await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL fixture in docs/development.md"]
async fn failed_begin_detaches_its_client_and_records_interrupted_transaction()
-> Result<(), Box<dyn Error>> {
    let (active, pool) = fixture_pool().await?;
    let previous = checkout_pool_client(&pool).await?;
    let previous_pid: i32 = previous
        .query_one("SELECT pg_backend_pid()", &[])
        .await?
        .get(0);
    drop(previous);
    let storage = Storage::in_memory()?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, &active.id, &notify);
    let reflection = ReflectionCache::default();
    let sql = "BEGIN ISOLATION LEVEL invalid_isolation";
    let run = query_run(&history, &active, &pool, &reflection, sql);
    let cancellation = QueryCancellation::default();
    assert!(
        begin_transaction_session(&storage, &run, sql, false, &cancellation)
            .await
            .is_err()
    );
    let entries = storage.history_page(None, 0, 50)?;
    assert_eq!(entries.total, 1);
    assert!(entries.entries[0].is_error);
    assert_eq!(entries.entries[0].query, sql);
    assert_eq!(
        entries.entries[0].transaction.as_ref().unwrap().status,
        "interrupted"
    );
    let fresh = checkout_pool_client(&pool).await?;
    let fresh_pid: i32 = fresh
        .query_one("SELECT pg_backend_pid()", &[])
        .await?
        .get(0);
    assert_ne!(
        previous_pid, fresh_pid,
        "A failed BEGIN must not recycle its client."
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL fixture in docs/development.md"]
async fn commit_modes_route_reads_writes_and_existing_sessions() -> Result<(), Box<dyn Error>> {
    let (active, pool) = fixture_pool().await?;
    let storage = Storage::in_memory()?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, &active.id, &notify);
    let reflection = ReflectionCache::default();
    let cancellation = QueryCancellation::default();
    let mut tx = None;

    for sql in [
        "SELECT * FROM catabase_auto_transaction_probe",
        "WITH outer_read AS (WITH inner_read AS (SELECT 1 AS value)
             SELECT * FROM inner_read) SELECT * FROM outer_read",
    ] {
        let run = query_run(&history, &active, &pool, &reflection, sql);
        assert!(
            !maybe_begin_transaction(
                &storage,
                &mut tx,
                &run,
                &cancellation,
                requires_transaction(sql)
            )
            .await?
        );
        assert!(tx.is_none());
        assert_eq!(pool.status().available, 1);
        assert_eq!(
            storage.history_page(None, 0, 50)?.total,
            0,
            "Read routing must not execute BEGIN."
        );
    }

    let sql = "WITH changed AS (UPDATE catabase_auto_transaction_probe
                   SET value = 21 RETURNING *) SELECT * FROM changed";
    let run = query_run(&history, &active, &pool, &reflection, sql);
    storage.set_commit_mode(CommitMode::Auto)?;
    assert!(
        !maybe_begin_transaction(
            &storage,
            &mut tx,
            &run,
            &cancellation,
            requires_transaction(sql)
        )
        .await?
    );
    assert!(
        tx.is_none(),
        "Explicit opt-out leaves writes on the standalone path."
    );
    storage.set_commit_mode(CommitMode::Smart)?;
    assert!(
        maybe_begin_transaction(
            &storage,
            &mut tx,
            &run,
            &cancellation,
            requires_transaction(sql)
        )
        .await?
    );
    let auto_id = tx.as_ref().unwrap().history_id.clone();
    assert!(transaction_status(tx.as_ref()).automatic);
    let result = execute_held(tx.as_ref().unwrap(), &history, &cancellation, sql).await?;
    assert_eq!(result.rows[0]["value"], json!(21));
    assert!(!maybe_begin_transaction(&storage, &mut tx, &run, &cancellation, true).await?);
    assert_eq!(tx.as_ref().unwrap().history_id, auto_id);
    assert_eq!(
        storage.history_transaction_page(&auto_id, 0, 50)?.total,
        2,
        "An existing transaction must not receive another BEGIN."
    );

    storage.set_commit_mode(CommitMode::Auto)?;
    assert!(!maybe_begin_transaction(&storage, &mut tx, &run, &cancellation, true).await?);
    assert!(transaction_status(tx.as_ref()).active);
    assert!(transaction_status(tx.as_ref()).automatic);
    assert_eq!(tx.as_ref().unwrap().history_id, auto_id);
    execute_held(tx.as_ref().unwrap(), &history, &cancellation, "ROLLBACK").await?;
    storage.finish_history_transaction(&auto_id, "rolledBack")?;
    let restored: i32 = tx
        .as_ref()
        .unwrap()
        .client
        .query_one("SELECT value FROM catabase_auto_transaction_probe", &[])
        .await?
        .get(0);
    assert_eq!(
        restored, 10,
        "Disabling the mode must not commit existing work."
    );
    drop(tx.take());

    let (manual, _) =
        begin_transaction_session(&storage, &run, "BEGIN", false, &cancellation).await?;
    let manual_id = manual.history_id.clone();
    tx = Some(manual);
    storage.set_commit_mode(CommitMode::Smart)?;
    assert!(!maybe_begin_transaction(&storage, &mut tx, &run, &cancellation, true).await?);
    assert_eq!(tx.as_ref().unwrap().history_id, manual_id);
    assert!(!transaction_status(tx.as_ref()).automatic);
    assert_eq!(
        storage.history_transaction_page(&manual_id, 0, 50)?.total,
        1
    );
    execute_held(tx.as_ref().unwrap(), &history, &cancellation, "ROLLBACK").await?;
    drop(tx.take());

    storage.set_commit_mode(CommitMode::Manual)?;
    let read = "SELECT value FROM catabase_auto_transaction_probe";
    let run = query_run(&history, &active, &pool, &reflection, read);
    assert!(maybe_begin_transaction(&storage, &mut tx, &run, &cancellation, false).await?);
    let session = tx.as_ref().unwrap();
    assert!(!session.automatic);
    let read_result = execute_held(session, &history, &cancellation, read).await?;
    assert_eq!(read_result.rows[0]["value"], json!(10));
    let update = "UPDATE catabase_auto_transaction_probe SET value = 34";
    let update_result = execute_held(session, &history, &cancellation, update).await?;
    assert_eq!(update_result.row_count, 1);
    assert!(update_result.rows.is_empty());
    assert_eq!(
        storage
            .history_transaction_page(&session.history_id, 0, 50)?
            .total,
        3
    );
    let (_, outcome) = execute_transaction_end(session, "COMMIT", &history, &cancellation).await?;
    assert!(matches!(outcome, CommitOutcome::Committed));
    let previous_id = session.history_id.clone();
    drop(tx.take());

    assert!(maybe_begin_transaction(&storage, &mut tx, &run, &cancellation, false).await?);
    let session = tx.as_ref().unwrap();
    assert_ne!(session.history_id, previous_id);
    let read_result = execute_held(session, &history, &cancellation, read).await?;
    assert_eq!(read_result.rows[0]["value"], json!(34));
    execute_held(
        session,
        &history,
        &cancellation,
        "UPDATE catabase_auto_transaction_probe SET value = 55",
    )
    .await?;
    assert!(
        execute_held(session, &history, &cancellation, "SELECT 1 / 0")
            .await
            .is_err()
    );
    let (_, outcome) = execute_transaction_end(session, "COMMIT", &history, &cancellation).await?;
    assert!(matches!(outcome, CommitOutcome::RolledBack));
    let read_result = execute_held(session, &history, &cancellation, read).await?;
    assert_eq!(read_result.rows[0]["value"], json!(34));
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL fixture in docs/development.md"]
async fn transaction_activity_counts_row_operations_across_tables() -> Result<(), Box<dyn Error>> {
    use catabase_core::TransactionTableActivity;

    let (active, pool) = fixture_pool().await?;
    let client = checkout_pool_client(&pool).await?;
    client
        .batch_execute(
            "CREATE TEMP TABLE catabase_transaction_activity_other (id int, value int);
         INSERT INTO pg_temp.catabase_auto_transaction_probe VALUES (2, 20, 'prior transaction')",
        )
        .await?;
    let temp_schema: String = client
        .query_one(
            "SELECT nspname::text FROM pg_catalog.pg_namespace WHERE oid = pg_catalog.pg_my_temp_schema()",
            &[],
        )
        .await?
        .get(0);
    drop(client);

    let storage = Storage::in_memory()?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, &active.id, &notify);
    let reflection = ReflectionCache::default();
    let run = query_run(&history, &active, &pool, &reflection, "BEGIN");
    let cancellation = QueryCancellation::default();
    let (mut session, _) =
        begin_transaction_session(&storage, &run, "BEGIN", false, &cancellation).await?;
    session
        .client
        .batch_execute(
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; SET LOCAL statement_timeout = '3s'",
        )
        .await?;
    session
        .activity
        .before_write(&session.client, session.ssl, &cancellation, false)
        .await?;
    execute_held(
        &session, &history, &cancellation,
        "WITH changed AS (
           UPDATE pg_temp.catabase_auto_transaction_probe SET value = 21 WHERE id = 1 RETURNING id, value
         ) INSERT INTO pg_temp.catabase_transaction_activity_other SELECT id, value FROM changed",
    ).await?;
    session
        .activity
        .after_write(&session.client, session.ssl, &cancellation)
        .await?;
    let mut expected = TransactionActivity {
        inserted: 1,
        updated: 1,
        deleted: 0,
        tables: 2,
        by_table: vec![
            TransactionTableActivity {
                table: format!("{temp_schema}.{FIXTURE}"),
                updated: 1,
                ..TransactionTableActivity::default()
            },
            TransactionTableActivity {
                table: format!("{temp_schema}.catabase_transaction_activity_other"),
                inserted: 1,
                ..TransactionTableActivity::default()
            },
        ],
    };
    assert_eq!(session.activity.totals().as_ref(), Some(&expected));

    session
        .client
        .batch_execute(
            "DELETE FROM pg_temp.catabase_auto_transaction_probe WHERE id = 2;
         SAVEPOINT undo_delete;
         DELETE FROM pg_temp.catabase_transaction_activity_other;
         ROLLBACK TO SAVEPOINT undo_delete",
        )
        .await?;
    session
        .activity
        .after_write(&session.client, session.ssl, &cancellation)
        .await?;
    expected.deleted = 2;
    for table in &mut expected.by_table {
        table.deleted = 1;
    }
    assert_eq!(session.activity.totals().as_ref(), Some(&expected));
    let still_present: i64 = session
        .client
        .query_one(
            "SELECT count(*) FROM pg_temp.catabase_transaction_activity_other",
            &[],
        )
        .await?
        .get(0);
    assert_eq!(still_present, 1);
    let timeout: String = session
        .client
        .query_one("SHOW statement_timeout", &[])
        .await?
        .get(0);
    assert_eq!(timeout, "3s");
    execute_transaction_end(&session, "ROLLBACK", &history, &cancellation).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local PostgreSQL fixture in docs/development.md"]
async fn commit_errors_distinguish_rollback_from_a_failed_open_transaction()
-> Result<(), Box<dyn Error>> {
    let (active, pool) = fixture_pool().await?;
    let storage = Storage::in_memory()?;
    let notify = |saved: Result<(), CoreError>| saved.unwrap();
    let history = StatementHistory::new(&storage, &active.id, &notify);
    let reflection = ReflectionCache::default();
    let cancellation = QueryCancellation::default();
    let run = query_run(&history, &active, &pool, &reflection, "BEGIN");

    let (session, _) =
        begin_transaction_session(&storage, &run, "BEGIN", false, &cancellation).await?;
    session.client.batch_execute(
        "CREATE TEMP TABLE catabase_deferred_unique (id int UNIQUE DEFERRABLE INITIALLY DEFERRED);
         INSERT INTO catabase_deferred_unique VALUES (1), (1)",
    ).await?;
    let error = execute_transaction_end(&session, "COMMIT", &history, &cancellation)
        .await
        .unwrap_err();
    assert!(commit_error_rolled_back(&session.client, &error).await);
    drop(session);

    let (session, _) =
        begin_transaction_session(&storage, &run, "BEGIN", false, &cancellation).await?;
    let error = execute_transaction_end(&session, "COMMIT invalid", &history, &cancellation)
        .await
        .unwrap_err();
    assert!(!commit_error_rolled_back(&session.client, &error).await);
    execute_transaction_end(&session, "ROLLBACK", &history, &cancellation).await?;
    Ok(())
}
