<p align="center"><img src="src-tauri/icons/appicon-tuxedo.svg" alt="Catabase pixel cat" width="96" height="96" /></p>
<h1 align="center">Catabase — Desktop PostgreSQL Client</h1>
<p align="center">Write SQL with schema-aware autocomplete and JOIN suggestions based on foreign keys. Edit values in the data grid and preview the generated SQL before applying changes.</p>
<p align="center"><a href="https://github.com/smolijar/catabase/actions/workflows/ci.yml"><img src="https://github.com/smolijar/catabase/actions/workflows/ci.yml/badge.svg" alt="CI" /></a></p>

![SQL editor, schema browser and typed results](docs/images/workspace.jpg)

*Real UI, fictional bookshop data.*

- **SQL editor:** schema-aware completion, foreign-key joins, formatting and find/replace.
- **Data grid:** typed values, JSON/arrays, paging, CSV/TSV/JSON exports and a shared review for cell edits, new rows, clones and deletions.
- **Workspace:** saved connections and tabs, global search, transaction history and query timings.
- **Make it yours:** light/dark themes, connection accents, resizable panels and editor font zoom.

## Install

| Platform | Download | Installation |
| --- | --- | --- |
| macOS · Apple Silicon and Intel | [Universal DMG](https://github.com/smolijar/catabase/releases/latest/download/Catabase-macos-universal.dmg) | Open the DMG and drag Catabase to Applications. |
| Windows · x64 | [Windows installer](https://github.com/smolijar/catabase/releases/latest/download/Catabase-windows-x64-setup.exe) | Run the installer and follow the prompts. |
| Linux · x86_64 | [AppImage](https://github.com/smolijar/catabase/releases/latest/download/Catabase-linux-x86_64.AppImage) | Make the file executable and run it. |
| Debian or Ubuntu · amd64 | [Debian package](https://github.com/smolijar/catabase/releases/latest/download/Catabase-linux-amd64.deb) | In the download directory, run `sudo apt install ./Catabase-linux-amd64.deb`. |

On macOS or Linux x86_64, run this in the terminal.

```sh
curl -fsSL https://raw.githubusercontent.com/smolijar/catabase/main/install.sh | sh
```

On macOS the script installs into `/Applications`. On Linux it installs the AppImage at `~/.local/bin/catabase`.

On Windows x64, run this in PowerShell to download and open the setup wizard.

```powershell
$bootstrap = curl.exe -fsSL https://raw.githubusercontent.com/smolijar/catabase/main/install.ps1
if ($LASTEXITCODE -eq 0) { & ([scriptblock]::Create(($bootstrap -join "`n"))) }
```

Quit Catabase before updating. You can run the installer again to update. On macOS, builds with updater signing also offer **Update & restart** in Settings. macOS may block preview builds that lack Apple notarization. [Installation options](docs/distribution.md#installation) · [Release notes and checksums](https://github.com/smolijar/catabase/releases/latest)

## Run from source

With Rust, Node.js 24+, pnpm and [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/):

```sh
git clone https://github.com/smolijar/catabase.git
cd catabase
pnpm install --frozen-lockfile
pnpm tauri dev
```

Add a PostgreSQL connection, write a query, and press **Cmd/Ctrl+Enter**. **Cmd/Ctrl+K** searches the workspace.

[User guide](docs/usage.md) · [Development](docs/development.md) · [Distribution](docs/distribution.md) · [Issues](https://github.com/smolijar/catabase/issues)
