# Development

Catabase uses Rust, Tauri 2, Svelte 5, Vite and Monaco. The [usage guide](usage.md) describes app behavior; [distribution](distribution.md) covers preview packages, signing and releases.

## Requirements and setup

- Rust with Cargo; CI uses Rust 1.96.1.
- Node.js 24 or newer.
- pnpm; the root `package.json` pins pnpm 10.33.0.
- Python 3.11 or newer for release-version checks.
- The [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform. On macOS, this includes Xcode Command Line Tools.

Use pnpm for JavaScript dependencies. The workspace's `minimumReleaseAge: 10080` policy excludes versions published less than one week ago. Keep it enabled. The Tauri CLI is pinned in the root workspace dependencies and installed with the rest of the packages.

```sh
git clone https://github.com/smolijar/catabase.git
cd catabase
pnpm install --frozen-lockfile
pnpm tauri dev
```

`pnpm tauri dev` launches Catabase Dev with its own connections, drafts, settings and history. On macOS, its data directory is `~/Library/Application Support/com.catabase.dev`. Release builds use the standard Catabase profile.

To run just the frontend development server:

```sh
pnpm --dir ui dev
```

The normal app requires the native Tauri bridge for database and persistence commands. Browser fixtures under `ui/tests/fixtures/` provide isolated mock-bridge scenarios for UI work without using saved database connections.

## Documentation screenshots

Start `pnpm --dir ui dev`, then open `http://127.0.0.1:1420/tests/fixtures/showcase.html`. This fixture renders the real workspace with fictional bookshop data through a mock Tauri bridge. It does not connect to a database, native storage or an autocomplete service.

Run the seeded Book catalog query, open Schema and expand `books`. The title and date columns can be widened with the grid's resize controls. The fixture supports this screenshot, not arbitrary SQL execution; applying updates is intentionally unsupported.

Save the capture to `docs/images/workspace.jpg`. Keep the fictional-data caption in the README, and keep private queries, connection details and real database rows out of documentation images.

## Build

Run from the repository root:

```sh
pnpm tauri build
```

The frontend is built automatically by Tauri's build hook. On macOS, bundles are written beneath `target/release/bundle/`.

To build for both Apple Silicon and Intel:

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
pnpm tauri build --target universal-apple-darwin --bundles app,dmg -- --locked
```

Universal output is under `target/universal-apple-darwin/release/bundle/`. It compiles both architectures sequentially; a first release build can take substantially longer than the checks. Developer ID signing, notarization and update signing are configured separately in the [release pipeline](distribution.md).

## Checks

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
pnpm --dir ui run check
node --experimental-strip-types --test ui/tests/*.test.ts
pnpm --dir ui run build
python3 scripts/check-release-version.py
python3 -B -m unittest discover -s scripts/tests
```

These checks run without PostgreSQL. Live integration tests are ignored by default.

### PostgreSQL query regression

CI checks that a statement returning wide rows with an uncached enum finishes, executes once and reports its progress. To run the same check locally, start a disposable database and wait for PostgreSQL to accept connections.

```sh
docker run --rm --publish 127.0.0.1:55432:5432 \
  --env POSTGRES_DB=catabase_test --env POSTGRES_USER=catabase_test \
  --env POSTGRES_PASSWORD=catabase_test postgres:17-alpine
```

In another terminal, run the regression against that instance.

```sh
CATABASE_TEST_POSTGRES_PORT=55432 \
  cargo test --locked -p catabase-core --test query_regression -- --ignored

# Test native transaction handling (including automatic rollback) and Explain.
CATABASE_TEST_POSTGRES_PORT=55432 \
  cargo test --locked -p catabase --lib -- --ignored --test-threads=1 auto_transaction_tests explain::tests
```

### Opt-in integration tests

The Docker reflection suite uses the saved connection named **zenbase docker**. Supply a Catabase SQLite connection store containing that connection. Temporary write fixtures are rolled back:

```sh
CATABASE_TEST_CONNECTION_STORE="/path/to/catabase.sqlite3" \
  cargo test -p catabase-core --test reflection_docker -- --ignored --nocapture
```

Without `CATABASE_TEST_POSTGRES_PORT`, the native transaction suite uses the same guarded Docker connection and session-local temporary tables. It checks commit-mode routing, transaction reuse and completion, reviewed edits, cancellation and history.

```sh
CATABASE_TEST_CONNECTION_STORE="/path/to/catabase.sqlite3" \
  cargo test -p catabase --lib auto_transaction_tests -- --ignored --test-threads=1
```

Explain's native suite uses the same temporary Docker fixtures. It verifies the second result, JSON/text plans, transaction bypass/reuse, history and cancellation during either pass:

```sh
CATABASE_TEST_CONNECTION_STORE="/path/to/catabase.sqlite3" \
  cargo test -p catabase --lib explain::tests -- --ignored --test-threads=1
```

The separate Dalibo smoke test publishes one synthetic `SELECT 1` plan, with no saved SQL, connection details or database rows:

```sh
CATABASE_DALIBO_LIVE_TEST=1 \
  cargo test -p catabase --lib dalibo::tests::service_accepts_synthetic_plan_and_returns_a_public_link -- --ignored --exact
```

Do not enable these tests in ordinary CI or point them at production connections. Tests against copied user history likewise require their own explicit opt-in and a disposable copy.

## Code map

| Location | Responsibility |
| --- | --- |
| `crates/catabase-core/src/` | PostgreSQL execution, reflection, cancellation, row editing, and local storage. |
| `src-tauri/src/` | Native app lifecycle, Tauri commands and shared application state. |
| `ui/src/App.svelte` | Workspace state and orchestration. |
| `ui/src/components/` | Editor, grid, dialogs, navigation and other UI components. |
| `ui/src/lib/` | Frontend models, API bridge and testable behavior. |
| `ui/tests/` | Frontend unit tests and browser fixtures. |
| `scripts/` | Release-version validation and its tests. |
| `.github/workflows/` | CI, universal macOS preview builds and signed draft releases. |

## Execution and metadata

The result fetcher prepares single statements before execution. PostgreSQL supplies column headers even for empty results, and the driver resolves custom types before streaming rows. Separate preparation adds one round trip to SELECT-like queries and avoids the driver's [custom type deadlock](https://github.com/rust-postgres/rust-postgres/pull/1348).

SQL review and execution use the same transaction plan. Execution checks the plan under the transaction lock before sending any batch statement. Outside an open transaction, Auto-commit batches and Smart commit exceptions use one checked-out connection and wait for each statement to finish before sending the next. The first error stops execution. Other batches retain the single simple-protocol request. Grid edits have their own atomic review and apply path.

Auto-transaction mode classifies SQL with a recursive PostgreSQL AST visitor before execution. Read-only CTEs stay outside a held transaction; nested writes, row locks, unsupported syntax and unknown functions trigger a tracked `BEGIN`. Static classification is a UX safeguard, not a database permission boundary: PostgreSQL still resolves custom function overloads, operators and casts. Automatic paging/export rejects statements classified as unsafe and also uses a server-enforced read-only transaction.

The dedicated Explain command validates the editable preamble and selected statement separately before bypassing automatic transaction creation. It runs one or two passes on the same client, preserving existing transactions and one cancellation signal throughout. Each EXPLAIN enters history normally. Sharing happens after query execution through Dalibo's fixed HTTPS `/new.json` endpoint; an upload error retains the plan, and upload-only retries cannot execute SQL. No application database plan is sent by ordinary tests.

Schema reflection includes table OIDs, column identifiers/types, complete usable primary/unique keys and foreign keys. Result columns, including aliases and joins, are mapped through this connection-scoped metadata. Missing or expired metadata is refreshed in batches rather than with per-column catalog queries. Cache entries expire after 60 seconds; explicit schema refresh, pool/configuration changes and non-read statements invalidate relevant metadata. Manual transactions have separate caches tied to their held client. Applying edits validates fresh catalog metadata instead of relying on cached keys.

Usable row identities exclude partial, expression, invalid and deferred indexes. A nullable unique key requires non-null key values in every loaded row unless it uses `NULLS NOT DISTINCT`. Row updates are parameterized and use the original key plus stale-value checks for changed cells. Foreign-key picker lookups revalidate constraints and run isolated, time-limited read-only transactions without changing current results or adding query history.

Cancellation does not hold the cancellation registry lock during network I/O. Query response and cancel delivery are given a bounded five-second completion wait; an unresponsive connection is closed, not recycled. The UI preserves unknown-outcome errors rather than implying that a write or commit was rolled back.

## History and persistence

Native state lives in `app_data_dir()/catabase.sqlite3`. Connections, settings, drafts, schema snapshots and history use SQLite. Restarting restores SQL drafts and makes cached schema available. Live results and staged edits stay in memory. Keep the app identifier and credential-service name stable when changing packaging or releases.

History stores SQL and stable response payloads in separate SHA-256-addressed tables. Execution records retain their own timestamp, connection, errors and timings, plus transaction membership where applicable. Different timings do not change the response hash; row order, values, metadata and pagination flags do. Deleting entries collects only payloads that have no remaining references.

Snapshot serialization borrows results and stops at the configured cap, which defaults to 256 KiB. A raw-size preflight skips oversized row payloads before escaping or copying them. Such executions keep the SQL, row count and timing. History storage accounting runs on demand.

Each completed statement is recorded before its result returns to the UI, rather than waiting for transaction commit. Reviewed cell updates use the same history mechanisms. Unfinished transaction history is marked interrupted when the app starts again.

The workspace close path waits for pending tab archiving, finalizes rename state and flushes saved drafts. The updater freezes workspace controls and flushes this same state before invoking its guarded native install command. A native operation gate rejects concurrent database/storage work, checks transaction state, and blocks exit during replacement. Do not add an unguarded restart path; native restart bypasses the ordinary exit handshake.

## Timing instrumentation

Timing spans use monotonic clocks and add no database requests, result copies or per-cell instrumentation. The displayed query duration covers preparation through row decoding. The detailed dialog also includes connection setup, history saving, an estimated response/IPC residual, and frontend state/DOM updates. Server execution and network transfer cannot be separated by client timestamps; browser paint is outside the measured UI span.

## Release automation

CI runs on pull requests and `main`; successful main/manual runs additionally upload ad-hoc-signed universal macOS previews. Version tags use a separate signing preflight and draft-release workflow. Versions must agree across the Cargo workspace, app lockfile entries, UI package and Tauri configuration. See [distribution.md](distribution.md) for required credentials, the release checklist and the remaining installer/updater work.
