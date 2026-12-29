use std::{
    collections::{BTreeSet, HashMap},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

use bytes::BytesMut;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_postgres::types::{Format, IsNull, Kind, ToSql, Type, to_sql_checked};
use uuid::Uuid;

use crate::{
    ColumnMeta, CommitMode, CoreError, PgClient, QueryResult, RowKey, StatementObserver,
    pg::row_to_json, row_keys::load_row_keys,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RowAction {
    #[default]
    Update,
    Insert {
        returning: Vec<String>,
    },
    Clone {
        copy: Vec<String>,
        returning: Vec<String>,
    },
    Delete,
}

impl RowAction {
    fn returning(&self) -> &[String] {
        match self {
            Self::Insert { returning } | Self::Clone { returning, .. } => returning,
            _ => &[],
        }
    }

    fn copied(&self) -> &[String] {
        match self {
            Self::Clone { copy, .. } => copy,
            _ => &[],
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowUpdate {
    #[serde(default)]
    pub action: RowAction,
    pub schema: String,
    pub table: String,
    #[serde(default)]
    pub key_columns: Vec<String>,
    pub values: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_columns: Vec<String>,
    pub original: Map<String, Value>,
    #[serde(default)]
    pub overwrite_changed_cells: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyUpdatesResult {
    pub updated_rows: usize,
    pub inserted_rows: usize,
    pub deleted_rows: usize,
    pub in_transaction: bool,
    /// One RETURNING result per statement, including generated values for new rows.
    pub default_values: Vec<Option<Value>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditContext {
    pub connection_id: String,
    pub connection_updated_at: String,
    pub transaction_id: Option<String>,
    pub commit_mode: CommitMode,
}

impl EditContext {
    fn opens_transaction(&self) -> bool {
        self.transaction_id.is_none() && self.commit_mode.opens_transaction(true)
    }

    fn in_transaction(&self) -> bool {
        self.transaction_id.is_some() || self.opens_transaction()
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowUpdatePreview {
    pub context: EditContext,
    pub statements: Vec<String>,
    id: Uuid,
    // A replacement table or column can have the same name and generate identical SQL.
    source: HashMap<String, (u32, i16, u32)>,
}

struct EditBoundary {
    savepoint: String,
    begin: String,
    finish: String,
}

impl EditBoundary {
    fn new(in_transaction: bool, id: Uuid) -> Self {
        let savepoint = format!("catabase_edit_{}", id.simple());
        let (begin, finish) = if in_transaction {
            (
                format!("SAVEPOINT {savepoint}"),
                format!("RELEASE SAVEPOINT {savepoint}"),
            )
        } else {
            ("BEGIN".into(), "COMMIT".into())
        };
        Self {
            savepoint,
            begin,
            finish,
        }
    }
}

fn check_batch_size(updates: &[RowUpdate]) -> Result<(), CoreError> {
    if updates.is_empty() || updates.len() > 1000 {
        return Err(CoreError::message(
            "Apply between 1 and 1,000 row changes at a time.",
        ));
    }
    Ok(())
}

fn stale_preview() -> CoreError {
    CoreError::message(
        "The edits or source metadata changed since review. Refresh the result and review the changes again. No changes were applied.",
    )
}

/// Reviewing a result needs no database calls, even inside a user transaction.
/// Apply independently rebuilds each statement from the live catalog.
pub fn preview_row_updates(
    updates: &[RowUpdate],
    columns: &[ColumnMeta],
    key: Option<&RowKey>,
    context: EditContext,
) -> Result<RowUpdatePreview, CoreError> {
    check_batch_size(updates)?;
    let first = &updates[0];
    if updates
        .iter()
        .any(|u| u.schema != first.schema || u.table != first.table)
    {
        return Err(CoreError::message("Review changes to one table at a time."));
    }
    let referenced = updates
        .iter()
        .flat_map(|update| {
            update
                .original
                .keys()
                .chain(update.values.keys())
                .chain(&update.default_columns)
                .chain(update.action.copied())
                .chain(update.action.returning())
        })
        .collect::<BTreeSet<_>>();
    let mut source = HashMap::new();
    let mut metadata = HashMap::new();
    for column in columns {
        if column.table_schema.as_ref() != Some(&first.schema)
            || column.table_name.as_ref() != Some(&first.table)
        {
            continue;
        }
        let (Some(name), Some(oid), Some(number)) =
            (&column.source_name, column.table_oid, column.column_id)
        else {
            continue;
        };
        if !referenced.contains(name) {
            continue;
        }
        if source
            .insert(name.clone(), (oid, number, column.type_oid))
            .is_some()
        {
            return Err(stale_preview());
        }
        metadata.insert(
            name.clone(),
            EditableColumn {
                generated: column.generated || column.identity,
                ty: Type::from_oid(column.type_oid),
            },
        );
    }
    let id = Uuid::new_v4();
    let boundary = EditBoundary::new(context.in_transaction(), id);
    let mut statements = Vec::new();
    if context.opens_transaction() {
        // The workspace opens a held transaction before the edit savepoint.
        statements.push("BEGIN".into());
    }
    statements.push(boundary.begin);
    for update in updates {
        let prepared = build_update_sql(update, &metadata, key.map_or(&[], std::slice::from_ref))?;
        statements.push(render_update_sql(&prepared));
    }
    statements.push(boundary.finish);
    Ok(RowUpdatePreview {
        context,
        statements,
        id,
        source,
    })
}

#[derive(Clone, Debug)]
struct EditableColumn {
    generated: bool,
    ty: Option<Type>,
}

#[derive(Debug)]
struct PreparedUpdate {
    sql: String,
    parameters: Vec<EditParameter>,
}

/// Apply a batch atomically. An existing user transaction is preserved with a
/// savepoint; otherwise this function owns and commits the transaction.
pub async fn apply_row_updates(
    client: &PgClient,
    updates: &[RowUpdate],
    in_transaction: bool,
    cancelled: &AtomicBool,
) -> Result<ApplyUpdatesResult, CoreError> {
    apply_row_updates_observed(client, updates, in_transaction, cancelled, None).await
}

pub async fn apply_row_updates_observed(
    client: &PgClient,
    updates: &[RowUpdate],
    in_transaction: bool,
    cancelled: &AtomicBool,
    observer: Option<&dyn StatementObserver>,
) -> Result<ApplyUpdatesResult, CoreError> {
    apply_updates(client, updates, in_transaction, cancelled, observer, None).await
}

pub struct ReviewedUpdates<'a> {
    preview: &'a RowUpdatePreview,
    updates: &'a [RowUpdate],
}

impl RowUpdatePreview {
    pub fn validate<'a>(
        &'a self,
        current: &EditContext,
        updates: &'a [RowUpdate],
    ) -> Result<ReviewedUpdates<'a>, CoreError> {
        check_batch_size(updates)?;
        if &self.context != current {
            return Err(CoreError::message(
                "The connection or transaction changed since review. Review the changes again.",
            ));
        }
        let boundary = EditBoundary::new(current.in_transaction(), self.id);
        let first = usize::from(current.opens_transaction());
        if self.statements.len() != first + updates.len() + 2
            || (first == 1 && self.statements[0] != "BEGIN")
            || self.statements[first] != boundary.begin
            || self.statements.last() != Some(&boundary.finish)
        {
            return Err(stale_preview());
        }
        Ok(ReviewedUpdates {
            preview: self,
            updates,
        })
    }
}

impl ReviewedUpdates<'_> {
    pub async fn apply(
        &self,
        client: &PgClient,
        in_transaction: bool,
        cancelled: &AtomicBool,
        observer: Option<&dyn StatementObserver>,
    ) -> Result<ApplyUpdatesResult, CoreError> {
        if self.preview.context.in_transaction() != in_transaction {
            return Err(stale_preview());
        }
        apply_updates(
            client,
            self.updates,
            in_transaction,
            cancelled,
            observer,
            Some(self.preview),
        )
        .await
    }
}

async fn apply_updates(
    client: &PgClient,
    updates: &[RowUpdate],
    in_transaction: bool,
    cancelled: &AtomicBool,
    observer: Option<&dyn StatementObserver>,
    preview: Option<&RowUpdatePreview>,
) -> Result<ApplyUpdatesResult, CoreError> {
    check_batch_size(updates)?;
    check_cancelled(cancelled)?;
    let EditBoundary {
        savepoint,
        begin,
        finish,
    } = EditBoundary::new(
        in_transaction,
        preview.map_or_else(Uuid::new_v4, |preview| preview.id),
    );
    execute_control(client, &begin, observer).await?;

    let outcome = apply_batch(client, updates, cancelled, observer, preview).await;
    match outcome {
        Ok(default_values) => {
            if let Err(error) = check_cancelled(cancelled) {
                rollback(client, in_transaction, &savepoint, observer).await?;
                return Err(error);
            }
            if let Err(error) = execute_control(client, &finish, observer).await {
                rollback(client, in_transaction, &savepoint, observer).await?;
                return Err(error);
            }
            let inserted_rows = updates
                .iter()
                .filter(|u| matches!(u.action, RowAction::Insert { .. } | RowAction::Clone { .. }))
                .count();
            let deleted_rows = updates
                .iter()
                .filter(|u| matches!(u.action, RowAction::Delete))
                .count();
            Ok(ApplyUpdatesResult {
                updated_rows: updates.len() - inserted_rows - deleted_rows,
                inserted_rows,
                deleted_rows,
                in_transaction,
                default_values,
            })
        }
        Err(error) => {
            rollback(client, in_transaction, &savepoint, observer).await?;
            Err(error)
        }
    }
}

async fn rollback(
    client: &PgClient,
    in_transaction: bool,
    savepoint: &str,
    observer: Option<&dyn StatementObserver>,
) -> Result<(), CoreError> {
    let statements = if in_transaction {
        vec![
            format!("ROLLBACK TO SAVEPOINT {savepoint}"),
            format!("RELEASE SAVEPOINT {savepoint}"),
        ]
    } else {
        vec!["ROLLBACK".to_string()]
    };
    for sql in statements {
        execute_control(client, &sql, observer).await?;
    }
    Ok(())
}

async fn execute_control(
    client: &PgClient,
    sql: &str,
    observer: Option<&dyn StatementObserver>,
) -> Result<(), CoreError> {
    if let Some(observer) = observer {
        observer.started(sql);
    }
    let start = Instant::now();
    let result = client
        .batch_execute(sql)
        .await
        .map(|_| QueryResult::command(0, start.elapsed().as_millis()))
        .map_err(CoreError::from);
    if let Some(observer) = observer {
        observer.finished(sql, result.as_ref(), start.elapsed().as_millis());
    }
    result.map(|_| ())
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), CoreError> {
    if cancelled.load(Ordering::Acquire) {
        return Err(CoreError::Cancelled(
            "Row changes cancelled; no changes were applied.".into(),
        ));
    }
    Ok(())
}

async fn apply_batch(
    client: &PgClient,
    updates: &[RowUpdate],
    cancelled: &AtomicBool,
    observer: Option<&dyn StatementObserver>,
    preview: Option<&RowUpdatePreview>,
) -> Result<Vec<Option<Value>>, CoreError> {
    let mut tables = HashMap::new();
    // Validate the entire batch before executing even the first write. A
    // rollback cannot undo all trigger side effects (e.g. sequence advances).
    let mut batch = Vec::with_capacity(updates.len());
    for (index, update) in updates.iter().enumerate() {
        check_cancelled(cancelled)?;
        let table_key = (update.schema.clone(), update.table.clone());
        if !tables.contains_key(&table_key) {
            let rows = client
                .query(
                    "SELECT a.attname, a.attgenerated <> '' OR a.attidentity <> '', c.oid, a.attnum, a.atttypid
                 FROM pg_class c
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 JOIN pg_attribute a ON a.attrelid = c.oid
                 WHERE n.nspname = $1 AND c.relname = $2 AND c.relkind IN ('r', 'p')
                   AND a.attnum > 0 AND NOT a.attisdropped",
                    &[&update.schema, &update.table],
                )
                .await?;
            let table_oids = rows
                .first()
                .map(|row| row.get::<_, u32>(2))
                .into_iter()
                .collect::<Vec<_>>();
            let keys = load_row_keys(client, &table_oids).await?;
            if let Some(preview) = preview {
                let live = rows
                    .iter()
                    .map(|row| {
                        (
                            row.get::<_, String>(0),
                            (row.get(2), row.get(3), row.get(4)),
                        )
                    })
                    .collect::<HashMap<_, _>>();
                if preview
                    .source
                    .iter()
                    .any(|(name, identity)| live.get(name) != Some(identity))
                {
                    return Err(stale_preview());
                }
            }
            let columns = rows
                .into_iter()
                .map(|row| {
                    (
                        row.get::<_, String>(0),
                        EditableColumn {
                            generated: row.get(1),
                            ty: Type::from_oid(row.get(4)),
                        },
                    )
                })
                .collect::<HashMap<_, _>>();
            tables.insert(table_key.clone(), (columns, keys));
        }
        let (columns, keys) = &tables[&table_key];
        let prepared = build_update_sql(update, columns, keys)?;
        let history_sql = render_update_sql(&prepared);
        if let Some(preview) = preview {
            let first_update = 1 + usize::from(preview.context.opens_transaction());
            if preview.statements.get(first_update + index) != Some(&history_sql) {
                return Err(stale_preview());
            }
        }
        batch.push((update, prepared, history_sql));
    }

    let mut default_values = Vec::with_capacity(updates.len());
    for (index, (update, prepared, history_sql)) in batch.into_iter().enumerate() {
        check_cancelled(cancelled)?;
        let parameters = prepared
            .parameters
            .iter()
            .map(|value| value as &(dyn ToSql + Sync))
            .collect::<Vec<_>>();
        if let Some(observer) = observer {
            observer.started(&history_sql);
        }
        let start = Instant::now();
        let result = if update.default_columns.is_empty() && update.action.returning().is_empty() {
            client
                .execute(&prepared.sql, &parameters)
                .await
                .map_err(CoreError::from)
                .and_then(|affected| ensure_one_row(affected, index).map(|()| None))
        } else {
            client
                .query(&prepared.sql, &parameters)
                .await
                .map_err(CoreError::from)
                .and_then(|rows| {
                    ensure_one_row(rows.len() as u64, index)?;
                    row_to_json(&rows[0]).map(Some)
                })
        };
        if let Some(observer) = observer {
            let elapsed = start.elapsed().as_millis();
            let command = QueryResult::command(1, elapsed);
            observer.finished(&history_sql, result.as_ref().map(|_| &command), elapsed);
        }
        default_values.push(result?);
    }
    Ok(default_values)
}

fn ensure_one_row(affected: u64, index: usize) -> Result<(), CoreError> {
    if affected != 1 {
        return Err(CoreError::message(format!(
            "Statement {} matched {affected} rows instead of one. Refresh the result and retry. No changes were applied.",
            index + 1
        )));
    }
    Ok(())
}

fn build_update_sql(
    update: &RowUpdate,
    columns: &HashMap<String, EditableColumn>,
    keys: &[RowKey],
) -> Result<PreparedUpdate, CoreError> {
    if columns.is_empty() {
        return Err(CoreError::message(
            "This source table is unavailable or is not an editable table.",
        ));
    }
    let defaults = update.default_columns.iter().collect::<BTreeSet<_>>();
    if defaults
        .iter()
        .any(|name| update.values.contains_key(*name))
    {
        return Err(CoreError::message(
            "Provide either a value or DEFAULT for each changed column.",
        ));
    }
    let changed = update
        .values
        .keys()
        .chain(defaults.iter().copied())
        .collect::<BTreeSet<_>>();
    let copied = update.action.copied();
    let returning = update.action.returning();
    for name in update
        .original
        .keys()
        .chain(changed.iter().copied())
        .chain(copied)
        .chain(returning)
    {
        if !columns.contains_key(name) {
            return Err(CoreError::message(format!("Unknown source column: {name}")));
        }
    }
    for name in changed.iter().copied().chain(copied) {
        if columns[name].generated {
            return Err(CoreError::message(format!(
                "Generated and identity columns are read-only. Cannot edit {name}."
            )));
        }
    }
    if !matches!(update.action, RowAction::Update) && !defaults.is_empty() {
        return Err(CoreError::message(
            "Omit default columns when inserting rows.",
        ));
    }
    let table = format!(
        "{}.{}",
        quote_ident(&update.schema),
        quote_ident(&update.table)
    );
    let mut parameters = Vec::new();
    let mut bind = |name: &str, value: &Value| {
        parameters.push(EditParameter::new(value, columns[name].ty.as_ref()));
        format!("${}", parameters.len())
    };
    let mut sql = match &update.action {
        RowAction::Insert { .. } | RowAction::Clone { .. } => {
            if returning.is_empty()
                || returning.iter().collect::<BTreeSet<_>>().len() != returning.len()
            {
                return Err(CoreError::message(
                    "Choose distinct source columns to return after inserting.",
                ));
            }
            if copied.iter().any(|name| changed.contains(name))
                || copied.iter().collect::<BTreeSet<_>>().len() != copied.len()
            {
                return Err(CoreError::message(
                    "Provide each inserted column only once.",
                ));
            }
            let names = changed
                .iter()
                .copied()
                .chain(copied)
                .map(|name| quote_ident(name))
                .collect::<Vec<_>>();
            let values = changed
                .iter()
                .map(|&name| bind(name, &update.values[name]))
                .chain(copied.iter().map(|name| quote_ident(name)))
                .collect::<Vec<_>>();
            if matches!(update.action, RowAction::Clone { .. }) {
                let predicates = row_predicate(update, columns, keys, &mut bind)?;
                if names.is_empty() {
                    // A zero-column SELECT still checks the clone source and
                    // inserts one row of defaults only when the source matches.
                    format!("INSERT INTO {table}\nSELECT FROM {table}\nWHERE {predicates}")
                } else {
                    format!(
                        "INSERT INTO {table} ({})\nSELECT {}\nFROM {table}\nWHERE {predicates}",
                        names.join(", "),
                        values.join(", ")
                    )
                }
            } else if names.is_empty() {
                format!("INSERT INTO {table} DEFAULT VALUES")
            } else {
                format!(
                    "INSERT INTO {table} ({})\nVALUES ({})",
                    names.join(", "),
                    values.join(", ")
                )
            }
        }
        RowAction::Delete => {
            if !changed.is_empty() {
                return Err(CoreError::message("A deletion cannot include new values."));
            }
            let predicates = row_predicate(update, columns, keys, &mut bind)?;
            format!("DELETE FROM {table}\nWHERE {predicates}")
        }
        RowAction::Update => {
            if changed.is_empty() {
                return Err(CoreError::message("No changed values were provided."));
            }
            for &name in &changed {
                if !update.overwrite_changed_cells && !update.original.contains_key(name) {
                    return Err(CoreError::message(format!(
                        "Missing original value for {name}; refresh the result before editing."
                    )));
                }
            }
            let assignments = changed
                .iter()
                .map(|&name| {
                    let value = if defaults.contains(name) {
                        "DEFAULT".into()
                    } else {
                        bind(name, &update.values[name])
                    };
                    format!("{} = {value}", quote_ident(name))
                })
                .collect::<Vec<_>>()
                .join(",\n    ");

            let predicates = row_predicate(update, columns, keys, &mut bind)?;
            format!("UPDATE {table}\nSET {assignments}\nWHERE {predicates}")
        }
    };
    if !defaults.is_empty() || !returning.is_empty() {
        let names = defaults
            .into_iter()
            .chain(returning)
            .map(|name| quote_ident(name))
            .collect::<Vec<_>>();
        sql.push_str(&format!("\nRETURNING {}", names.join(", ")));
    }
    Ok(PreparedUpdate { sql, parameters })
}

fn row_predicate(
    update: &RowUpdate,
    columns: &HashMap<String, EditableColumn>,
    keys: &[RowKey],
    bind: &mut impl FnMut(&str, &Value) -> String,
) -> Result<String, CoreError> {
    let key = keys.iter().find(|key| {
        key.schema == update.schema && key.table == update.table
            && !key.columns.is_empty()
            && key.columns.len() == update.key_columns.len()
            && key.columns.iter().all(|name| update.key_columns.contains(name))
    }).ok_or_else(|| CoreError::message(
        "Editing requires a complete primary key or usable unique key in the result. Include every key column and run the query again."
    ))?;
    if key.columns.iter().any(|name| {
        update
            .original
            .get(name)
            .is_none_or(|value| value.is_null() && (key.primary_key || !key.nulls_not_distinct))
    }) {
        return Err(CoreError::message(
            "The selected row key is missing a value or contains NULL without NULLS NOT DISTINCT uniqueness. Refresh the result before editing.",
        ));
    }
    // Put the key first, using its original value even when the key itself changes.
    let mut predicates = Vec::new();
    for name in &key.columns {
        let quoted = quote_ident(name);
        let original = &update.original[name];
        predicates.push(if original.is_null() {
            format!("{quoted} IS NULL")
        } else {
            format!("{quoted} = {}", bind(name, original))
        });
    }
    if !update.overwrite_changed_cells {
        let guarded = if matches!(update.action, RowAction::Update) {
            update
                .values
                .keys()
                .chain(&update.default_columns)
                .collect::<BTreeSet<_>>()
        } else {
            update.original.keys().collect()
        };
        for name in guarded {
            if key.columns.contains(name) {
                continue;
            }
            let quoted = quote_ident(name);
            // PostgreSQL json has no equality operator. All other editable
            // types compare directly, including arrays with nonstandard bounds.
            let column = match columns[name].ty {
                Some(Type::JSON) => format!("{quoted}::jsonb"),
                Some(Type::JSON_ARRAY) => format!("{quoted}::jsonb[]"),
                _ => quoted,
            };
            let original = bind(name, &update.original[name]);
            predicates.push(format!("{column} IS NOT DISTINCT FROM {original}"));
        }
    }
    let predicates = predicates.join("\n  AND ");
    Ok(predicates)
}

#[derive(Debug, PartialEq)]
enum EditParameter {
    Null,
    Boolean(bool),
    Integer(i64),
    Text(String),
}

impl EditParameter {
    fn new(value: &Value, ty: Option<&Type>) -> Self {
        if value.is_null() {
            return Self::Null;
        }
        if ty == Some(&Type::BOOL)
            && let Some(b) = value.as_bool()
        {
            return Self::Boolean(b);
        }
        if matches!(ty, Some(&Type::INT2 | &Type::INT4 | &Type::INT8))
            && let Some(n) = value.as_i64().or_else(|| value.as_str()?.parse().ok())
        {
            return Self::Integer(n);
        }
        Self::Text(match value {
            // The editor already supplies lossless PostgreSQL array literals.
            // Core callers can also provide arrays of individual values.
            Value::Array(values) if matches!(ty.map(Type::kind), Some(Kind::Array(_))) => {
                array_input(values)
            }
            Value::String(raw) => raw.clone(),
            other => other.to_string(),
        })
    }

    fn literal(&self) -> String {
        match self {
            Self::Null => "NULL".into(),
            Self::Boolean(value) => value.to_string(),
            Self::Integer(value) => value.to_string(),
            Self::Text(value) => format!("E'{}'", value.replace('\\', "\\\\").replace('\'', "''")),
        }
    }
}

// Use PostgreSQL's text *wire format*. Each placeholder still has its own
// inferred SQL type. PostgreSQL parses enums, exact numerics, dates, arrays
// and JSON with their native input functions, without interpolating SQL.
impl ToSql for EditParameter {
    fn to_sql(
        &self,
        _: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        match self {
            Self::Null => return Ok(IsNull::Yes),
            Self::Boolean(value) => out.extend_from_slice(if *value { b"true" } else { b"false" }),
            Self::Integer(value) => out.extend_from_slice(value.to_string().as_bytes()),
            Self::Text(value) => out.extend_from_slice(value.as_bytes()),
        }
        Ok(IsNull::No)
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, _: &Type) -> Format {
        Format::Text
    }

    to_sql_checked!();
}

fn array_input(values: &[Value]) -> String {
    let elements = values
        .iter()
        .map(|value| match value {
            Value::Null => "NULL".into(),
            Value::Array(nested) => array_input(nested),
            _ => {
                let text = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
            }
        })
        .collect::<Vec<_>>();
    format!("{{{}}}", elements.join(","))
}

/// Render only generated placeholders. A value or quoted identifier containing
/// "$1" is never reinterpreted, and the result is never used for binding.
fn render_update_sql(prepared: &PreparedUpdate) -> String {
    let mut output = String::new();
    let mut chars = prepared.sql.chars().peekable();
    let mut quoted = false;
    while let Some(ch) = chars.next() {
        if ch == '"' {
            quoted = !quoted;
        }
        if ch == '$' && !quoted && chars.peek().is_some_and(char::is_ascii_digit) {
            let mut digits = String::new();
            while chars.peek().is_some_and(char::is_ascii_digit) {
                digits.push(chars.next().unwrap());
            }
            let value = &prepared.parameters[digits.parse::<usize>().unwrap() - 1];
            output.push_str(&value.literal());
        } else {
            output.push(ch);
        }
    }
    output
}

fn quote_ident(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn columns() -> HashMap<String, EditableColumn> {
        [
            ("id", false),
            ("tenant_id", false),
            ("note", false),
            ("calculated", true),
        ]
        .into_iter()
        .map(|(name, generated)| {
            (
                name.to_string(),
                EditableColumn {
                    generated,
                    ty: Some(match name {
                        "id" => Type::INT8,
                        "tenant_id" => Type::INT4,
                        _ => Type::TEXT,
                    }),
                },
            )
        })
        .collect()
    }

    fn keys() -> Vec<RowKey> {
        vec![RowKey {
            schema: "odd\"schema".into(),
            table: "orders".into(),
            columns: vec!["id".into(), "tenant_id".into()],
            primary_key: true,
            nulls_not_distinct: false,
        }]
    }

    fn update() -> RowUpdate {
        RowUpdate {
            action: Default::default(),
            schema: "odd\"schema".into(),
            table: "orders".into(),
            key_columns: vec!["id".into(), "tenant_id".into()],
            overwrite_changed_cells: false,
            default_columns: Vec::new(),
            values: json!({"note": "'; DROP TABLE orders; --"})
                .as_object()
                .unwrap()
                .clone(),
            original: json!({"id": "9223372036854775807", "tenant_id": 7, "note": null})
                .as_object()
                .unwrap()
                .clone(),
        }
    }

    #[test]
    fn smart_review_binds_the_update_and_savepoint_to_the_reviewed_session() {
        let edits = [update()];
        let key = &keys()[0];
        let projection = [
            ("id", Type::INT8),
            ("tenant_id", Type::INT4),
            ("note", Type::TEXT),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (name, ty))| ColumnMeta {
            name: name.into(),
            source_name: Some(name.into()),
            type_oid: ty.oid(),
            type_name: ty.name().into(),
            is_enum: false,
            table_oid: Some(42),
            table_schema: Some(key.schema.clone()),
            table_name: Some(key.table.clone()),
            column_id: Some(index as i16 + 1),
            nullable: Some(name == "note"),
            generated: false,
            identity: false,
            has_default: false,
            primary_key: name != "note",
        })
        .collect::<Vec<_>>();
        let context = EditContext {
            connection_id: "local".into(),
            connection_updated_at: "v1".into(),
            transaction_id: None,
            commit_mode: CommitMode::Smart,
        };
        let mut preview =
            preview_row_updates(&edits, &projection, Some(key), context.clone()).unwrap();
        let prepared = build_update_sql(&edits[0], &columns(), &keys()).unwrap();
        let sql = &preview.statements;
        assert_eq!(sql.len(), 4);
        assert_eq!(sql[0], "BEGIN");
        assert!(sql[1].starts_with("SAVEPOINT catabase_edit_"));
        assert_eq!(sql[2], render_update_sql(&prepared));
        assert_eq!(sql[3], format!("RELEASE {}", sql[1]));
        assert!(preview.validate(&context, &edits).is_ok());

        for changed in [
            EditContext {
                connection_id: "other".into(),
                ..context.clone()
            },
            EditContext {
                connection_updated_at: "v2".into(),
                ..context.clone()
            },
            EditContext {
                transaction_id: Some("new".into()),
                ..context.clone()
            },
            EditContext {
                commit_mode: CommitMode::Auto,
                ..context.clone()
            },
        ] {
            assert!(preview.validate(&changed, &edits).is_err());
        }
        preview.statements[3] = "COMMIT".into();
        assert!(preview.validate(&context, &edits).is_err());
    }

    #[test]
    fn default_assignment_is_guarded_and_returns_the_value() {
        let mut edit = update();
        edit.values.clear();
        edit.default_columns = vec!["note".into()];
        let prepared = build_update_sql(&edit, &columns(), &keys()).unwrap();
        assert!(prepared.sql.contains("SET \"note\" = DEFAULT"));
        assert!(prepared.sql.contains("\"note\" IS NOT DISTINCT FROM $3"));
        assert!(prepared.sql.ends_with("RETURNING \"note\""));
        assert_eq!(prepared.parameters[2], EditParameter::Null);

        edit.original.remove("note");
        assert!(build_update_sql(&edit, &columns(), &keys()).is_err());
        edit.overwrite_changed_cells = true;
        assert!(build_update_sql(&edit, &columns(), &keys()).is_ok());
        edit.values.insert("note".into(), json!("DEFAULT"));
        assert!(build_update_sql(&edit, &columns(), &keys()).is_err());
        edit.values.clear();
        edit.default_columns = vec!["calculated".into()];
        assert!(build_update_sql(&edit, &columns(), &keys()).is_err());
    }

    #[test]
    fn history_rendering_preserves_parameter_values_and_dollar_identifiers() {
        let prepared = PreparedUpdate {
            sql: "UPDATE \"t$1\" SET \"a\"\"$2\" = $1, b = $2 WHERE id = $3".into(),
            parameters: vec![
                EditParameter::Text("$2\\'injected".into()),
                EditParameter::Null,
                EditParameter::Text("x$1".into()),
            ],
        };
        assert_eq!(
            render_update_sql(&prepared),
            "UPDATE \"t$1\" SET \"a\"\"$2\" = E'$2\\\\''injected', b = NULL WHERE id = E'x$1'"
        );
    }

    #[test]
    fn update_sql_keeps_values_parameterized_and_identifiers_quoted() {
        let prepared = build_update_sql(&update(), &columns(), &keys()).unwrap();
        assert_eq!(
            prepared.sql,
            r#"UPDATE "odd""schema"."orders"
SET "note" = $1
WHERE "id" = $2
  AND "tenant_id" = $3
  AND "note" IS NOT DISTINCT FROM $4"#
        );
        assert_eq!(
            render_update_sql(&prepared),
            r#"UPDATE "odd""schema"."orders"
SET "note" = E'''; DROP TABLE orders; --'
WHERE "id" = 9223372036854775807
  AND "tenant_id" = 7
  AND "note" IS NOT DISTINCT FROM NULL"#
        );
    }

    #[test]
    fn rejects_partial_primary_keys_generated_and_unknown_columns() {
        let mut row = update();
        row.key_columns.pop();
        assert!(
            build_update_sql(&row, &columns(), &keys())
                .unwrap_err()
                .to_string()
                .contains("complete primary key")
        );
        row = update();
        row.values.insert("calculated".into(), json!(10));
        assert!(
            build_update_sql(&row, &columns(), &keys())
                .unwrap_err()
                .to_string()
                .contains("Generated")
        );
        row = update();
        row.values.insert("unknown".into(), json!(10));
        assert!(
            build_update_sql(&row, &columns(), &keys())
                .unwrap_err()
                .to_string()
                .contains("Unknown")
        );
    }

    #[test]
    fn requires_exactly_one_affected_row_and_honors_cancellation() {
        assert!(ensure_one_row(1, 0).is_ok());
        assert!(ensure_one_row(0, 0).is_err());
        assert!(ensure_one_row(2, 0).is_err());
        assert!(check_cancelled(&AtomicBool::new(true)).is_err());
    }

    #[test]
    fn json_parameters_preserve_raw_numbers_and_sql_null_distinction() {
        let mut metadata = columns();
        metadata.insert(
            "payload".into(),
            EditableColumn {
                generated: false,
                ty: Some(Type::JSONB),
            },
        );
        let mut row = update();
        let raw = r#"{"id":9223372036854775807,"amount":0.123456789012345678901}"#;
        row.values
            .insert("payload".into(), Value::String(raw.into()));
        row.original
            .insert("payload".into(), Value::String("null".into()));
        let prepared = build_update_sql(&row, &metadata, &keys()).unwrap();
        assert!(prepared.sql.contains("\"payload\" = $2"));
        assert!(prepared.sql.contains("\"payload\" IS NOT DISTINCT FROM $6"));
        assert_eq!(prepared.parameters[1], EditParameter::Text(raw.into()));
        assert_eq!(prepared.parameters[5], EditParameter::Text("null".into()));
        row.values.insert("payload".into(), Value::Null);
        assert_eq!(
            build_update_sql(&row, &metadata, &keys())
                .unwrap()
                .parameters[1],
            EditParameter::Null
        );
    }

    #[test]
    fn ignores_unmodified_columns_but_guards_every_changed_cell() {
        let mut row = update();
        // This value must not become a bound parameter or a predicate.
        row.original
            .insert("calculated".into(), json!("<unsupported>"));
        let prepared = build_update_sql(&row, &columns(), &keys()).unwrap();
        assert!(!prepared.sql.contains("calculated"));
        assert!(!render_update_sql(&prepared).contains("<unsupported>"));
        assert_eq!(prepared.parameters.len(), 4);
        row.values.insert("id".into(), json!("42"));
        let prepared = build_update_sql(&row, &columns(), &keys()).unwrap();
        assert_eq!(prepared.parameters[0], EditParameter::Integer(42));
        assert_eq!(prepared.parameters[2], EditParameter::Integer(i64::MAX));
        assert_eq!(prepared.sql.matches("\"id\"").count(), 2);
        row.original.remove("note");
        assert!(
            build_update_sql(&row, &columns(), &keys())
                .unwrap_err()
                .to_string()
                .contains("Missing original")
        );
    }

    #[test]
    fn unique_keys_are_authoritative_and_nulls_require_non_distinct_uniqueness() {
        let mut row = update();
        row.key_columns = vec!["note".into()];
        let mut key = keys().remove(0);
        key.columns = row.key_columns.clone();
        key.primary_key = false;
        assert!(build_update_sql(&row, &columns(), &keys()).is_err());
        assert!(build_update_sql(&row, &columns(), &[key.clone()]).is_err());
        key.nulls_not_distinct = true;
        let prepared = build_update_sql(&row, &columns(), &[key.clone()]).unwrap();
        assert!(prepared.sql.contains("\"note\" IS NULL"));
        assert!(!prepared.sql.contains("\"id\""));
        row.original.insert("note".into(), json!("unique value"));
        key.nulls_not_distinct = false;
        assert!(
            build_update_sql(&row, &columns(), &[key.clone()])
                .unwrap()
                .sql
                .contains("WHERE \"note\" = $2")
        );
        key.table = "other".into();
        assert!(build_update_sql(&row, &columns(), &[key]).is_err());
        row = update();
        row.original.remove("tenant_id");
        assert!(build_update_sql(&row, &columns(), &keys()).is_err());
    }
}
