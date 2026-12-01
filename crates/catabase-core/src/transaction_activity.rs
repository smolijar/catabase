use std::{collections::HashMap, sync::atomic::Ordering, time::Duration};

use serde::{Deserialize, Serialize};
use tokio_postgres::SimpleQueryMessage;
use uuid::Uuid;

use crate::{CoreError, PgClient, QueryCancellation};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransactionActivity {
    pub inserted: u64,
    pub updated: u64,
    pub deleted: u64,
    pub tables: usize,
    pub by_table: Vec<TransactionTableActivity>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionTableActivity {
    pub table: String,
    pub inserted: u64,
    pub updated: u64,
    pub deleted: u64,
}

type RowCounters = HashMap<u32, TransactionTableActivity>;

pub struct TransactionActivityTracker {
    previous: Option<RowCounters>,
    observed: RowCounters,
    available: bool,
}

impl Default for TransactionActivityTracker {
    fn default() -> Self {
        Self {
            previous: None,
            observed: HashMap::new(),
            available: true,
        }
    }
}

impl TransactionActivityTracker {
    pub fn totals(&self) -> Option<TransactionActivity> {
        self.available.then(|| {
            let mut totals = TransactionActivity {
                tables: self.observed.len(),
                ..TransactionActivity::default()
            };
            for table in self.observed.values() {
                totals.inserted = totals.inserted.saturating_add(table.inserted);
                totals.updated = totals.updated.saturating_add(table.updated);
                totals.deleted = totals.deleted.saturating_add(table.deleted);
                totals.by_table.push(table.clone());
            }
            totals
                .by_table
                .sort_by(|left, right| left.table.cmp(&right.table));
            totals
        })
    }

    pub async fn before_write(
        &mut self,
        client: &PgClient,
        ssl: bool,
        cancellation: &QueryCancellation,
        settings_in_batch: bool,
    ) -> Result<(), CoreError> {
        if self.previous.is_none() && self.available && !cancellation.flag().load(Ordering::Acquire)
        {
            // A snapshot before SET TRANSACTION in the same batch would prevent
            // PostgreSQL from changing transaction isolation or taking a snapshot.
            if !settings_in_batch {
                self.previous = read_counters(client, ssl, cancellation).await?;
            }
            self.available = self.previous.is_some();
        }
        Ok(())
    }

    pub async fn after_write(
        &mut self,
        client: &PgClient,
        ssl: bool,
        cancellation: &QueryCancellation,
    ) -> Result<(), CoreError> {
        if self.previous.is_none() {
            return Ok(());
        }
        if let Some(latest) = read_counters(client, ssl, cancellation).await? {
            self.update(latest);
            self.available = true;
        } else {
            self.available = false;
        }
        Ok(())
    }

    fn update(&mut self, latest: RowCounters) {
        let Some(previous) = &self.previous else {
            return;
        };
        for (table, counters) in &latest {
            let start = previous.get(table);
            let inserted = counters
                .inserted
                .saturating_sub(start.map_or(0, |row| row.inserted));
            let updated = counters
                .updated
                .saturating_sub(start.map_or(0, |row| row.updated));
            let deleted = counters
                .deleted
                .saturating_sub(start.map_or(0, |row| row.deleted));
            if inserted != 0 || updated != 0 || deleted != 0 {
                let observed = self.observed.entry(*table).or_default();
                observed.table.clone_from(&counters.table);
                observed.inserted = observed.inserted.saturating_add(inserted);
                observed.updated = observed.updated.saturating_add(updated);
                observed.deleted = observed.deleted.saturating_add(deleted);
            }
        }
        self.previous = Some(latest);
    }
}

async fn read_counters(
    client: &PgClient,
    ssl: bool,
    cancellation: &QueryCancellation,
) -> Result<Option<RowCounters>, CoreError> {
    // The savepoint isolates a counters failure or cancellation from the user's
    // transaction. Roll back the temporary timeout setting even on success.
    let savepoint = format!("catabase_counts_{}", Uuid::new_v4().simple());
    let restore = format!("ROLLBACK TO SAVEPOINT {savepoint}; RELEASE SAVEPOINT {savepoint}");
    let sql = format!(
        "SAVEPOINT {savepoint}; SET LOCAL statement_timeout = '1000ms';
         SELECT pg_catalog.current_setting('track_counts');
         SELECT relid, pg_catalog.format('%I.%I', schemaname, relname),
                n_tup_ins, n_tup_upd, n_tup_del
           FROM pg_catalog.pg_stat_xact_user_tables
          WHERE n_tup_ins <> 0 OR n_tup_upd <> 0 OR n_tup_del <> 0;
         {restore}"
    );
    let messages = match cancellation
        .run(client, ssl, async { Ok(client.simple_query(&sql).await?) })
        .await
    {
        Ok(messages) => messages,
        Err(CoreError::Cancelled(_)) => return Ok(None),
        Err(error @ CoreError::ConnectionDiscarded(_)) => return Err(error),
        Err(error) if error.pg_info().and_then(|info| info.code).as_deref() == Some("25P02") => {
            // A transaction already in the failed state rejected the initial
            // SAVEPOINT. Leave any user savepoints available for recovery.
            return Ok(None);
        }
        Err(_) => {
            if !matches!(
                tokio::time::timeout(Duration::from_secs(2), client.batch_execute(&restore)).await,
                Ok(Ok(()))
            ) {
                return Err(CoreError::ConnectionDiscarded(
                    "The transaction session could not be recovered after a row count check."
                        .into(),
                ));
            }
            return Ok(None);
        }
    };
    let mut rows = messages.iter().filter_map(|message| match message {
        SimpleQueryMessage::Row(row) => Some(row),
        _ => None,
    });
    if rows.next().and_then(|row| row.get(0)) != Some("on") {
        return Ok(None);
    }
    let counters = rows
        .map(|row| {
            Some((
                row.get(0)?.parse().ok()?,
                TransactionTableActivity {
                    table: row.get(1)?.into(),
                    inserted: row.get(2)?.parse().ok()?,
                    updated: row.get(3)?.parse().ok()?,
                    deleted: row.get(4)?.parse().ok()?,
                },
            ))
        })
        .collect();
    Ok(counters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_inserts_and_updates_to_the_tables_that_changed() {
        let prior_rows = TransactionTableActivity {
            table: "public.users".into(),
            inserted: 40,
            ..TransactionTableActivity::default()
        };
        let mut tracker = TransactionActivityTracker {
            previous: Some(HashMap::from([(1, prior_rows.clone())])),
            ..TransactionActivityTracker::default()
        };
        let audit = TransactionTableActivity {
            table: "audit.changes".into(),
            inserted: 32,
            ..TransactionTableActivity::default()
        };
        tracker.update(HashMap::from([
            (
                1,
                TransactionTableActivity {
                    updated: 32,
                    ..prior_rows
                },
            ),
            (2, audit.clone()),
        ]));

        assert_eq!(
            tracker.totals(),
            Some(TransactionActivity {
                inserted: 32,
                updated: 32,
                deleted: 0,
                tables: 2,
                by_table: vec![
                    audit,
                    TransactionTableActivity {
                        table: "public.users".into(),
                        updated: 32,
                        ..TransactionTableActivity::default()
                    },
                ],
            })
        );
    }
}
