//! Policy shared by SQL review and the last check under the session lock.
use crate::{
    CommitMode, CoreError, StatementKind, StatementRange, classify_statement,
    sql::leading_keywords, sql_safety::batch_has_simple_boundaries,
};
use serde::{Deserialize, Serialize};
use sqlparser::{
    dialect::PostgreSqlDialect,
    tokenizer::{Token, Tokenizer},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunRoute {
    Standard,
    AutoBatch,
    SmartOutside,
    ManualBlocked,
    TransactionOpen,
    ExplicitTransaction,
    Mixed,
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryPlan {
    pub mode: CommitMode,
    pub transaction_id: Option<String>,
    pub route: RunRoute,
    pub command: Option<String>,
    pub page_size: Option<usize>,
}

impl QueryPlan {
    pub fn new(
        sql: &str,
        statements: &[StatementRange],
        mode: CommitMode,
        transaction_id: Option<&str>,
        page_size: Option<usize>,
    ) -> Result<Self, CoreError> {
        use RunRoute::*;
        let batch = statements.len() > 1;
        let mut commands = statements.iter().filter_map(|s| outside_command(&s.text));
        let first = commands.next();
        let mut count = usize::from(first.is_some());
        let mut command = first;
        for next in commands {
            count += 1;
            if Some(next) != first {
                command = None;
            }
        }
        let explicit = statements.iter().any(|s| {
            matches!(
                classify_statement(&s.text),
                StatementKind::TxBegin | StatementKind::TxCommit | StatementKind::TxRollback
            )
        });
        let route = if explicit {
            if count > 0 {
                ExplicitTransaction
            } else {
                Standard
            }
        } else if transaction_id.is_some() {
            if count > 0 { TransactionOpen } else { Standard }
        } else if mode == CommitMode::Auto && batch {
            AutoBatch
        } else if count == 0 || mode == CommitMode::Auto {
            Standard
        } else if mode == CommitMode::Manual {
            ManualBlocked
        } else if count < statements.len() {
            // Never promote ordinary writes into independently committed ones.
            Mixed
        } else {
            SmartOutside
        };
        if batch
            && transaction_id.is_none()
            && (mode == CommitMode::Auto || route == SmartOutside)
            && !batch_has_simple_boundaries(sql)
        {
            return Err(CoreError::message(
                "Cannot safely split this batch. Run the statements individually.",
            ));
        }
        Ok(Self {
            mode,
            transaction_id: transaction_id.map(str::to_owned),
            route,
            command: command.map(str::to_owned),
            page_size,
        })
    }

    pub fn runs_separately(&self) -> bool {
        matches!(self.route, RunRoute::AutoBatch | RunRoute::SmartOutside)
    }

    pub fn check_review(&self, reviewed: Option<&Self>) -> Result<(), CoreError> {
        match self.route {
            RunRoute::Standard | RunRoute::AutoBatch | RunRoute::SmartOutside => (),
            _ => {
                return Err(CoreError::message(
                    "These statements cannot run in the selected transaction. Review the SQL and commit mode.",
                ));
            }
        }
        if reviewed != Some(self) {
            return Err(CoreError::message(
                "The execution settings or transaction changed. Run again to review the SQL.",
            ));
        }
        Ok(())
    }
}

// Match only top-level commands known to require a transaction boundary.
// Unknown syntax retains the normal Smart commit safeguards. Never retry a
// failed statement outside its original transaction.
fn outside_command(sql: &str) -> Option<&'static str> {
    let words = leading_keywords(sql, 4);
    let words = words.iter().map(String::as_str).collect::<Vec<_>>();
    match words.as_slice() {
        ["create", "index", "concurrently", ..] => Some("CREATE INDEX CONCURRENTLY"),
        ["create", "unique", "index", "concurrently"] => Some("CREATE UNIQUE INDEX CONCURRENTLY"),
        ["drop", "index", "concurrently", ..] => Some("DROP INDEX CONCURRENTLY"),
        ["vacuum", ..] => Some("VACUUM"),
        ["discard", "all", ..] => Some("DISCARD ALL"),
        ["create", "database", ..] => Some("CREATE DATABASE"),
        ["drop", "database", ..] => Some("DROP DATABASE"),
        ["create", "tablespace", ..] => Some("CREATE TABLESPACE"),
        ["drop", "tablespace", ..] => Some("DROP TABLESPACE"),
        ["alter", "system", ..] => Some("ALTER SYSTEM"),
        ["reindex", ..] | ["cluster", ..] | ["alter", "database" | "table", ..] => {
            utility_command(sql)
        }
        _ => None,
    }
}

fn utility_command(sql: &str) -> Option<&'static str> {
    let tokens = Tokenizer::new(&PostgreSqlDialect {}, sql).tokenize().ok()?;
    // Keep quoted identifiers and literals opaque, even when they spell a keyword.
    let tokens = tokens
        .into_iter()
        .filter_map(|t| match t {
            Token::Whitespace(_) | Token::SemiColon => None,
            Token::Word(w) if w.quote_style.is_none() => Some(w.value.to_ascii_lowercase()),
            Token::LParen | Token::RParen | Token::Comma | Token::Period | Token::Number(_, _) => {
                Some(t.to_string())
            }
            _ => Some(String::new()),
        })
        .collect::<Vec<_>>();
    let words = tokens.iter().map(String::as_str).collect::<Vec<_>>();
    let (cmd, mut rest) = words.split_first()?;
    let mut concurrent = false;
    if matches!(*cmd, "reindex" | "cluster") && rest.first() == Some(&"(") {
        let end = rest.iter().position(|v| *v == ")")?;
        concurrent = rest[1..end].split(|v| *v == ",").any(|option| {
            matches!(
                option,
                ["concurrently"] | ["concurrently", "true" | "on" | "yes" | "1"]
            )
        });
        rest = &rest[end + 1..];
    }
    match (*cmd, rest) {
        ("reindex", ["database" | "schema" | "system", ..]) => Some("REINDEX"),
        ("reindex", ["index" | "table", ..])
            if concurrent || rest.get(1) == Some(&"concurrently") =>
        {
            Some("REINDEX CONCURRENTLY")
        }
        ("cluster", [] | ["verbose"]) => Some("CLUSTER"),
        ("alter", ["database", _, "set", "tablespace", _]) => Some("ALTER DATABASE SET TABLESPACE"),
        (
            "alter",
            ["table", .., "detach", "partition", _, "concurrently"]
            | [
                "table",
                ..,
                "detach",
                "partition",
                _,
                ".",
                _,
                "concurrently",
            ],
        ) => Some("ALTER TABLE DETACH PARTITION CONCURRENTLY"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CommitMode::*;
    use RunRoute::*;

    const INDEX: &str = "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx ON jobs(id);";

    fn plan(mode: CommitMode, sql: &str, tx: Option<&str>) -> QueryPlan {
        QueryPlan::new(sql, &crate::split_statements(sql), mode, tx, Some(200)).unwrap()
    }

    #[test]
    fn checks_the_entire_selection_before_any_commit() {
        let pair = INDEX.repeat(2);
        let mixed = format!("UPDATE jobs SET id=2; {INDEX}");
        for (mode, sql, route) in [
            (Smart, INDEX, SmartOutside),
            (Smart, &pair, SmartOutside),
            (Auto, &pair, AutoBatch),
            (Manual, &pair, ManualBlocked),
            (Manual, INDEX, ManualBlocked),
            (Auto, INDEX, Standard),
            (Smart, &mixed, Mixed),
            (Auto, &mixed, AutoBatch),
            (Smart, "select 1; select 2", Standard),
            (Auto, "select ';'; DO $$BEGIN PERFORM 1; END$$;", AutoBatch),
            (Auto, "BEGIN; VACUUM; END", ExplicitTransaction),
        ] {
            assert_eq!(plan(mode, sql, None).route, route, "{mode:?} {sql}");
        }
        for mode in [Smart, Auto, Manual] {
            assert_eq!(plan(mode, INDEX, Some("t")).route, TransactionOpen);
            assert_eq!(
                plan(mode, "SELECT 1; UPDATE jobs SET id=2", Some("t")).route,
                Standard
            );
        }
        let p = plan(Auto, &pair, None);
        assert!(p.check_review(None).is_err());
        assert!(p.check_review(Some(&p)).is_ok());
        assert!(p.check_review(Some(&plan(Smart, &pair, None))).is_err());
        assert!(
            plan(Manual, INDEX, None)
                .check_review(Some(&plan(Manual, INDEX, None)))
                .is_err()
        );
        assert!(
            plan(Auto, "select 1; select 2", Some("t"))
                .check_review(Some(&plan(Auto, "select 1; select 2", None)))
                .is_err()
        );
        let body =
            "CREATE FUNCTION f() RETURNS int LANGUAGE SQL BEGIN ATOMIC SELECT 42; END; SELECT 1";
        assert!(QueryPlan::new(body, &crate::split_statements(body), Auto, None, None).is_err());
    }

    #[test]
    fn outside_only_when_the_command_requires_it() {
        for sql in [
            "/* x */create unique /*y*/ index ConCurrentLy x on t(a)",
            "drop index concurrently if exists foo",
            "vacuum (analyze) jobs",
            "reindex index concurrently x",
            "reindex (verbose, concurrently) table jobs",
            "REINDEX SCHEMA public",
            "CREATE DATABASE foo",
            "ALTER SYSTEM RESET ALL",
            "CLUSTER;",
            "alter table public.a detach partition b.c concurrently",
            "ALTER DATABASE \"foo\" SET TABLESPACE tmp",
            "discard all",
        ] {
            assert_eq!(plan(Smart, sql, None).route, SmartOutside, "{sql}");
        }
        for sql in [
            "select 'create index concurrently x'",
            "-- vacuum\nupdate jobs set id=3",
            "create index \"concurrently\" on t(x)",
            "CREATE INDEX concurrently_x ON jobs(id)",
            "CREATE INDEX concurrently$old ON jobs(id)",
            "CREATE INDEX concurrentlyž ON jobs(id)",
            "reindex (concurrently false) table t",
            "reindex index \"concurrently\"",
            "cluster jobs",
            "refresh materialized view concurrently x",
            "alter table t add column concurrently int",
            "alter database x set work_mem='1MB'",
            "do $$begin raise notice 'vacuum'; end$$",
        ] {
            assert_eq!(plan(Smart, sql, None).route, Standard, "{sql}");
        }
    }
}
