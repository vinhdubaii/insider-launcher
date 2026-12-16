//! Updates ISL from its GitHub Releases.
//!
//! The release workflow publishes `isl-<version>-windows-x64-setup.exe` with a
//! `.sha256` file next to it. This module finds the newest release, tells the
//! window about it through the `Updater` global, and on request downloads the
//! installer, checks its hash and runs it. The installer closes ISL, replaces
//! the files and starts ISL again.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};
use slint::{ComponentHandle, Weak};
use tokio::runtime::Handle;

use crate::{AppWindow, Updater, VERSION};

const REPOSITORY: &str = "vinhdubaii/insider-launcher";
const INSTALLER_SUFFIX: &str = "-windows-x64-setup.exe";
const DOWNLOAD_PREFIX: &str = "https://github.com/";
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(8);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

const STATE_CHECKING: i32 = 1;
const STATE_AVAILABLE: i32 = 2;
const STATE_DOWNLOADING: i32 = 3;
const STATE_UP_TO_DATE: i32 = 4;
const STATE_FAILED: i32 = 5;

/// YY.MM.DD.N, compared field by field.
type Version = [u32; 4];

#[derive(Clone, Debug, PartialEq)]
struct Asset {
    name: String,
    url: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Release {
    version: Version,
    /// The version as shown to people, for example `26.12.16.1`.
    label: String,
    installer: Option<Asset>,
    checksum: Option<Asset>,
}

/// Reads "26.12.16.1" or "v26.12.16.1". Anything else, such as the
/// "0.0.0-local" of a development build, is not a release version.
fn parse_version(text: &str) -> Option<Version> {
    let mut parts = text.trim().trim_start_matches('v').split('.');
    let mut version = [0; 4];
    for slot in &mut version {
        *slot = parts.next()?.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(version)
}

/// Picks the version and the two download files out of GitHub's answer.
fn parse_release(json: &serde_json::Value) -> Option<Release> {
    let tag = json.get("tag_name")?.as_str()?;
    let version = parse_version(tag)?;
    let checksum_suffix = format!("{INSTALLER_SUFFIX}.sha256");

    let mut installer = None;
    let mut checksum = None;
    let assets = json.get("assets").and_then(|assets| assets.as_array())?;
    for asset in assets {
        let (Some(name), Some(url)) = (
            asset.get("name").and_then(|name| name.as_str()),
            asset
                .get("browser_download_url")
                .and_then(|url| url.as_str()),
        ) else {
            continue;
        };
        if !url.starts_with(DOWNLOAD_PREFIX) {
            continue;
        }
        let found = Asset {
            name: name.to_string(),
            url: url.to_string(),
        };
        if name.ends_with(&checksum_suffix) {
            checksum = Some(found);
        } else if name.ends_with(INSTALLER_SUFFIX) {
            installer = Some(found);
        }
    }

    Some(Release {
        version,
        label: tag.trim_start_matches('v').to_string(),
        installer,
        checksum,
    })
}

/// The first word of a `.sha256` file, as lower case hex.
fn parse_checksum(text: &str) -> Option<String> {
    let word = text.split_whitespace().next()?.to_ascii_lowercase();
    (word.len() == 64 && word.chars().all(|c| c.is_ascii_hexdigit())).then_some(word)
}

fn release_page() -> String {
    format!("https://github.com/{REPOSITORY}/releases/latest")
}

#[derive(Clone)]
pub struct UpdateService {
    rt: Handle,
    ui: Weak<AppWindow>,
    http: reqwest::Client,
    /// `None` for development builds, which never update themselves.
    current: Option<Version>,
    release: Arc<Mutex<Option<Release>>>,
    /// True while a check or a download is running.
    busy: Arc<AtomicBool>,
}

impl UpdateService {
    pub fn new(rt: Handle, ui: Weak<AppWindow>) -> Self {
        Self {
            rt,
            ui,
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(30))
                .user_agent(format!("ISL/{VERSION}"))
                .build()
                .unwrap_or_default(),
            current: parse_version(VERSION),
            release: Arc::new(Mutex::new(None)),
            busy: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Hooks the buttons of the update banner and the settings up.
    pub fn attach(&self, window: &AppWindow) {
        let updater = window.global::<Updater>();

        let this = self.clone();
        updater.on_check(move || this.check(true));

        let this = self.clone();
        updater.on_install(move || this.install());
    }

    /// Looks for an update a few seconds after start-up and then every few
    /// hours, quietly: only a newer version is reported.
    pub fn start(&self) {
        if self.current.is_none() {
            tracing::info!("Development build, not checking for updates");
            return;
        }
        let this = self.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(FIRST_CHECK_DELAY).await;
            loop {
                this.run_check(false).await;
                tokio::time::sleep(CHECK_INTERVAL).await;
            }
        });
    }

    fn check(&self, manual: bool) {
        let this = self.clone();
        self.rt.spawn(async move { this.run_check(manual).await });
    }

    /// `manual` is true when the person asked, so that "up to date" and
    /// failures are shown too.
    async fn run_check(&self, manual: bool) {
        let Some(current) = self.current else {
            if manual {
                self.show(
                    STATE_FAILED,
                    "This is a development build, it does not update itself.",
                );
            }
            return;
        };
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        if manual {
            self.show(STATE_CHECKING, "");
        }

        match fetch_latest(&self.http).await {
            Ok(release) if release.version > current => {
                tracing::info!("ISL {} is available", release.label);
                let label = release.label.clone();
                *self.release.lock().unwrap_or_else(|e| e.into_inner()) = Some(release);
                self.show_available(label);
            }
            Ok(_) => {
                if manual {
                    self.show(STATE_UP_TO_DATE, "");
                }
            }
            Err(message) => {
                tracing::warn!("Update check failed: {message}");
                if manual {
                    self.show(STATE_FAILED, message);
                }
            }
        }
        self.busy.store(false, Ordering::SeqCst);
    }

    fn install(&self) {
        let release = self
            .release
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(release) = release else {
            return;
        };
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        self.rt.spawn(async move {
            if let Err(message) = this.download_and_run(&release).await {
                tracing::error!("Update failed: {message}");
                this.show(STATE_FAILED, message);
            }
            this.busy.store(false, Ordering::SeqCst);
        });
    }

    async fn download_and_run(&self, release: &Release) -> Result<(), String> {
        let page = release_page();
        let (Some(installer), Some(checksum)) = (&release.installer, &release.checksum)
        else {
            let _ = open::that(&page);
            return Err(
                "This release has no installer for Windows. Opened the release page instead."
                    .to_string(),
            );
        };
        if !cfg!(windows) {
            let _ = open::that(&page);
            self.show_available(release.label.clone());
            return Ok(());
        }

        let file_name = Path::new(&installer.name)
            .file_name()
            .ok_or("The installer has an invalid name.")?;
        let expected = parse_checksum(&self.download_text(&checksum.url).await?)
            .ok_or("The checksum file of the release is not valid.")?;

        self.show(STATE_DOWNLOADING, "");
        let folder = std::env::temp_dir().join("isl-update");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder)
            .map_err(|e| format!("Could not create a temporary folder: {e}"))?;
        let path = folder.join(file_name);

        let actual = self.download_file(&installer.url, &path).await?;
        if actual != expected {
            let _ = std::fs::remove_file(&path);
            return Err("The download is damaged (wrong checksum). Try again later.".to_string());
        }

        launch_installer(&path)?;
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
        Ok(())
    }

    async fn download_text(&self, url: &str) -> Result<String, String> {
        self.http
            .get(url)
            .send()
            .await
            .and_then(|response| response.error_for_status())
            .map_err(|e| format!("Could not download the checksum: {e}"))?
            .text()
            .await
            .map_err(|e| format!("Could not read the checksum: {e}"))
    }

    /// Saves `url` to `path`, reports the progress and returns the SHA-256
    /// of what was saved.
    async fn download_file(&self, url: &str, path: &Path) -> Result<String, String> {
        let mut response = self
            .http
            .get(url)
            .send()
            .await
            .and_then(|response| response.error_for_status())
            .map_err(|e| format!("Could not download the update: {e}"))?;
        let total = response.content_length().filter(|total| *total > 0);

        let mut file = std::fs::File::create(path)
            .map_err(|e| format!("Could not save the update: {e}"))?;
        let mut hasher = Sha256::new();
        let mut received: u64 = 0;
        let mut shown = -1;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("The download was interrupted: {e}"))?
        {
            file.write_all(&chunk)
                .map_err(|e| format!("Could not save the update: {e}"))?;
            hasher.update(&chunk);
            received += chunk.len() as u64;
            if let Some(total) = total {
                let percent = (received * 100 / total).min(100) as i32;
                if percent != shown {
                    shown = percent;
                    self.show_progress(percent as f32 / 100.0);
                }
            }
        }
        file.flush()
            .map_err(|e| format!("Could not save the update: {e}"))?;

        let digest = hasher.finalize();
        Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    fn show(&self, state: i32, message: impl Into<String>) {
        let message = message.into();
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            let updater = ui.global::<Updater>();
            updater.set_state(state);
            updater.set_message(message.into());
            if state == STATE_DOWNLOADING {
                updater.set_progress(0.0);
            }
            if state == STATE_DOWNLOADING || state == STATE_FAILED {
                updater.set_banner_hidden(false);
            }
        });
    }

    /// A version that can be installed. The banner comes back only for a
    /// version the person has not dismissed yet.
    fn show_available(&self, label: String) {
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            let updater = ui.global::<Updater>();
            if updater.get_latest().as_str() != label {
                updater.set_banner_hidden(false);
            }
            updater.set_latest(label.into());
            updater.set_message("".into());
            updater.set_state(STATE_AVAILABLE);
        });
    }

    fn show_progress(&self, progress: f32) {
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            ui.global::<Updater>().set_progress(progress);
        });
    }
}

async fn fetch_latest(http: &reqwest::Client) -> Result<Release, String> {
    let response = http
        .get(format!(
            "https://api.github.com/repos/{REPOSITORY}/releases/latest"
        ))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Could not reach GitHub: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("GitHub answered {}.", response.status()));
    }
    let json: serde_json::Value = response
        .json()
        .await
        .map_err(|e| format!("GitHub sent something unexpected: {e}"))?;
    parse_release(&json).ok_or_else(|| "The latest release has an unexpected format.".to_string())
}

/// Starts the installer and returns at once. It asks Windows to close ISL,
/// replaces the files and opens ISL again. The shortcut on the desktop is
/// left as the person has it.
fn launch_installer(path: &Path) -> Result<(), String> {
    std::process::Command::new(path)
        .args([
            "/SILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/CLOSEAPPLICATIONS",
            "/MERGETASKS=!desktopicon",
        ])
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start the installer: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions() {
        assert_eq!(parse_version("26.12.16.1"), Some([26, 12, 16, 1]));
        assert_eq!(parse_version("v26.12.04.3"), Some([26, 12, 4, 3]));
        assert_eq!(parse_version("0.0.0-local"), None);
        assert_eq!(parse_version("26.12.16"), None);
        assert_eq!(parse_version("26.12.16.1.5"), None);
        assert!(parse_version("26.12.16.10") > parse_version("26.12.16.9"));
        assert!(parse_version("27.01.01.1") > parse_version("26.12.31.9"));
    }

    #[test]
    fn checksum_files() {
        let hash = "a".repeat(64);
        assert_eq!(
            parse_checksum(&format!("{}  isl-setup.exe\n", hash.to_uppercase())),
            Some(hash)
        );
        assert_eq!(parse_checksum("not a hash"), None);
        assert_eq!(parse_checksum(""), None);
    }

    #[test]
    fn release_with_installer() {
        let release = parse_release(&json!({
            "tag_name": "v26.12.16.1",
            "assets": [
                {
                    "name": "isl-26.12.16.1-windows-x64.zip",
                    "browser_download_url": "https://github.com/o/r/releases/download/v26.12.16.1/isl-26.12.16.1-windows-x64.zip"
                },
                {
                    "name": "isl-26.12.16.1-windows-x64-setup.exe",
                    "browser_download_url": "https://github.com/o/r/releases/download/v26.12.16.1/isl-26.12.16.1-windows-x64-setup.exe"
                },
                {
                    "name": "isl-26.12.16.1-windows-x64-setup.exe.sha256",
                    "browser_download_url": "https://github.com/o/r/releases/download/v26.12.16.1/isl-26.12.16.1-windows-x64-setup.exe.sha256"
                }
            ]
        }))
        .expect("a release");
        assert_eq!(release.version, [26, 12, 16, 1]);
        assert_eq!(release.label, "26.12.16.1");
        assert_eq!(
            release.installer.expect("installer").name,
            "isl-26.12.16.1-windows-x64-setup.exe"
        );
        assert_eq!(
            release.checksum.expect("checksum").name,
            "isl-26.12.16.1-windows-x64-setup.exe.sha256"
        );
    }

    #[test]
    fn downloads_must_come_from_github() {
        let release = parse_release(&json!({
            "tag_name": "v26.12.16.1",
            "assets": [{
                "name": "isl-26.12.16.1-windows-x64-setup.exe",
                "browser_download_url": "https://example.com/setup.exe"
            }]
        }))
        .expect("a release");
        assert_eq!(release.installer, None);
    }

    #[test]
    fn releases_without_a_version_are_ignored() {
        assert_eq!(parse_release(&json!({ "tag_name": "nightly", "assets": [] })), None);
    }
}
