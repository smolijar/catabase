use serde::{Deserialize, Serialize};

use crate::CoreError;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatementRange {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StatementKind {
    SelectLike,
    TxBegin,
    TxCommit,
    TxRollback,
    Other,
}

pub fn split_statements(sql: &str) -> Vec<StatementRange> {
    let mut ranges = Vec::new();
    let mut start: Option<usize> = None;
    let mut index = 0;
    let bytes = sql.as_bytes();

    while index < bytes.len() {
        let byte = bytes[index];

        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }

        if byte == b'-' && bytes.get(index + 1) == Some(&b'-') {
            let next = find_line_end(bytes, index + 2);
            if start.is_some() {
                index = next;
            } else {
                index = next + usize::from(next < bytes.len());
            }
            continue;
        }

        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            let next = find_block_comment_end(bytes, index + 2);
            if start.is_some() {
                index = next;
            } else {
                index = next.min(bytes.len());
            }
            continue;
        }

        let statement_start = *start.get_or_insert(index);

        if let Some(end) = quoted_sql_end(sql, index) {
            index = end;
            continue;
        }

        if byte == b';' {
            push_statement(&mut ranges, sql, statement_start, index + 1);
            start = None;
        }

        index += 1;
    }

    if let Some(statement_start) = start {
        push_statement(&mut ranges, sql, statement_start, sql.len());
    }

    ranges
}

/// Editor-only boundaries for independent queries, writes, EXPLAIN, index
/// creation, permission changes and transaction commands separated by blank lines.
/// SQL execution and transaction validation still use semicolons exclusively.
/// A WITH clause stays attached to its first top-level query or write. Insert
/// sources, upserts, row locks, MERGE actions, set-operation operands, nested
/// queries, strings and comments never introduce a boundary.
pub fn split_editor_statements(sql: &str) -> Vec<StatementRange> {
    let bytes = sql.as_bytes();
    let mut ranges = Vec::new();

    for statement in split_statements(sql) {
        let kind = classify_statement(&statement.text);
        let first_word = leading_keywords(&statement.text, 1)
            .pop()
            .unwrap_or_default();
        let supports_blank_lines = matches!(
            kind,
            StatementKind::SelectLike
                | StatementKind::TxBegin
                | StatementKind::TxCommit
                | StatementKind::TxRollback
        ) || matches!(
            first_word.as_str(),
            "insert" | "update" | "delete" | "merge" | "rollback" | "explain"
        ) || (first_word == "create"
            && starts_create_index(&statement.text));
        if !supports_blank_lines {
            ranges.push(statement);
            continue;
        }
        let mut start = statement.start;
        let mut index = start;
        let mut depth = 0usize;
        let mut line_breaks = 0;
        let mut command = String::new();
        let mut insert_source_pending = false;
        let mut row_lock_pending = false;
        let mut previous_word = String::new();
        let mut set_operand_pending = false;
        let mut case_depth = 0usize;
        let mut explain_query_after = None;
        let mut explaining_create_as = false;

        while index < statement.end {
            let byte = bytes[index];
            if byte.is_ascii_whitespace() {
                line_breaks += usize::from(byte == b'\n');
                index += 1;
                continue;
            }
            if byte == b'-' && bytes.get(index + 1) == Some(&b'-') {
                index = find_line_end(bytes, index + 2);
                continue;
            }
            if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
                index = find_block_comment_end(bytes, index + 2);
                continue;
            }

            if byte.is_ascii_alphabetic() || byte == b'_' || byte >= 128 {
                let word_start = index;
                index += sql_word_len(&sql[index..statement.end]);
                if depth == 0 {
                    let word = sql[word_start..index].to_ascii_lowercase();
                    if let Some(keyword) = explain_query_after {
                        if word == keyword {
                            explain_query_after = None;
                            let query = strip_leading_comments(&sql[index..statement.end]);
                            if query.starts_with('(')
                                || query[..sql_word_len(query)].eq_ignore_ascii_case("execute")
                            {
                                command = "explain".into();
                            }
                        }
                        line_breaks = 0;
                        continue;
                    }

                    let starts_query =
                        matches!(word.as_str(), "select" | "with" | "values" | "table");
                    let starts_write =
                        matches!(word.as_str(), "insert" | "update" | "delete" | "merge");
                    let starts_transaction = matches!(
                        word.as_str(),
                        "begin" | "commit" | "end" | "rollback" | "abort"
                    ) || (word == "start"
                        && classify_statement(&sql[word_start..]) == StatementKind::TxBegin);
                    let starts_permission_change = matches!(word.as_str(), "grant" | "revoke");
                    let explain_body = if word == "explain"
                        && (word_start == start
                            || (line_breaks >= 2
                                && case_depth == 0
                                && !set_operand_pending
                                && !matches!(previous_word.as_str(), "as" | "from" | "join")))
                    {
                        body_after_explain(&sql[index..statement.end])
                    } else {
                        None
                    };
                    let starts_command = starts_query
                        || starts_write
                        || starts_transaction
                        || starts_permission_change
                        || explain_body.is_some()
                        || (word == "create"
                            && starts_create_index(&sql[word_start..statement.end]));
                    // These keywords can also continue the current statement:
                    // INSERT's source, row locks, upserts, and MERGE actions.
                    let continues_insert = starts_query && insert_source_pending;
                    let continues_lock = word == "update" && row_lock_pending;
                    let continues_upsert =
                        command == "insert" && previous_word == "do" && word == "update";
                    let continues_merge =
                        command == "merge" && previous_word == "then" && starts_write;
                    let continues_create_as = explaining_create_as
                        && word == "with"
                        && is_create_as_data_clause(&sql[index..statement.end]);
                    let continues_command = continues_insert
                        || continues_lock
                        || continues_upsert
                        || continues_merge
                        || continues_create_as
                        || set_operand_pending;
                    if starts_command
                        && !command.is_empty()
                        && !continues_command
                        && case_depth == 0
                        && line_breaks >= 2
                    {
                        let end = start + sql[start..word_start].trim_end().len();
                        push_statement(&mut ranges, sql, start, end);
                        start = word_start;
                        // Privileges can contain SELECT, INSERT, UPDATE and
                        // TABLE on separate lines. Keep the remaining permission
                        // statement intact through its explicit semicolon.
                        if starts_permission_change {
                            break;
                        }
                        command.clear();
                        insert_source_pending = false;
                        row_lock_pending = false;
                        explaining_create_as = false;
                    }
                    if command.is_empty() && starts_command && word != "with" {
                        if let Some(body) = explain_body {
                            // Scan the explained SQL with the normal query and
                            // write rules. Cursor and CTAS headers precede it.
                            index = statement.end - body.len();
                            match body[..sql_word_len(body)].to_ascii_lowercase().as_str() {
                                "create" => {
                                    explain_query_after = Some("as");
                                    explaining_create_as = true;
                                }
                                "declare" => explain_query_after = Some("for"),
                                "" | "execute" => command = "explain".into(),
                                _ => {}
                            }
                            line_breaks = 0;
                            continue;
                        }
                        command = word.clone();
                        insert_source_pending = word == "insert";
                    }
                    if continues_merge && word == "insert" {
                        insert_source_pending = true;
                    }
                    // END in a multiline CASE expression is not COMMIT's alias.
                    if word == "case" {
                        case_depth += 1;
                    } else if word == "end" {
                        case_depth = case_depth.saturating_sub(1);
                    }
                    if matches!(word.as_str(), "select" | "values" | "table") {
                        insert_source_pending = false;
                        set_operand_pending = false;
                    } else if matches!(word.as_str(), "union" | "intersect" | "except") {
                        set_operand_pending = true;
                    }
                    row_lock_pending = word == "for"
                        || (row_lock_pending && matches!(word.as_str(), "no" | "key"));
                    previous_word = word;
                }
            } else if let Some(end) = quoted_sql_end(sql, index) {
                index = end;
            } else {
                if byte == b'(' {
                    if depth == 0 {
                        set_operand_pending = false;
                    }
                    depth += 1;
                } else if byte == b')' {
                    depth = depth.saturating_sub(1);
                }
                index += 1;
            }
            line_breaks = 0;
        }
        push_statement(&mut ranges, sql, start, statement.end);
    }
    ranges
}

// EXPLAIN is also an unreserved identifier. Require a recognizable target
// after its optional modifiers before using it as a statement boundary.
fn body_after_explain(sql: &str) -> Option<&str> {
    let mut body = strip_leading_comments(sql);
    if let Some(options) = body.strip_prefix('(')
        && !starts_parenthesized_query(body)
    {
        body = after_explain_options(options)?;
    } else {
        let (word, rest) = body.split_at(sql_word_len(body));
        if word.eq_ignore_ascii_case("analyze") || word.eq_ignore_ascii_case("analyse") {
            body = strip_leading_comments(rest);
        }
        let (word, rest) = body.split_at(sql_word_len(body));
        if word.eq_ignore_ascii_case("verbose") {
            body = strip_leading_comments(rest);
        }
    }
    let word = body[..sql_word_len(body)].to_ascii_lowercase();
    (matches!(
        word.as_str(),
        "select"
            | "with"
            | "values"
            | "table"
            | "insert"
            | "update"
            | "delete"
            | "merge"
            | "execute"
            | "declare"
            | "create"
    ) || starts_parenthesized_query(body))
    .then_some(body)
}

fn starts_parenthesized_query(mut sql: &str) -> bool {
    if !sql.starts_with('(') {
        return false;
    }
    while let Some(rest) = sql.strip_prefix('(') {
        sql = strip_leading_comments(rest);
    }
    let word = sql[..sql_word_len(sql)].to_ascii_lowercase();
    matches!(word.as_str(), "select" | "with" | "values" | "table")
}

fn after_explain_options(options: &str) -> Option<&str> {
    let options = strip_leading_comments(options);
    let bytes = options.as_bytes();
    // Positional function arguments such as explain(1) are not option lists.
    let first = *bytes.first()?;
    if !(first.is_ascii_alphabetic() || matches!(first, b'_' | b'"')) {
        return None;
    }
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        index = match byte {
            b')' => return Some(strip_leading_comments(&options[index + 1..])),
            b'(' => return None,
            b'-' if bytes.get(index + 1) == Some(&b'-') => find_line_end(bytes, index + 2),
            b'/' if bytes.get(index + 1) == Some(&b'*') => find_block_comment_end(bytes, index + 2),
            _ => quoted_sql_end(options, index).unwrap_or(index + 1),
        };
    }
    None
}

fn is_create_as_data_clause(sql_after_with: &str) -> bool {
    let sql = strip_leading_comments(sql_after_with);
    let (word, rest) = sql.split_at(sql_word_len(sql));
    let data = if word.eq_ignore_ascii_case("no") {
        strip_leading_comments(rest)
    } else {
        sql
    };
    let (word, rest) = data.split_at(sql_word_len(data));
    // WITH data AS (...) or WITH data(...) AS (...) starts a separate CTE.
    let rest = strip_leading_comments(rest);
    word.eq_ignore_ascii_case("data")
        && !rest.starts_with('(')
        && !rest[..sql_word_len(rest)].eq_ignore_ascii_case("as")
}

fn sql_word_len(sql: &str) -> usize {
    sql.bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | 128..=255))
        .count()
}

fn starts_create_index(sql: &str) -> bool {
    let words = leading_keywords(sql, 3);
    matches!(words.as_slice(), [create, index, ..] if create == "create" && index == "index")
        || matches!(words.as_slice(), [create, unique, index] if create == "create" && unique == "unique" && index == "index")
}

pub fn classify_statement(sql: &str) -> StatementKind {
    let words = leading_keywords(sql, 4);
    let words = words.iter().map(String::as_str).collect::<Vec<_>>();
    if words.first() == Some(&"begin") || words.starts_with(&["start", "transaction"]) {
        StatementKind::TxBegin
    } else if matches!(words.first(), Some(&"commit" | &"end")) {
        StatementKind::TxCommit
    } else if words.starts_with(&["rollback", "to"])
        || words.starts_with(&["rollback", "work", "to"])
        || words.starts_with(&["rollback", "transaction", "to"])
    {
        // A savepoint rollback leaves the surrounding transaction active.
        StatementKind::Other
    } else if matches!(words.first(), Some(&"rollback" | &"abort")) {
        StatementKind::TxRollback
    } else if matches!(
        words.first(),
        Some(&"select" | &"with" | &"values" | &"table")
    ) {
        StatementKind::SelectLike
    } else {
        StatementKind::Other
    }
}

/// The UI tracks one explicit transaction on a checked-out connection. Refuse
/// compound transaction boundaries before running any part of a selected batch.
pub fn validate_transaction_sql(sql: &str) -> Result<(), CoreError> {
    let statements = split_statements(sql);
    for statement in &statements {
        let kind = classify_statement(&statement.text);
        if matches!(
            kind,
            StatementKind::TxBegin | StatementKind::TxCommit | StatementKind::TxRollback
        ) {
            if statements.len() > 1 {
                return Err(CoreError::message(
                    "Run BEGIN, COMMIT, and ROLLBACK separately from other statements so the transaction stays tracked.",
                ));
            }
            let words = leading_keywords(&statement.text, 6);
            if words
                .windows(2)
                .any(|pair| pair[0] == "and" && pair[1] == "chain")
            {
                return Err(CoreError::message(
                    "AND CHAIN is not supported. Finish this transaction, then run BEGIN separately.",
                ));
            }
        }
    }
    Ok(())
}

fn leading_keywords(mut sql: &str, limit: usize) -> Vec<String> {
    let mut words = Vec::new();
    for _ in 0..limit {
        sql = strip_leading_comments(sql);
        let end = sql
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if end == 0 {
            break;
        }
        words.push(sql[..end].to_ascii_lowercase());
        sql = &sql[end..];
    }
    words
}

/// The affected count describes the top-level DML command. Returned rows from
/// a batch or a SELECT reading a writing CTE may describe something else.
pub fn row_change_verb(sql: &str) -> Option<&'static str> {
    let statements = split_statements(sql);
    let [statement] = statements.as_slice() else {
        return None;
    };
    match leading_keywords(&statement.text, 1).first()?.as_str() {
        "update" => Some("updated"),
        "delete" => Some("deleted"),
        "merge" => Some("affected"),
        "insert" => Some(parsed_row_change(&statement.text).unwrap_or("affected")),
        "with" => parsed_row_change(&statement.text),
        _ => None,
    }
}

fn parsed_row_change(sql: &str) -> Option<&'static str> {
    use sqlparser::{
        ast::{OnConflict, OnConflictAction, OnInsert, SetExpr, Statement},
        dialect::PostgreSqlDialect,
        parser::Parser,
    };

    let parsed = Parser::parse_sql(&PostgreSqlDialect {}, sql).ok()?;
    let [statement] = parsed.as_slice() else {
        return None;
    };
    let command = match statement {
        Statement::Query(query) => match query.body.as_ref() {
            SetExpr::Insert(s) | SetExpr::Update(s) | SetExpr::Delete(s) | SetExpr::Merge(s) => s,
            _ => return None,
        },
        other => other,
    };
    match command {
        Statement::Update(_) => Some("updated"),
        Statement::Delete(_) => Some("deleted"),
        Statement::Merge(_) => Some("affected"),
        // An upsert can count both inserts and updates in the same statement.
        Statement::Insert(insert) => Some(match &insert.on {
            None
            | Some(OnInsert::OnConflict(OnConflict {
                action: OnConflictAction::DoNothing,
                ..
            })) => "inserted",
            _ => "affected",
        }),
        _ => None,
    }
}

/// Transaction setup must be allowed to run before the first stats snapshot.
pub fn transaction_activity_scope(sql: &str) -> (bool, bool) {
    let mut may_write = false;
    let mut sets_transaction = false;
    for statement in split_statements(sql) {
        let words = leading_keywords(&statement.text, 3);
        let mut words = words.iter().map(String::as_str);
        match words.next() {
            Some(
                "insert" | "update" | "delete" | "merge" | "copy" | "create" | "select" | "with"
                | "values" | "table" | "do" | "call" | "execute" | "explain" | "truncate"
                | "refresh",
            ) => {
                may_write = true;
            }
            Some("set") => {
                sets_transaction |= words.any(|word| {
                    matches!(
                        word,
                        "transaction"
                            | "transaction_isolation"
                            | "transaction_read_only"
                            | "transaction_deferrable"
                    )
                });
            }
            _ => {}
        }
    }
    (may_write, sets_transaction)
}

pub fn auto_limit_sql(sql: &str, offset: usize, page_size: usize) -> Option<String> {
    let (at, clause) = auto_limit_clause(sql, offset, page_size)?;
    let mut limited = sql.to_owned();
    limited.insert_str(at, &clause);
    Some(limited.trim().trim_end_matches(';').trim_end().to_owned())
}

pub(crate) fn auto_limit_clause(
    sql: &str,
    offset: usize,
    page_size: usize,
) -> Option<(usize, String)> {
    Some((
        pageable_query_end(sql)?,
        format!(" LIMIT {} OFFSET {offset}", page_size.saturating_add(1)),
    ))
}

/// Count the rows of the original query before adding Catabase's page limit.
pub fn result_count_sql(sql: &str) -> Option<String> {
    let end = pageable_query_end(sql)?;
    Some(format!(
        "SELECT pg_catalog.count(*) AS total_rows\nFROM (\n{}\n) AS result_rows",
        sql[..end].trim()
    ))
}

fn pageable_query_end(sql: &str) -> Option<usize> {
    if classify_statement(sql) != StatementKind::SelectLike {
        return None;
    }
    crate::sql_safety::auto_limit_insertion(sql)
}

fn strip_leading_comments(mut sql: &str) -> &str {
    loop {
        let trimmed = sql.trim_start();
        if let Some(rest) = trimmed.strip_prefix("--") {
            if let Some(offset) = rest.find('\n') {
                sql = &rest[offset + 1..];
                continue;
            }
            return "";
        }
        if trimmed.starts_with("/*") {
            sql = &trimmed[find_block_comment_end(trimmed.as_bytes(), 2)..];
            continue;
        }
        return trimmed;
    }
}

fn push_statement(ranges: &mut Vec<StatementRange>, sql: &str, start: usize, end: usize) {
    let text = sql[start..end].trim().to_string();
    // PostgreSQL emits no CommandComplete for empty separators. Keep ranges
    // aligned with actual statements (including when mapping streamed history).
    if !text.trim_matches(';').trim().is_empty() {
        ranges.push(StatementRange { start, end, text });
    }
}

fn find_line_end(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && bytes[index] != b'\n' {
        index += 1;
    }
    index
}

fn find_block_comment_end(bytes: &[u8], mut index: usize) -> usize {
    let mut depth = 1;
    while index + 1 < bytes.len() {
        if bytes[index] == b'/' && bytes[index + 1] == b'*' {
            depth += 1;
            index += 2;
            continue;
        }
        if bytes[index] == b'*' && bytes[index + 1] == b'/' {
            depth -= 1;
            index += 2;
            if depth == 0 {
                return index;
            }
            continue;
        }
        index += 1;
    }
    bytes.len()
}

fn quoted_sql_end(sql: &str, index: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    match bytes[index] {
        b'\'' => {
            let escape_backslash = index > 0
                && matches!(bytes[index - 1], b'e' | b'E')
                && (index == 1
                    || !(bytes[index - 2].is_ascii_alphanumeric() || bytes[index - 2] == b'_'));
            Some(find_single_quote_end(bytes, index + 1, escape_backslash))
        }
        b'"' => Some(find_double_quote_end(bytes, index + 1)),
        b'$' => {
            let tag = dollar_tag_at(sql, index)?;
            let content = index + tag.len();
            Some(
                sql[content..]
                    .find(&tag)
                    .map_or(bytes.len(), |offset| content + offset + tag.len()),
            )
        }
        _ => None,
    }
}

fn find_single_quote_end(bytes: &[u8], mut index: usize, escape_backslash: bool) -> usize {
    while index < bytes.len() {
        if escape_backslash && bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        if bytes[index] == b'\'' {
            if bytes.get(index + 1) == Some(&b'\'') {
                index += 2;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    bytes.len()
}

fn find_double_quote_end(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() {
        if bytes[index] == b'"' {
            if bytes.get(index + 1) == Some(&b'"') {
                index += 2;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    bytes.len()
}

fn dollar_tag_at(sql: &str, index: usize) -> Option<String> {
    let bytes = sql.as_bytes();
    if bytes.get(index) != Some(&b'$') {
        return None;
    }

    let mut end = index + 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }

    if bytes.get(end) == Some(&b'$') {
        Some(sql[index..=end].to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_counts_describe_only_the_outer_statement() {
        for (sql, verb) in [
            (
                "-- comment\nUPDATE cats SET age = 1 RETURNING *",
                Some("updated"),
            ),
            ("DELETE FROM cats WHERE false", Some("deleted")),
            ("INSERT INTO cats VALUES (1)", Some("inserted")),
            (
                "INSERT INTO cats VALUES (1) ON CONFLICT DO NOTHING",
                Some("inserted"),
            ),
            (
                "INSERT INTO cats VALUES (1) ON CONFLICT (id) DO UPDATE SET age = 1",
                Some("affected"),
            ),
            (
                "WITH c AS (SELECT 1) UPDATE cats SET age = 2",
                Some("updated"),
            ),
            (
                "WITH c AS (DELETE FROM cats RETURNING *) SELECT * FROM c",
                None,
            ),
            ("DELETE FROM cats; SELECT 1", None),
        ] {
            assert_eq!(row_change_verb(sql), verb, "{sql}");
        }
    }

    #[test]
    fn empty_separators_are_not_statements() {
        let statements =
            split_statements("; ; -- comment\n SELECT ';';; /* comment */ SELECT 2; ;");
        assert_eq!(
            statements
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>(),
            vec!["SELECT ';';", "SELECT 2;"]
        );
        assert!(validate_transaction_sql("BEGIN;;").is_ok());
    }

    #[test]
    fn splits_semicolons_outside_strings_and_comments() {
        let ranges = split_statements(
            "select ';' as semi; -- ; ignored\nselect $$;$$ as dollar; /* ; */ select 3",
        );

        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0].text, "select ';' as semi;");
        assert_eq!(ranges[1].text, "select $$;$$ as dollar;");
        assert_eq!(ranges[2].text, "select 3");
    }

    #[test]
    fn editor_splits_independent_select_after_ledger_cte() {
        let sql = r#"with foo as (
    select x.notes, x."chargeCode", x.description, x."chargeAmountCents" / 100 as charge_amount, "transType" as trans_type, "transDate" as date, tenant_id
from
	pms.property_residents_ledger,
	jsonb_to_recordset(transactions) as x(
		notes text,
		"chargeCode" text,
		description text,
		"transType" text,
		"transDate" date,
		"chargeAmountCents" numeric
	)
)

select * from foo


select 1"#;
        let ranges = split_editor_statements(sql);
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].text, sql[..sql.find("\n\n\nselect 1").unwrap()]);
        assert_eq!(ranges[1].text, "select 1");
        assert_eq!(ranges[1].start, sql.rfind("select 1").unwrap());
        assert_eq!(ranges[1].end, sql.len());
        assert!(ranges[0].end < ranges[1].start);
        // Editor conveniences must not change batch execution/transaction parsing.
        assert_eq!(split_statements(sql).len(), 1);
    }

    #[test]
    fn editor_splits_begin_between_ledger_cte_and_query() {
        let sql = r#"with foo as (
    select x.notes, x."chargeCode", x.description, x."chargeAmountCents" / 100 as charge_amount, "transType" as trans_type, "transDate" as date, tenant_id
from
	pms.property_residents_ledger,
	jsonb_to_recordset(transactions) as x(
		notes text,
		"chargeCode" text,
		description text,
		"transType" text,
		"transDate" date,
		"chargeAmountCents" numeric
	)
)

select * from foo
order by "chargeCode"


begin


SELECT name FROM LANDLORDS"#;
        let ranges = split_editor_statements(sql);
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0].text, sql[..sql.find("\n\n\nbegin").unwrap()]);
        assert_eq!(ranges[1].text, "begin");
        assert_eq!(ranges[1].start, sql.find("begin").unwrap());
        assert_eq!(ranges[1].end, ranges[1].start + "begin".len());
        assert_eq!(ranges[2].text, "SELECT name FROM LANDLORDS");
        assert_eq!(classify_statement(&ranges[1].text), StatementKind::TxBegin);
        assert!(validate_transaction_sql(&ranges[1].text).is_ok());
        // An explicit selection remains one unmodified batch, not editor blocks.
        assert_eq!(split_statements(sql).len(), 1);
    }

    #[test]
    fn editor_splits_transaction_commands_before_and_after_queries() {
        for command in [
            "BEGIN",
            "begin transaction isolation level serializable",
            "START /* explanation */ TRANSACTION READ ONLY",
            "COMMIT",
            "END",
            "ROLLBACK",
            "ABORT",
            "ROLLBACK TO SAVEPOINT checkpoint",
        ] {
            let sql = format!("SELECT 1\r\n \r\n{command}\r\n\r\nSELECT 2");
            let ranges = split_editor_statements(&sql);
            assert_eq!(ranges.len(), 3, "{command}");
            assert_eq!(ranges[0].text, "SELECT 1");
            assert_eq!(ranges[1].text, command);
            assert_eq!(ranges[2].text, "SELECT 2");
        }
        let ranges =
            split_editor_statements("BEGIN\n\nSELECT 1\n\nCOMMIT\n\nBEGIN\n\nSELECT 2\n\nROLLBACK");
        assert_eq!(
            ranges
                .iter()
                .map(|range| range.text.as_str())
                .collect::<Vec<_>>(),
            [
                "BEGIN", "SELECT 1", "COMMIT", "BEGIN", "SELECT 2", "ROLLBACK"
            ]
        );
    }

    #[test]
    fn editor_separates_select_from_reviewed_update_and_rollback() {
        let select = "select * from landlords where id like '%qc%'";
        let update = r#"UPDATE "public"."landlords" AS target SET "allow_after_cutoff_sign_up" = new_values."allow_after_cutoff_sign_up" FROM jsonb_populate_record(NULL::"public"."landlords", E'{"allow_after_cutoff_sign_up":true}'::jsonb) AS new_values WHERE target."id" = 'qc';"#;
        let sql = format!("BEGIN\n\n{select}\n\n\n{update}\n\nROLLBACK");
        let ranges = split_editor_statements(&sql);
        assert_eq!(
            ranges
                .iter()
                .map(|range| range.text.as_str())
                .collect::<Vec<_>>(),
            ["BEGIN", select, update, "ROLLBACK"]
        );
        // Monaco's caret at the end of the SELECT must resolve to this range,
        // never to a combined SELECT + UPDATE, with or without a final semicolon.
        let cursor = sql.find(select).unwrap() + select.len();
        assert_eq!(ranges[1].end, cursor);
        assert!(ranges[2].start > cursor);
        let without_semicolon = sql.replace(';', "");
        assert_eq!(split_editor_statements(&without_semicolon).len(), 4);
        // Explicit selection/batch execution does not gain implicit semicolons.
        assert_eq!(split_statements(&without_semicolon).len(), 1);
    }

    #[test]
    fn editor_splits_independent_commands_on_blank_lines() {
        let commands = [
            "SELECT 'č🐈' AS label",
            "UPDATE cats SET name = 'Milo' RETURNING *",
            "INSERT INTO cats (name) VALUES ('Milo')",
            "DELETE FROM cats WHERE name = 'Milo'",
            "MERGE INTO cats USING kittens ON cats.id = kittens.id WHEN MATCHED THEN UPDATE SET name = kittens.name",
            "CREATE INDEX cats_name_idx ON cats (name)",
            "create unique index CONCURRENTLY if not exists idx_items_access_token on items (access_token)",
            "ROLLBACK TO SAVEPOINT checkpoint",
            "EXPLAIN SELECT 1",
            "EXPLAIN (ANALYZE, FORMAT JSON)\r\n\r\nINSERT INTO cats\r\n\r\nSELECT * FROM kittens",
        ];
        for first in commands {
            for second in commands {
                let sql = format!("{first}\r\n \t\r\n{second}\r\n\r\nROLLBACK");
                let ranges = split_editor_statements(&sql);
                assert_eq!(
                    ranges
                        .iter()
                        .map(|range| range.text.as_str())
                        .collect::<Vec<_>>(),
                    [first, second, "ROLLBACK"],
                    "{sql}"
                );
                for range in ranges {
                    assert_eq!(&sql[range.start..range.end], range.text);
                }
            }
        }
    }

    #[test]
    fn editor_preserves_multiline_write_sources_locks_upserts_and_merge_actions() {
        for query in [
            "SELECT * FROM cats\n\nFOR\n\nUPDATE",
            "SELECT * FROM cats FOR NO KEY\n\nUPDATE OF cats SKIP LOCKED",
            "WITH c AS (SELECT 1)\n\nUPDATE cats SET id = c.id FROM c RETURNING *",
            "WITH c AS (DELETE FROM cats RETURNING *)\n\nINSERT INTO kittens\n\nSELECT * FROM c",
            "WITH c AS (SELECT 1)\n\nDELETE FROM cats USING c WHERE cats.id = c.id",
            "INSERT INTO cats\n\nSELECT * FROM kittens\n\nUNION ALL\n\nSELECT * FROM old_cats",
            "INSERT INTO cats\n\nWITH c AS (SELECT * FROM kittens)\n\nSELECT * FROM c",
            "INSERT INTO cats\n\nTABLE kittens",
            "INSERT INTO cats\n\nVALUES (1, 'Milo')\n\nON CONFLICT (id) DO\n\nUPDATE SET name = excluded.name RETURNING *",
            "INSERT INTO cats DEFAULT\n\nVALUES",
            "UPDATE cats SET name = CASE WHEN id = 1 THEN 'Milo'\n\nEND RETURNING *",
            "MERGE INTO cats USING kittens ON cats.id = kittens.id WHEN MATCHED THEN\n\nUPDATE SET name = kittens.name WHEN NOT MATCHED THEN\n\nINSERT (id, name)\n\nVALUES (kittens.id, kittens.name)",
            "MERGE INTO cats USING kittens ON cats.id = kittens.id WHEN MATCHED THEN\n\nDELETE",
            "UPDATE cats SET name = E'Milo\\'s\n\nUPDATE cats'",
            "UPDATE cats SET name = $tag$Milo\n\nDELETE FROM cats$tag$",
            "UPDATE cats SET name = 'Milo' /* outer\n\nUPDATE /* nested */ cats */ RETURNING *",
            "CREATE /* optional comment */ UNIQUE\n\nINDEX CONCURRENTLY cats_name_idx\n\nON cats (name)\n\nWHERE CASE WHEN id = 1 THEN true\n\nEND",
        ] {
            let sql = format!("{query}\n\nUPDATE cats SET name = 'next'\n\nSELECT 2");
            let ranges = split_editor_statements(&sql);
            assert_eq!(
                ranges
                    .iter()
                    .map(|range| range.text.as_str())
                    .collect::<Vec<_>>(),
                [query, "UPDATE cats SET name = 'next'", "SELECT 2"],
                "{sql}"
            );
        }
    }

    #[test]
    fn editor_keeps_ctes_query_clauses_and_case_end_together() {
        let query = "WITH foo AS (SELECT 1 AS n)\n\nSELECT CASE WHEN n = 1 THEN CASE WHEN true THEN 2\n\nEND\n\nEND AS value\n\nFROM foo\n\nORDER BY value";
        let next = "WITH bar AS (SELECT 3)\n\nSELECT * FROM bar";
        let sql = format!("{query}\n\nBEGIN\n\n{next}\n\nVALUES (4)\n\nTABLE example");
        let ranges = split_editor_statements(&sql);
        assert_eq!(
            ranges
                .iter()
                .map(|range| range.text.as_str())
                .collect::<Vec<_>>(),
            [query, "BEGIN", next, "VALUES (4)", "TABLE example"]
        );
    }

    #[test]
    fn editor_keeps_nested_queries_and_cte_body_together() {
        let query = "WITH foo AS (\nSELECT 1\n\nUNION ALL\n\nSELECT 2\n), bar AS (SELECT 3)\n\nSELECT * FROM (\n\nSELECT * FROM foo\n) AS nested";
        let sql = format!("{query}\n\nSELECT 4");
        let ranges = split_editor_statements(&sql);
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].text, query);
        assert_eq!(ranges[1].text, "SELECT 4");
    }

    #[test]
    fn editor_keeps_set_operation_operands_together() {
        for operator in ["UNION", "UNION ALL", "INTERSECT", "EXCEPT"] {
            for operand in ["SELECT 2", "(SELECT 2)"] {
                let query = format!("SELECT 1\n\n{operator}\n\n{operand}");
                let ranges = split_editor_statements(&format!("{query}\n\nSELECT 3"));
                assert_eq!(ranges.len(), 2, "{query}");
                assert_eq!(ranges[0].text, query);
                assert_eq!(ranges[1].text, "SELECT 3");
            }
        }
    }

    #[test]
    fn editor_ignores_blank_lines_in_quoted_content_and_comments() {
        for query in [
            "SELECT 'a\n\nselect 99' AS literal",
            "SELECT 'a\n\nBEGIN\n\nEND' AS literal",
            "SELECT E'escaped\\'\n\nselect 99' AS literal",
            "SELECT 1 AS \"a\n\nselect 99\"",
            "SELECT $tag$a\n\nselect 99$tag$ AS literal",
            "SELECT $tag$a\n\nBEGIN\n\nROLLBACK$tag$ AS literal",
            "SELECT 1 /* outer\n\nselect /* nested */ 99 */ AS value",
            "SELECT 1 /* outer\n\nBEGIN /* nested */ COMMIT */ AS value",
            "SELECT 1 -- select 99\nAS value",
            "SELECT 1 AS čselect",
        ] {
            let ranges = split_editor_statements(&format!("{query}\n\nSELECT 2"));
            assert_eq!(ranges.len(), 2, "{query}");
            assert_eq!(ranges[0].text, query);
            assert_eq!(ranges[1].text, "SELECT 2");
        }
    }

    #[test]
    fn editor_respects_semicolons_and_requires_a_blank_line() {
        assert_eq!(split_editor_statements("select 1\nselect 2").len(), 1);
        assert_eq!(split_editor_statements("select 1\nbegin").len(), 1);
        let sql = "select 1;select 2\r\n \r\nselect 3; -- end";
        let ranges = split_editor_statements(sql);
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0].text, "select 1;");
        assert_eq!(ranges[1].text, "select 2");
        assert_eq!(ranges[2].text, "select 3;");
        assert_eq!(ranges[1].start, sql.find("select 2").unwrap());
    }

    #[test]
    fn editor_separates_permission_changes_and_preserves_privilege_lists() {
        for permission in [
            "GRANT USAGE ON SCHEMA audit TO datastream;",
            "REVOKE USAGE ON SCHEMA audit FROM datastream;",
            "grant\n\nselect,\n\ninsert,\n\nupdate\n\non\n\ntable audit.log_partitioned\n\nto datastream\n\nwith grant option;",
            "revoke grant option for\n\nselect,\n\nupdate\n\non table audit.log_partitioned\n\nfrom datastream;",
            "GRANT ALL PRIVILEGES ON ALL TABLES IN SCHEMA audit TO datastream;",
            "GRANT reader TO datastream WITH ADMIN OPTION;",
        ] {
            let sql = format!("SELECT 'č🐈'\r\n \t\r\n{permission}\n\nSELECT 2");
            let ranges = split_editor_statements(&sql);
            assert_eq!(
                ranges
                    .iter()
                    .map(|range| range.text.as_str())
                    .collect::<Vec<_>>(),
                ["SELECT 'č🐈'", permission, "SELECT 2"],
                "{sql}"
            );
            for range in ranges {
                assert_eq!(&sql[range.start..range.end], range.text);
            }
            // Batch execution continues to require explicit SQL delimiters.
            assert_eq!(split_statements(&sql).len(), 2);
        }
    }

    #[test]
    fn editor_does_not_split_selects_belonging_to_other_commands() {
        for sql in [
            "CREATE TABLE example AS\n\nSELECT 1",
            "EXPLAIN SELECT 1\n\nUNION ALL SELECT 2",
            "INSERT INTO example\n\nSELECT 1",
        ] {
            assert_eq!(split_editor_statements(sql), split_statements(sql), "{sql}");
        }
    }

    #[test]
    fn editor_keeps_explain_attached_to_its_target() {
        for explain in [
            "EXPLAIN\n\nSELECT 1\n\nUNION ALL\n\nSELECT 2",
            "explain analyse /* note */ verbose\n\nTABLE cats",
            "EXPLAIN (COSTS OFF /* ) */, FORMAT 'JSON')\n\nWITH a AS (SELECT 1)\n\nSELECT * FROM a",
            "EXPLAIN (FORMAT JSON)\n\n(SELECT 1)",
            "EXPLAIN (SELECT 1)",
            "EXPLAIN EXECUTE saved(1)",
            "EXPLAIN DECLARE c CURSOR FOR\n\nSELECT 1",
            "EXPLAIN CREATE\n\nTABLE t AS\n\nSELECT 1\n\nWITH NO DATA",
            "EXPLAIN CREATE MATERIALIZED VIEW v AS\n\n(SELECT 1)\n\nWITH DATA",
        ] {
            for sql in [
                format!("{explain}\n\nSELECT 3;"),
                format!("SELECT 0\n\n{explain}\n\nSELECT 3;"),
            ] {
                let ranges = split_editor_statements(&sql);
                let index = usize::from(sql.starts_with("SELECT 0"));
                assert_eq!(ranges.len(), index + 2, "{sql}");
                assert_eq!(ranges[index].text, explain, "{sql}");
                assert_eq!(ranges[index + 1].text, "SELECT 3;", "{sql}");
                assert_eq!(split_statements(&sql).len(), 1, "{sql}");
            }
        }

        let explain = "EXPLAIN CREATE TABLE t AS SELECT 1";
        let cte = "WITH data(n) AS (VALUES(2))\n\nSELECT * FROM data";
        let ranges = split_editor_statements(&format!("{explain}\n\n{cte}"));
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].text, explain);
        assert_eq!(ranges[1].text, cte);
    }

    #[test]
    fn editor_does_not_treat_explain_identifiers_as_commands() {
        for query in [
            "SELECT\n\nexplain FROM cats",
            "SELECT 1 AS\n\nexplain",
            "SELECT * FROM\n\nexplain",
            "SELECT\n\nexplain(1)",
            "SELECT\n\nexplain(costs) FROM cats",
        ] {
            let sql = format!("{query}\n\nSELECT 2;");
            let ranges = split_editor_statements(&sql);
            assert_eq!(ranges.len(), 2, "{sql}");
            assert_eq!(ranges[0].text, query, "{sql}");
            assert_eq!(ranges[1].text, "SELECT 2;", "{sql}");
        }
    }

    #[test]
    fn classifies_transactions_and_selects() {
        assert_eq!(classify_statement("begin"), StatementKind::TxBegin);
        assert_eq!(classify_statement("commit"), StatementKind::TxCommit);
        assert_eq!(classify_statement("rollback"), StatementKind::TxRollback);
        assert_eq!(
            classify_statement("with x as (select 1) select * from x"),
            StatementKind::SelectLike
        );
    }

    #[test]
    fn appends_auto_limit_when_safe() {
        assert_eq!(
            auto_limit_sql("select * from cats;", 200, 100).unwrap(),
            "select * from cats LIMIT 101 OFFSET 200"
        );
        assert!(auto_limit_sql("select * from cats limit 10", 0, 100).is_none());
    }

    #[test]
    fn auto_limit_targets_the_outer_query_and_precedes_trailing_comments() {
        let query = "SELECT n\nFROM (SELECT 1 AS n LIMIT 1) AS q -- žába";
        assert_eq!(
            auto_limit_sql(query, 0, 200).as_deref(),
            Some("SELECT n\nFROM (SELECT 1 AS n LIMIT 1) AS q LIMIT 201 OFFSET 0 -- žába")
        );
        assert_eq!(
            auto_limit_sql("SELECT 'limit and fetch 🙂';", 0, 200).as_deref(),
            Some("SELECT 'limit and fetch 🙂' LIMIT 201 OFFSET 0")
        );
        for sql in [
            "SELECT 1 LIMIT ALL",
            "SELECT 1 FETCH FIRST 2 ROWS ONLY",
            "SELECT 1 OFFSET 2",
            "SELECT 1; SELECT 2",
        ] {
            assert!(auto_limit_sql(sql, 0, 200).is_none(), "{sql}");
        }
    }

    #[test]
    fn count_uses_only_the_original_statement_and_preserves_its_contents() {
        let query = "WITH sample AS (SELECT 'žaba;🐈' AS name LIMIT 1) SELECT * FROM sample";
        for suffix in [
            "",
            ";",
            "; -- trailing comment",
            " -- trailing comment; SELECT 99",
        ] {
            let count = result_count_sql(&format!("{query}{suffix}")).unwrap();
            assert_eq!(
                count,
                format!(
                    "SELECT pg_catalog.count(*) AS total_rows\nFROM (\n{query}\n) AS result_rows"
                )
            );
            assert!(!crate::requires_transaction(&count));
        }
        for sql in [
            "SELECT 1; SELECT 2",
            "SELECT * FROM accounts LIMIT 10",
            "SELECT * FROM accounts FOR UPDATE",
            "WITH changed AS (DELETE FROM accounts RETURNING *) SELECT * FROM changed",
        ] {
            assert!(result_count_sql(sql).is_none(), "{sql}");
        }
    }

    #[test]
    fn savepoint_rollback_does_not_end_transaction() {
        for sql in [
            "ROLLBACK TO SAVEPOINT checkpoint",
            "rollback work to checkpoint",
            "rollback transaction /* nested /* comment */ ok */ to checkpoint",
        ] {
            assert_eq!(classify_statement(sql), StatementKind::Other);
            assert!(validate_transaction_sql(sql).is_ok());
        }
        assert_eq!(
            classify_statement("ROLLBACK WORK"),
            StatementKind::TxRollback
        );
        assert_eq!(
            classify_statement("START\n/* explanation */ TRANSACTION"),
            StatementKind::TxBegin
        );
    }

    #[test]
    fn rejects_untracked_transaction_boundaries_before_running_batches() {
        for sql in [
            "BEGIN; SELECT 1 / 0;",
            "SELECT 1; BEGIN;",
            "COMMIT; BEGIN;",
            "COMMIT AND CHAIN",
            "ROLLBACK WORK AND /* comment */ CHAIN",
        ] {
            assert!(validate_transaction_sql(sql).is_err(), "{sql}");
        }
        assert!(validate_transaction_sql("COMMIT AND NO CHAIN").is_ok());
        assert!(validate_transaction_sql("select 1; select 2;").is_ok());
        assert!(validate_transaction_sql("SAVEPOINT a; ROLLBACK TO a;").is_ok());
    }

    #[test]
    fn transaction_validation_ignores_boundaries_in_quoted_content() {
        for sql in [
            r#"SELECT 'x; COMMIT' AS "alias; BEGIN";"#,
            "SELECT E'quoted\\'; COMMIT'",
            "SELECT $$begin; commit$$",
            "/* outer /* nested */ BEGIN */ SELECT 1",
        ] {
            assert_eq!(split_statements(sql).len(), 1, "{sql}");
            assert!(validate_transaction_sql(sql).is_ok(), "{sql}");
        }
        assert_eq!(classify_statement("beginning"), StatementKind::Other);
    }
}
