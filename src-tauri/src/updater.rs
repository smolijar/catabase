use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use semver::Version;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::{Mutex, RwLock, RwLockReadGuard};

use super::{AppError, AppState, CoreError};

const UPDATE_ENDPOINT: &str =
    "https://github.com/smolijar/catabase/releases/latest/download/latest.json";
const RELEASES_API: &str = "https://api.github.com/repos/smolijar/catabase/releases";
const PROGRESS_EVENT: &str = "catabase:update-progress";

#[derive(Default)]
pub(super) struct UpdateState {
    pending: Mutex<Option<Update>>,
    workspace: RwLock<()>,
    installing: AtomicBool,
}

impl UpdateState {
    pub(super) fn workspace_operation(&self) -> Result<RwLockReadGuard<'_, ()>, CoreError> {
        self.workspace.try_read().map_err(|_| {
            CoreError::message("An application update is in progress. Wait for it to finish.")
        })
    }

    pub(super) fn is_installing(&self) -> bool {
        self.installing.load(Ordering::Acquire)
    }
}

struct Installing<'a>(&'a AtomicBool);

impl<'a> Installing<'a> {
    fn new(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}

impl Drop for Installing<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpdaterStatus {
    current_version: String,
    enabled: bool,
    unavailable_reason: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpdateInfo {
    version: String,
    notes: Option<String>,
    published_at: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpdateCheck {
    current_version: String,
    update: Option<UpdateInfo>,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    body: Option<String>,
    draft: bool,
    prerelease: bool,
}

#[derive(Serialize)]
pub(super) struct UpdateRelease {
    version: String,
    notes: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProgress {
    phase: &'static str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
}

fn availability_reason(macos: bool, development: bool, configured: bool) -> Option<&'static str> {
    if !macos {
        Some("In-app updates are currently available for macOS releases only.")
    } else if development {
        Some("Development builds do not install updates. Use a packaged release.")
    } else if !configured {
        Some("This build has no update-signing key. Install a release with signed updates enabled.")
    } else {
        None
    }
}

fn configured(app: &AppHandle) -> bool {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|config| config.get("pubkey"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|key| !key.trim().is_empty())
}

pub(super) fn setup(app: &AppHandle) -> tauri::Result<()> {
    // No dummy public key, dynamic key download, or direct frontend updater
    // permissions. Only the guarded commands below can install an update.
    if configured(app) {
        app.plugin(tauri_plugin_updater::Builder::new().build())?;
    }
    Ok(())
}

#[tauri::command]
pub(super) fn updater_status(app: AppHandle) -> UpdaterStatus {
    let unavailable_reason = availability_reason(
        cfg!(target_os = "macos"),
        cfg!(debug_assertions),
        configured(&app),
    );
    UpdaterStatus {
        current_version: app.package_info().version.to_string(),
        enabled: unavailable_reason.is_none(),
        unavailable_reason,
    }
}

fn require_updater(app: &AppHandle) -> Result<(), CoreError> {
    if let Some(reason) = updater_status(app.clone()).unavailable_reason {
        return Err(CoreError::message(reason));
    }
    Ok(())
}

fn update_error(error: tauri_plugin_updater::Error) -> AppError {
    let message = match error {
        tauri_plugin_updater::Error::ReleaseNotFound => {
            "No signed update feed is available. Check Releases or try again later.".to_string()
        }
        other => format!("Application update failed: {other}"),
    };
    CoreError::message(message).into()
}

#[tauri::command]
pub(super) async fn check_for_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<UpdateCheck, AppError> {
    require_updater(&app)?;
    let mut pending = state.updates.pending.try_lock().map_err(|_| {
        CoreError::message("An update check or installation is already in progress.")
    })?;
    let update = app
        .updater_builder()
        // Keep the endpoint in native code; IPC cannot supply a URL or key.
        .endpoints(vec![
            UPDATE_ENDPOINT.parse().expect("static HTTPS update URL"),
        ])
        .map_err(update_error)?
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(update_error)?
        .check()
        .await
        .map_err(update_error)?;
    let info = update.as_ref().map(|update| UpdateInfo {
        version: update.version.clone(),
        notes: update.body.clone(),
        published_at: update
            .raw_json
            .get("pub_date")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
    });
    *pending = update;
    Ok(UpdateCheck {
        current_version: app.package_info().version.to_string(),
        update: info,
    })
}

fn releases_between(
    releases: Vec<GitHubRelease>,
    current: &Version,
    latest: &Version,
) -> Vec<UpdateRelease> {
    let mut changelog = BTreeMap::new();
    for release in releases {
        if release.draft || release.prerelease {
            continue;
        }
        let Some(tag) = release.tag_name.strip_prefix('v') else {
            continue;
        };
        let Ok(version) = Version::parse(tag) else {
            continue;
        };
        if version.pre.is_empty()
            && version.build.is_empty()
            && &version > current
            && &version <= latest
        {
            changelog.insert(
                version,
                release.body.filter(|notes| !notes.trim().is_empty()),
            );
        }
    }
    changelog
        .into_iter()
        .rev()
        .map(|(version, notes)| UpdateRelease {
            version: version.to_string(),
            notes,
        })
        .collect()
}

async fn fetch_releases() -> Result<Vec<GitHubRelease>, reqwest::Error> {
    const PAGE_SIZE: usize = 100;
    let client = reqwest::Client::builder().user_agent("Catabase").build()?;
    let mut releases = Vec::new();
    for page in 1.. {
        let batch: Vec<GitHubRelease> = client
            .get(RELEASES_API)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .query(&[("per_page", PAGE_SIZE), ("page", page)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let last_page = batch.len() < PAGE_SIZE;
        releases.extend(batch);
        if last_page {
            break;
        }
    }
    Ok(releases)
}

#[tauri::command]
pub(super) async fn update_changelog(
    app: AppHandle,
    version: String,
) -> Result<Vec<UpdateRelease>, AppError> {
    let latest =
        Version::parse(&version).map_err(|_| CoreError::message("Invalid update version."))?;
    let current = &app.package_info().version;
    if latest <= *current {
        return Ok(Vec::new());
    }
    let releases = tokio::time::timeout(Duration::from_secs(8), fetch_releases())
        .await
        .map_err(|_| CoreError::message("Loading release notes timed out."))?
        .map_err(|_| CoreError::message("Could not load release notes."))?;
    Ok(releases_between(releases, current, &latest))
}

#[tauri::command]
pub(super) async fn open_releases() -> Result<(), AppError> {
    const RELEASES: &str = "https://github.com/smolijar/catabase/releases";
    open_release_url(RELEASES).await
}

#[tauri::command]
pub(super) async fn open_release_link(url: String) -> Result<(), AppError> {
    let parsed = release_link(&url)?;
    open_release_url(parsed.as_str()).await
}

fn release_link(url: &str) -> Result<url::Url, CoreError> {
    let parsed = url::Url::parse(url).map_err(|_| CoreError::message("Invalid release link."))?;
    if parsed.scheme() != "https"
        || parsed.host_str() != Some("github.com")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || !parsed.path().starts_with("/smolijar/catabase/")
    {
        return Err(CoreError::message(
            "Only links to the Catabase repository can be opened here.",
        ));
    }
    Ok(parsed)
}

async fn open_release_url(url: &str) -> Result<(), AppError> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = tokio::process::Command::new("open");
        command.arg(url);
        command
    };
    #[cfg(target_os = "linux")]
    let mut command = {
        let mut command = tokio::process::Command::new("xdg-open");
        command.arg(url);
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = tokio::process::Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler").arg(url);
        command
    };
    let status = tokio::time::timeout(Duration::from_secs(10), command.status())
        .await
        .map_err(|_| CoreError::message("Opening Releases timed out."))??;
    if !status.success() {
        return Err(CoreError::message("Could not open Releases in your browser.").into());
    }
    Ok(())
}

#[tauri::command]
pub(super) async fn install_update(
    app: AppHandle,
    state: State<'_, AppState>,
    version: String,
) -> Result<(), AppError> {
    require_updater(&app)?;
    let pending = state.updates.pending.try_lock().map_err(|_| {
        CoreError::message("An update check or installation is already in progress.")
    })?;
    let mut update = pending
        .as_ref()
        .filter(|update| update.version == version)
        .cloned()
        .ok_or_else(|| CoreError::message("Check for this update again before installing it."))?;

    // Never wait for a query or transaction to become idle and then restart
    // unexpectedly. Fail immediately; the user can retry when work is finished.
    // Holding the exclusive gate also rejects work arriving after this check.
    let _workspace = state.updates.workspace.try_write().map_err(|_| {
        CoreError::message("Finish the running operation before installing an update.")
    })?;
    let _installing = Installing::new(&state.updates.installing);
    let transactions = state.tx.try_lock().map_err(|_| {
        CoreError::message("Transaction status is busy. Try the update again once it is idle.")
    })?;
    if transactions.is_some() {
        return Err(
            CoreError::message("Commit or roll back the transaction before updating.").into(),
        );
    }
    let operations = state.cancels.try_lock().map_err(|_| {
        CoreError::message("An operation is starting. Try the update again once it is idle.")
    })?;
    if operations.values().any(|operation| operation.started) {
        return Err(CoreError::message("Finish the running query before updating.").into());
    }
    drop(operations);
    drop(transactions);

    // The frontend has already frozen editing and awaited its draft/archiving
    // queue. It must not call this command before that persistence handshake.
    update.timeout = Some(Duration::from_secs(300));
    let mut downloaded = 0_u64;
    let mut last_progress = Instant::now();
    let _ = app.emit(
        PROGRESS_EVENT,
        UpdateProgress {
            phase: "downloading",
            downloaded_bytes: 0,
            total_bytes: None,
        },
    );
    let bytes = update
        .download(
            |chunk, total| {
                downloaded += chunk as u64;
                if last_progress.elapsed() >= Duration::from_millis(100)
                    || total == Some(downloaded)
                {
                    let _ = app.emit(
                        PROGRESS_EVENT,
                        UpdateProgress {
                            phase: "downloading",
                            downloaded_bytes: downloaded,
                            total_bytes: total,
                        },
                    );
                    last_progress = Instant::now();
                }
            },
            || {},
        )
        .await
        .map_err(update_error)?;
    // download() has verified the updater signature against the compiled-in
    // public key before any app files are replaced.
    let _ = app.emit(
        PROGRESS_EVENT,
        UpdateProgress {
            phase: "installing",
            downloaded_bytes: downloaded,
            total_bytes: Some(downloaded),
        },
    );
    tauri::async_runtime::spawn_blocking(move || update.install(bytes))
        .await
        .map_err(|_| CoreError::message("The update installation task could not finish."))?
        .map_err(update_error)?;
    let _ = app.emit(
        PROGRESS_EVENT,
        UpdateProgress {
            phase: "restarting",
            downloaded_bytes: downloaded,
            total_bytes: Some(downloaded),
        },
    );
    // restart() can bypass the event loop when called on the main thread.
    super::diagnostics::mark_expected_exit(&app, super::diagnostics::ExpectedExit::Update);
    app.restart();
}

#[cfg(test)]
mod tests {
    #[test]
    fn release_notes_cannot_open_other_origins_or_local_urls() {
        assert!(super::release_link("https://github.com/smolijar/catabase/commit/abc").is_ok());
        for url in [
            "https://github.com.evil.test/smolijar/catabase/",
            "https://github.com/smolijar/catabase-other/",
            "https://user:secret@github.com/smolijar/catabase/",
            "file:///private/data",
            "javascript:alert(1)",
            "https://github.com:444/smolijar/catabase/",
        ] {
            assert!(super::release_link(url).is_err(), "accepted {url}");
        }
    }
    use super::*;

    #[test]
    fn changelog_covers_the_update_range_in_semver_order() {
        let release = |tag: &str, body: &str| GitHubRelease {
            tag_name: tag.into(),
            body: Some(body.into()),
            draft: false,
            prerelease: false,
        };
        let releases = vec![
            release("v0.1.18", "Keychain changes"),
            release("v0.1.100", "Latest changes"),
            release("v0.1.17", "Already installed"),
            release("v0.1.101", "Newer than the offered update"),
            release("v0.1.19", " "),
            release("nightly", "Non-versioned release"),
            GitHubRelease {
                draft: true,
                ..release("v0.1.20", "Draft changes")
            },
            GitHubRelease {
                prerelease: true,
                ..release("v0.1.21", "Preview changes")
            },
            release("v0.1.22-rc.1", "Release candidate changes"),
        ];
        let changelog =
            releases_between(releases, &Version::new(0, 1, 17), &Version::new(0, 1, 100));
        let notes: Vec<_> = changelog
            .iter()
            .map(|release| (release.version.as_str(), release.notes.as_deref()))
            .collect();
        assert_eq!(
            notes,
            [
                ("0.1.100", Some("Latest changes")),
                ("0.1.19", None),
                ("0.1.18", Some("Keychain changes")),
            ]
        );
    }

    #[test]
    fn only_configured_packaged_macos_builds_can_update() {
        assert!(availability_reason(true, false, true).is_none());
        assert!(
            availability_reason(false, false, true)
                .unwrap()
                .contains("macOS")
        );
        assert!(
            availability_reason(true, true, true)
                .unwrap()
                .contains("Development")
        );
        assert!(
            availability_reason(true, false, false)
                .unwrap()
                .contains("key")
        );
    }

    #[test]
    fn installation_refuses_inflight_work_and_blocks_late_operations() {
        let updates = UpdateState::default();
        let operation = updates.workspace_operation().unwrap();
        assert!(updates.workspace.try_write().is_err());
        drop(operation);
        let install = updates.workspace.try_write().unwrap();
        assert!(updates.workspace_operation().is_err());
        drop(install);
        assert!(updates.workspace_operation().is_ok());
    }

    #[test]
    fn failure_releases_the_native_exit_guard() {
        let updates = UpdateState::default();
        let installing = Installing::new(&updates.installing);
        assert!(updates.is_installing());
        drop(installing);
        assert!(!updates.is_installing());
    }
}
