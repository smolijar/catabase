# Using Catabase

Catabase is a desktop PostgreSQL workspace for writing SQL, inspecting results, reviewing grid changes and revisiting query history. For downloads and source builds, start with the [README](../README.md).

## Crash reports

After a native crash, Catabase checks recent macOS crash reports on the next launch and offers a report to review. **Settings → Diagnostics → Report a problem** reopens the latest report or prepares a manual report on any platform. Dismissing a crash report prevents repeated prompts for that crash.

Automatic prompts require a crash report matching the preceding tracked app session. Normal quits and update restarts are recorded as expected exits. The first launch with session tracking establishes a baseline; existing crash logs remain available in Settings without triggering a startup warning.

You can open a manual report while a query runs. Its SQL option uses the latest/running query in the current session and labels that context separately from SQL recovered after a crash.

**Open GitHub draft** opens a prefilled issue in your browser. Review it and submit it on GitHub; the app never posts automatically and needs no GitHub token. **Copy report** is available without GitHub. Reports too long for a URL are copied for you to paste into the issue.

Technical diagnostics include app/OS versions, exception type and stack samples. They exclude raw logs, personal paths, device identifiers, credentials, results and clipboard contents. **Include latest/running SQL** is off for every new report. Enabling it adds a separate SQL preview; SQL can contain sensitive values. Local query context is bounded, private to your user account and kept across restart to identify the statement active during a crash, including reviewed updates and transaction statements.

## Connections

The app starts disconnected. Saved tabs remember their connection association, but reopening the app does not connect, reflect the schema or run a healthcheck until you choose a connection. Failed connection checks disconnect the session. Transport/authentication failures during queries do the same; SQL errors keep the connection available. Running operations and open transactions defer disconnection. Automatically disconnecting preserves results and staged edits for review.

Pressing **Run** while disconnected offers the tab's saved connection, or the last explicitly used connection if the tab has none. Review its color, environment label, database, host, username and SQL, then choose **Connect & run**. You can choose a different target or cancel without connecting or executing anything. Connected tabs run normally without this confirmation.

**Settings → Connection switching** defaults to **Focused tab**. Choose **All unlocked tabs** to apply future connection selections across the workspace. Changing the preference does not reassign existing tabs. A switch asks before discarding staged edits in any affected tab.

Tabs use their assigned connection's color, including while disconnected. Right-click a tab and choose **Lock connection** to pin that assignment. A padlock explains the lock, and connection selection is disabled while the locked tab is focused. Other tabs' global switches skip it. Unlock from the same menu. Locks survive restart, duplication and archiving; a disconnected locked tab can reconnect only to its assigned connection. New tabs in global mode use the last global selection, including when a locked exception is focused.

Add a connection in the Connections sidebar. Click its row or press Enter to use it and immediately test it. Double-click opens its settings; F2 edits without activating it. Right-click, Option/Alt-click or Shift+F10 opens connection actions. Connections can be duplicated from this menu or by copying and pasting a focused connection row. The copy inherits the saved connection settings, color, and environment label.

Drag connection rows to reorder them, or press `Alt+Shift+Up/Down` on a focused row. The sidebar and connection switcher remember the order. New connections appear at the end, and duplicates appear directly below their source.

The connection name in the toolbar and status bar shares the same health status. Click either to test again; the toolbar arrow opens the searchable connection switcher. Checks show success, an error, or a stale state after one minute. While a query is running or cancelling, they show that activity and do not start another test. A failed test disconnects the session while keeping the saved tab association available for review.

The active tab's connection is checked automatically when the app gains focus or remains in the foreground and its last check is stale. Background windows do not start checks. Queries, transactions, schema loading, connection dialogs and cell editing defer these checks until the workspace is idle. Running a query refreshes the health timestamp without an extra test.

Connection settings have three tabs:

| Tab | Controls |
| --- | --- |
| Connection | Name, host, port, database, username, password, SSL and connection URL. |
| Appearance | Connection accent and environment label, with an immediate preview for the selected connection. Closing without saving restores the previous appearance. |
| Options | Connection/pool-wait timeout, PostgreSQL statement and lock timeouts, and read-only defaults. |

Editing a valid connection URL updates its address and SSL fields as you type. The URL masks the password; edit credentials in the Password field. Pasted URL passwords are ignored. An incomplete URL blocks Save and Test until corrected or replaced by changes to the individual fields.

Connection/pool-wait timeout accepts 1–300 seconds. Statement and lock timeouts accept 0–86400 seconds; zero preserves the server defaults. Read-only defaults make PostgreSQL reject writes and disable cell editing, but explicit SQL can override those defaults. Use database-role permissions to enforce access restrictions. Connection colors and environment labels are visual preferences, not permission indicators.

Saving connection details or options resets affected sessions/results, asks before discarding staged edits, and refuses an open transaction. Appearance-only saves preserve results and sessions. The status-bar pool item opens workspace settings for the maximum connection count.

**Disconnect** closes the workspace pool without deleting the saved connection or SQL drafts. Existing results remain available read-only. Commit or roll back an open transaction first; staged edits require confirmation before being discarded.

## Write and run SQL

**Run** (`Cmd/Ctrl+Enter`) executes the selection. With no selection, it executes the statement under the cursor. Besides semicolons, the editor recognizes independent queries, writes, `EXPLAIN`, `CREATE INDEX` and transaction commands separated by blank lines. CTEs and `EXPLAIN` stay attached to the statements they precede. Nested queries, insert sources, upserts, row locks, MERGE actions and set-operation operands also stay together. Use semicolons for other boundaries. Explicit selections are sent as selected.

Blank lines also separate a query from a following `GRANT` or `REVOKE`. Permission statements stay together through their semicolon, including multiline privilege lists.

The editor includes Find/Replace, PostgreSQL formatting and font-size shortcuts. Find overlays the editor rather than pushing SQL down. Formatting operates on the selection or the full editable draft as one undoable change; unsupported syntax leaves the draft intact.

### Schema-aware completion

Expand a table in **Schema** to see its column badges. **PK** and **FK** mark primary and foreign keys. **UQ** marks columns in unique constraints or unique index keys. `UQ*` marks uniqueness limited to the rows matching a partial index's `WHERE` clause. **CHECK** marks check constraints. **IDX** marks index keys and included columns, with the column's role in the tooltip.

Open **Foreign keys** for referenced tables and column pairs, including composite keys. **Constraints** shows check and unique definitions. Expand an entry under **Indexes** to read its PostgreSQL definition. Schema search also matches constraint and index names.

When disconnected, **Schema** can show the last saved schema for the focused tab's connection, or the last used connection if the tab has none. The preview shows when the schema was cached. A successful schema load saves the preview locally for future sessions.

Completion uses reflected table names, columns, keys and relationships:

- `FROM` and `JOIN` search the full reflected schema.
- After an alias such as `p.`, only that source table's columns are offered.
- Expressions in `SELECT`, `WHERE`, `ON`, `GROUP BY` and `ORDER BY` use available tables/aliases and columns. Ambiguous names are qualified.
- After `JOIN table alias`, a space or newline offers complete `ON` clauses from declared foreign keys, including composite keys and either relationship direction.

Relationships are not inferred from similarly named columns. Derived tables and ambiguous references do not receive guessed join predicates. Refresh the schema when you need to see recent database changes.

### Transactions and cancellation

Choose **Commit mode** in the status bar or in Settings. Catabase saves your choice.

- **Auto-commit** runs the selected statements one at a time, in order, on the same connection. Outside an open transaction, each successful statement commits immediately. The first error stops the batch. **Earlier changes stay committed**, even if a later statement has a syntax error.
- **Manual commit** opens a transaction on the first statement, including reads. Use **Commit** or **Rollback** to finish it. If a command requires a separate run, **Switch to Auto-commit** changes the workspace setting. Click **Run** again to execute the SQL.
- **Smart commit** is the default. Read-only queries run normally. Writes, including writes inside CTEs, open a transaction. Row locks, unknown functions and SQL that Catabase cannot classify as read-only also open a transaction. For commands that must run outside a transaction, such as `CREATE INDEX CONCURRENTLY` or `VACUUM`, Catabase offers to run each command separately. If the selection also contains ordinary statements, split it into separate runs.

Changing modes leaves the current transaction open. Commit or roll it back yourself before running commands that require a separate transaction. Run explicit transaction commands individually. To keep several writes together, run `BEGIN`, run the writes, then choose **Commit** or **Rollback**.

Review the target connection and SQL before an Auto-commit batch or a Smart commit exception runs. **Don’t show this again** skips that warning for the selected connection and mode. Restore either warning in **Settings → Run confirmations**. Editing the connection details resets both warnings.

After a batch runs separately, **Summary** lists the outcome of each statement. If a statement fails, review the committed changes and the remaining SQL before retrying. Check the database first if a connection loss left the outcome unconfirmed. Each attempted statement also has its own result tab.

You can also run `BEGIN`, `COMMIT`/`END` and `ROLLBACK` in the editor. The transaction banner shows elapsed time and offers **Commit** and **Rollback**. Results show whether writes have committed or are pending. History records statements as they finish, including transaction commands and reviewed edits. Entries from the same transaction can be expanded as a group. Groups opened by Smart commit use that label.

If the first statement after `BEGIN` aborts the transaction, Catabase always runs `ROLLBACK` so you can run your next query immediately. This applies whether you or Catabase opened the transaction. Each statement in a batch counts separately.

**Settings → Commit mode → Automatically roll back failed transactions** extends this behavior to later failures. It is off by default. Enabling it discards all uncommitted changes in the failed transaction, including earlier successful writes. The original error stays visible and History records the rollback. If a cell edit recovers through a savepoint, the transaction stays open.

The banner totals row inserts, updates and deletes reported by PostgreSQL and counts the tables involved. Totals refresh after each completed write and include changes made by database triggers and operations undone by a savepoint rollback.

Cancel sends PostgreSQL's cancellation signal. An unresponsive connection is closed rather than returned to the pool. If the app cannot confirm cancellation, it reports an unknown write/commit outcome; check the database before retrying that operation.

## Results and cell editing

Results show their connection, execution time and executed SQL. The grid supports column resizing, cell/range selection, copying and sorting of loaded rows. Scrolling to the end requests the next batch when auto-limited results have more rows. Paging re-runs the original query in a read-only transaction and remains tied to its original connection and SQL.

**Settings → Result limits** lets you turn auto-limit off or set the number of rows to load per statement. The default is 200 rows for eligible read queries, including each eligible statement in a multi-statement batch. Run a batch statement on its own to load or export additional pages. Explain uses the SQL as written, including any explicit limits.

Column headers show compact type information and primary/foreign-key indicators, with details in tooltips. The cell inspector distinguishes SQL NULL, empty text, JSON, arrays and scalar values. PostgreSQL array values use array literals so dimensions, lower bounds and NULL elements can be preserved.

Single statements and batches run one statement at a time retain column types and PostgreSQL enum labels. For statements sent together in one request, PostgreSQL returns values as text and the driver exposes only column names. The grid omits those type badges and the inspector shows **Type unavailable**.

**Copy** copies the selected cells, or all loaded rows when nothing is selected. Its menu shows the current scope and offers TSV and JSON. If more rows are available, the confirmation also links to **Copy query results…**.

**Copy query results…** opens the export dialog with **Clipboard** selected. If more rows are available, review the batch size and row limit before confirming. Catabase then re-runs the original SQL in read-only pages. If the entire result is already loaded, this action copies all rows from memory even when cells are selected. Commit or roll back an open transaction before requesting additional pages.

For CSV, open **Export to file…** or **Copy query results…** and choose **CSV**. In the export dialog you can switch between **File** and **Clipboard** and choose the rows to export.

### Review grid changes before applying

Choose **Rows** above the grid or right-click a cell. On the keyboard, use **Shift+F10**. These actions stage changes in the result tab.

- **Add row** creates a draft even when the query returned zero rows. Fill in cells marked **Required**. Leave **DEFAULT** in place to let PostgreSQL supply the value.
- **Clone row** copies a row using `INSERT … SELECT`. It includes source columns omitted from the query and carries over staged edits to copied cells. You can change the copy before applying it. PostgreSQL supplies generated and identity values for both new and cloned rows. A single-column primary key uses its database default if available. Otherwise, enter a new key. Check any other unique columns before applying.
- **Delete row** marks the row for deletion and replaces any pending edits to that row. **Undo deletion** restores those edits. Use **Discard new row** to remove an individual draft.

Add and Clone require direct columns from a single table and matching schema metadata. Select all required columns you need to supply. Updates, clones and deletes need a complete primary or usable unique key in the result. Run a statement on its own to edit rows from a batch result.

Double-click a cell or press Enter to open its details. Drag the divider to resize the sidebar. The width is saved. Expressions, generated and identity columns, unsupported types and read-only results cannot be edited. Enum edits preserve the label exactly and PostgreSQL validates it on Apply.

Paste text into a selected cell with `Cmd/Ctrl+V` to stage the change. **Set NULL** stages SQL NULL for nullable columns. **Set DEFAULT** uses the database default. **Reset** returns a cell to its initial value.

Foreign-key cells use a searchable picker of existing rows. Choices include a compact row preview and key. The first 50 matches are shown. Composite picks stage all projected components together. An incomplete composite selection explains which columns are missing. Previews show committed rows.

**Review** shows all pending operations together with their transaction commands and savepoints. Catabase reads clone sources before updating or deleting any original rows. Values appear inline as in **History** and go to PostgreSQL as bound parameters. **Only if unchanged** checks edited cells for updates and selected editable columns for clones and deletes. It compares `json` and `json[]` using `jsonb` and `jsonb[]`. Turning it off matches by the original key alone.

**Apply changes** verifies the connection, transaction, source columns, row keys and SQL against the preview before the first write. The batch is atomic. If it fails, the changes stay staged and History can show rollback commands. Successful changes follow the selected commit mode. New rows show the values returned by PostgreSQL. Re-run the query to refresh filters, ordering and pagination after adding or removing rows. Running a query with staged changes asks before discarding them.

### Query timing

Click a successful query's status-bar duration or choose **Show query timing** in workspace search (`Cmd/Ctrl+K`). The breakdown includes SQL selection, connection setup, preparation, metadata, execution and fetch, row decoding, history saving, response and IPC, and UI update. Automatic paging reports the latest batch.

These are client-side wall-clock spans. The status-bar duration covers preparation through row decoding; it is not PostgreSQL's `EXPLAIN` execution time. Server execution and network transfer share one span, response/IPC is an estimated residual, and the UI span stops after DOM updates rather than browser paint.

### Explain plans

**Explain** opens a configuration dialog for the selected SQL or statement at the cursor, using the same selection rules as Run. Review the query and edit the preamble, initially `EXPLAIN (ANALYZE, COSTS, VERBOSE, BUFFERS, FORMAT JSON)`.

**Use second result** defaults on: the app runs EXPLAIN twice and keeps the second plan after the first run has warmed the cache. With ANALYZE, the underlying query actually executes on each run, including writes. Explain bypasses automatic transaction creation; an existing transaction is reused, otherwise writes can commit immediately. Progress identifies the first run, second run and sharing stage, with a Cancel action throughout.

**Share on Dalibo** defaults on. Launching sends the selected plan, SQL and any optional title/comments to [explain.dalibo.com](https://explain.dalibo.com/); anyone with the resulting link can view them. Leave title/comments empty unless needed. Turn sharing off to keep and copy the plan locally. Sharing failures preserve the plan and offer **Retry sharing**, which uploads that plan without running SQL again. Cancelling an upload stops waiting, but Dalibo may already have received it.

Explain keeps the current result set and staged grid changes. Each completed EXPLAIN execution appears in history.

## Tabs and search

Each editable tab saves its SQL, name, connection, connection lock and editor position. Right-click or Shift+F10 offers Close, Duplicate, Rename and Lock/Unlock connection. Double-click or F2 also renames; Enter or blur saves, and Escape cancels.

Drag labels to reorder tabs, or use `Alt+Shift+Left/Right` on a focused tab. Order is saved. Copy/paste on a focused tab duplicates that open draft with a `copy` suffix. Duplicates keep SQL, connection and editor position but start without results or staged edits. Duplicating a read-only reference creates an editable query.

Closing an editable tab saves it under **Tabs → Closed** without confirmation. If saving fails, the tab stays open. The archive contains the draft and editor position, not result rows or staged edits. Read-only history/schema tabs are not archived. Reopening a closed tab does not execute SQL, and closing a tab does not commit or roll back a transaction.

`Cmd/Ctrl+K` searches open/closed tabs, the active connection's reflected tables/views, stored SQL/error history and workspace commands. Choosing a table creates a quoted SELECT draft without executing it. Choosing history opens its read-only snapshot or SQL. History search returns the 20 newest matches; refine the query to find older entries.

## History and local data

History records individual completed statements and errors, including statements inside manual transactions and reviewed cell updates. Transaction groups can be expanded. **Open** displays the saved SQL and result/error without running it. Click the SQL preview to copy it; **Delete** removes the entry. **Open in new query tab** makes an editable copy.

Use the copy menu in History or expand **Executed SQL** under a result to copy an execution log. It includes the timestamp, connection, SQL sent to PostgreSQL, row count or error, and duration. Copying a transaction includes its statements in execution order. Older entries show the saved completion time. New entries also record when the statement started.

**Activity** in the workspace navigation shows the latest 50 SQL entries alongside recent clipboard writes, connection checks and schema loads. The newest entries appear at the bottom. Scroll up to review earlier entries and use the filter below the log to choose a category. Select and copy the text for one line per entry, or use **Copy log** to copy the visible activity. Use **Clear log** to start a fresh Activity view for all categories. Earlier SQL and saved results remain available in **History**. Select an entry’s category label for its actions. Clipboard entries record the operation and its outcome. Catabase keeps the most recent 200 app activity entries on this device.

The Results pane shows a live progress log for running queries and page loads. When a statement returns no rows, **Grid** keeps the log visible. Open **Details** on any live result to see each step's start time, offset and duration. The final line reports the number of rows returned or changed when available. Batch results share the timing of the batch and show the count for the selected statement. Check the transaction status to see whether changes are pending or committed.

In **Activity**, choose **Query progress** to review or copy the recorded steps for each execution, including interrupted runs after an app restart.

New entries show the SQL sent to PostgreSQL, including any automatic `LIMIT` and `OFFSET` clauses. Earlier entries keep the SQL recorded at the time.

Result snapshots have a default cap of 256 KiB per result. Change the cap under **Settings → Result limits**, or use 0 to save execution details only. Results above the cap keep their SQL, duration and row count. While an oversized result is open, **Save anyway** saves that snapshot to its existing History entry. Exact repeated SQL and identical response snapshots share storage while each execution remains visible with its own timestamp and timing information.

History's storage control reports table/index disk usage, unique SQL/snapshot sizes and avoided duplicate bytes. Per-entry sizes describe referenced content, which may be shared with other entries. Deleting history can free reusable SQLite pages without shrinking the database file.

Live tab results and staged edits remain in memory; restarting restores SQL drafts, not those live result sets. History snapshots are stored separately. Local SQLite state can contain saved connections, SQL drafts, history snapshots and fallback passwords; OS keyring integration is also attempted.

## Appearance and shortcuts

Workspace settings offer **Tuxedo**, **Snow** and **System** themes. Connection accents and environment labels live in each connection's Appearance tab. The sidebar and result drawer can be resized.

On macOS, the workspace header shares a row with the native traffic-light controls. Drag empty header space or the brand to move the window; double-click to toggle zoom. Other platforms retain their normal window decorations.

| Shortcut | Action |
| --- | --- |
| `Cmd/Ctrl+Enter` | Run the selection or statement at the cursor. |
| `Cmd/Ctrl+K` | Search the workspace and switch saved connections. |
| `Cmd/Ctrl+F` | Find in the SQL editor. |
| `Cmd/Ctrl+D` | Select the word at the cursor, then add the next occurrence. |
| `Cmd+Option+Up/Down` (macOS) | Add a cursor above or below in the SQL editor. |
| `Cmd/Ctrl+Alt+F` | Find and replace; `Ctrl+H` also works. |
| `Cmd/Ctrl++`, `Cmd/Ctrl+-`, `Cmd/Ctrl+0` | Increase, decrease or reset SQL editor font size. |
| `Cmd/Ctrl+T` | New query tab. |
| `Cmd/Ctrl+W` | Close the current tab. |
| `F2` | Rename a focused tab or edit a focused connection. |
| `Shift+F10` | Open the focused tab/connection context menu. |
| `Alt+Shift+Left/Right` | Reorder a focused tab. |
| `Cmd/Ctrl+C`, `Cmd/Ctrl+V` | Copy/paste a focused tab or connection to duplicate it. |

Editor zoom changes only the SQL font, from 8 to 48 px, and is saved locally. Option/Alt+Left/Right retains word navigation in the editor. Ordinary text copy/paste continues to work inside SQL and rename inputs.

Typing updates every selection or cursor. Press Escape to return to a single cursor.

Enable **Settings → SQL editor → Vim mode** to use Vim keybindings across SQL tabs. Each tab opens in Normal mode. Press `i` to enter Insert, `Esc` to return to Normal, or `/` to search. The current mode and Vim command line appear below the editor.

## App updates

**Settings → App updates** shows the installed version, checks for a newer release and displays its release notes. Builds with an embedded updater signing key check automatically while the workspace is idle and in the foreground, at most once every four hours. Turn off **Check automatically** to use manual checks only. A failed check leaves the app usable and follows the same retry interval.

Click **Update available** beside the logo to open App updates.

**Update & restart** downloads and verifies the signed package, installs it, then reopens Catabase. It first saves SQL tabs and editor positions. Finish running operations, commit or roll back transactions, close connection dialogs, and finish cell editing in every tab before updating. Apply or discard any staged edits first. Live result grids are cleared by the restart; saved history remains available. A save or download failure keeps the current workspace open.

Source builds and releases without an updater signing key show why in-app updates are unavailable, with a button to open GitHub Releases. Update signatures and Apple Developer ID/notarization are separate; see [distribution](distribution.md) for setup and the signing status of current releases.

