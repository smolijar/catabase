# Distribution

## Main → release

A successful CI run on `main` automatically starts the desktop release workflow. Pull requests run checks without publishing. The release workflow verifies the successful run belongs to this repository and checks out its exact commit. [CI](https://github.com/smolijar/catabase/actions/workflows/ci.yml) · [Release desktop](https://github.com/smolijar/catabase/actions/workflows/release.yml)

The workflow:

1. Allocates a version: the checked-in version for the first release; afterward, the next patch above the latest published release, or the checked-in version if it is higher.
2. Updates the Cargo workspace, its lockfile package versions, UI package and Tauri configuration **inside the build checkout only**. It does not commit version bumps back to `main`.
3. Builds the universal macOS app, Windows x64 installer and Linux x86_64 packages on their respective platforms. The Mac build uses Developer ID signing and notarization when Apple credentials are configured. Other Mac builds carry an ad-hoc signature and a preview label.
4. Verifies the Mac app's version, both architectures, code signature and, when enabled, notarization. Collects the packages for all platforms and generates a single SHA-256 checksum manifest.
5. Creates a draft, uploads and verifies every asset, then publishes all platforms together as the latest GitHub release. Notes list commits since the preceding release, with commit and comparison links.

Each release provides the following downloads. [Latest release](https://github.com/smolijar/catabase/releases/latest)

| Asset | Purpose |
| --- | --- |
| `Catabase-macos-universal.app.zip` | Complete app bundle used by the one-line installer. |
| `Catabase-macos-universal.dmg` | Drag-to-Applications installer. |
| `Catabase-windows-x64-setup.exe` | NSIS installer for 64-bit Intel and AMD Windows PCs. |
| `Catabase-linux-x86_64.AppImage` | Standalone Linux app for 64-bit Intel and AMD systems. |
| `Catabase-linux-amd64.deb` | Installable package for compatible Debian and Ubuntu systems on the same architecture. |
| `SHA256SUMS` | SHA-256 digest for every other asset in this release. |
| `Catabase.app.tar.gz`, `.sig`, `latest.json` | Included when updater signing is configured. The manifest covers both Mac architectures. |

The release tag points to the tested source commit; the packaged version is the version allocated by CI. Building that tag directly from source uses the checked-in base version unless you apply the released version yourself. The tag's release page and app version identify the distributed build.

Release workflow runs are serialized. GitHub can coalesce pending runs during rapid pushes. All intervening commits appear in the next published changelog. A run older than the latest released source is skipped. To retry a failed release manually, supply its successful main **CI run ID** to **Release desktop**. Re-running a published source leaves its tag and artifacts untouched.

Workflow artifacts are retained for 14 days for diagnostics; published release downloads do not share that expiry. An incomplete upload stays a draft and never becomes the update feed. Do not manually publish incomplete drafts or move published version tags.

## Installation

### macOS

Open the universal DMG and drag Catabase to Applications, or use the shell installer.

```sh
curl -fsSL https://raw.githubusercontent.com/smolijar/catabase/main/install.sh | sh
```

The installer resolves one release version, downloads its app ZIP and checksums from that exact tag, verifies the bundle/version/architecture/signature, and installs it in `/Applications`. It refuses to replace a running app and keeps the previous app until the replacement succeeds. It does not change Catabase's data directory or remove macOS quarantine/security attributes.

Run the installer as your normal user with write access to the destination. Use `--dir` to install in a different writable folder, such as your personal Applications folder.

```sh
curl -fsSL https://raw.githubusercontent.com/smolijar/catabase/main/install.sh | sh -s -- --dir "$HOME/Applications"
```

If Catabase is already in `~/Applications`, quit it and move `Catabase.app` to `/Applications` in Finder to use the shared location.

Ad-hoc previews are **not Apple notarized**. macOS may block them; the installer does not bypass Gatekeeper. Add Apple credentials below for normal distribution.

### Windows

Run these commands in PowerShell on Windows x64.

```powershell
$bootstrap = curl.exe -fsSL https://raw.githubusercontent.com/smolijar/catabase/main/install.ps1
if ($LASTEXITCODE -eq 0) { & ([scriptblock]::Create(($bootstrap -join "`n"))) }
```

The script downloads the setup executable and its SHA-256 checksum from the same release, verifies it, and opens the setup wizard. Run the command again after quitting Catabase to update. You can also download and run `Catabase-windows-x64-setup.exe` directly. [Latest release](https://github.com/smolijar/catabase/releases/latest)

### Linux

The Linux packages target x86_64 and are built on Ubuntu 22.04. Install the AppImage as your normal user with the shell installer.

```sh
curl -fsSL https://raw.githubusercontent.com/smolijar/catabase/main/install.sh | sh
"$HOME/.local/bin/catabase"
```

The script checks the download against the release's SHA-256 checksum. Use `sh -s -- --dir /absolute/path` at the end of the pipe to choose a different directory. To update, quit Catabase and run the same installer again. If your system lacks FUSE, launch it with `"$HOME/.local/bin/catabase" --appimage-extract-and-run`. [AppImage FUSE guide](https://docs.appimage.org/user-guide/troubleshooting/fuse.html)

To install from a manual download, run the commands for your package from its download directory. [Latest release](https://github.com/smolijar/catabase/releases/latest)

**AppImage** — Give the file execute permission and launch it.

```sh
chmod +x Catabase-linux-x86_64.AppImage
./Catabase-linux-x86_64.AppImage
```

**Debian or Ubuntu** — Install the local package with its dependencies.

```sh
sudo apt install ./Catabase-linux-amd64.deb
```

To update, quit Catabase and replace the AppImage with the new executable, or install the new Debian package with the same command. To verify either download, run `sha256sum` with its filename and compare the result with the matching line in the release's `SHA256SUMS`.

## Signing setup

Apple signing and updater signing are independent. Main releases work without either, but partial configuration fails early instead of silently producing a differently signed build. Once a published release enables either, later releases cannot silently drop it. Changing the updater public key is also blocked: existing clients need a deliberate key-rotation migration.

Add these repository secrets under **Settings → Secrets and variables → Actions**:

| Secret | Value |
| --- | --- |
| `APPLE_CERTIFICATE` | Base64-encoded exported Developer ID Application `.p12`, including its private key. |
| `APPLE_CERTIFICATE_PASSWORD` | Password used when exporting the `.p12`. |
| `APPLE_SIGNING_IDENTITY` | Full `Developer ID Application: … (TEAMID)` identity. Ad-hoc `-` is rejected when Apple credentials are configured. |
| `APPLE_ID` | Apple Developer account email for notarization. |
| `APPLE_PASSWORD` | Apple app-specific password for notarization. |
| `APPLE_TEAM_ID` | Apple Developer team ID. |
| `TAURI_SIGNING_PRIVATE_KEY` | Contents of the Tauri updater private key. |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Updater-key password, if set. |

Add the repository **variable** `TAURI_SIGNING_PUBLIC_KEY` containing the matching updater public key. The build embeds this key and the fixed endpoint:

```text
https://github.com/smolijar/catabase/releases/latest/download/latest.json
```

Follow the official [macOS signing guide](https://v2.tauri.app/distribute/sign/macos/) to create/export the Apple certificate. Generate the separate update-signing key using the pinned Tauri CLI:

```sh
pnpm tauri signer generate -w /secure/path/catabase-updater.key
```

Back up the private key and password securely; store the public `.pub` file contents in `TAURI_SIGNING_PUBLIC_KEY`. Keep private keys out of Git and workflow artifacts. Existing apps trust the embedded public key, so changing or losing its private counterpart breaks their ability to accept updates. See the [Tauri updater guide](https://v2.tauri.app/plugin/updater/) for key details.

## In-app updates

On macOS, the app checks the published release feed and offers an update from Settings. Installation requires updater signing to be configured **in the installed build**. An older build without the public key needs one manual upgrade to a signed-updater build before future in-app installation works.

Release validation checks the generated signature belongs to the configured public key (the pinned CLI otherwise only warns on a mismatch). The runtime updater cryptographically checks the archive signature against that embedded key. Feed URLs point to immutable version tags, not the moving `latest` archive. Installing an update must wait for active work to finish and save workspace drafts before relaunch. Replacing the app does not replace local connections/history; a binary downgrade alone is not a database rollback strategy.

Before declaring the update channel ready, test an actual older-version → newer-version upgrade and preservation of saved SQL, connections and history. The pipeline can build updater artifacts as soon as its keypair is configured; Apple notarization remains a separate distribution requirement.

## Development and platform scope

CI uses Node 24, pnpm 10.33.0 and Rust 1.96.1, with checked-in lockfiles and pinned actions. The release workflow uses native macOS, Windows and Linux runners to build the downloads. See the [development checks](development.md#checks).

To start a new minor/major release line, raise the common version in `Cargo.toml`, `Cargo.lock`, `ui/package.json` and `src-tauri/tauri.conf.json`; `scripts/check-release-version.py` validates them. Routine main pushes do not need manual version changes.
