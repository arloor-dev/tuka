//! GitHub Releases auto-check and auto-install updater for Tuka Desktop.
//!
//! `arloor-dev/tuka` publishes Android (`vX.Y.Z+android.code.N`), Windows (`vX.Y.Z+windows`), and
//! macOS (`vX.Y.Z+macos`) from the same SemVer in `desktop/Cargo.toml`. Legacy tags (`vX.Y.Z+code.N`,
//! `Windows-v*`, `macos-v*`) are still recognized. Desktop update checks query
//! `/repos/arloor-dev/tuka/releases?per_page=100` and select the highest SemVer matching the current
//! platform metadata and CPU architecture.

use anyhow::{Context, Result, anyhow};
use semver::{BuildMetadata, Version};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_RELEASES_API_URL: &str = "https://api.github.com/repos/arloor-dev/tuka/releases";
pub const GITHUB_RELEASES_WEB_URL: &str = "https://github.com/arloor-dev/tuka/releases";

const AUTO_CHECK_STARTUP_DELAY: Duration = Duration::from_secs(15);
const AUTO_CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const API_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(120);
const ERROR_MARKER_FILENAME: &str = "last-install-error.txt";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Alpha,
}

impl UpdateChannel {
    pub fn from_version(version: &Version) -> Option<Self> {
        if version.pre.is_empty() {
            return Some(Self::Stable);
        }
        let n = version.pre.as_str().strip_prefix("alpha.")?;
        (!n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit())).then_some(Self::Alpha)
    }

    pub fn installed() -> Self {
        Version::parse(CURRENT_VERSION)
            .ok()
            .as_ref()
            .and_then(Self::from_version)
            .unwrap_or_default()
    }

    fn accepts(self, version: &Version) -> bool {
        match Self::from_version(version) {
            Some(Self::Stable) => true,
            Some(Self::Alpha) => self == Self::Alpha,
            None => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadSource {
    #[default]
    Auto,
    GhProxy,
    GhFast,
    Direct,
}

impl DownloadSource {
    const ROUTES: [Self; 3] = [Self::GhProxy, Self::GhFast, Self::Direct];

    pub fn options() -> impl Iterator<Item = Self> {
        std::iter::once(Self::Auto).chain(Self::ROUTES)
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::GhProxy => "gh_proxy",
            Self::GhFast => "gh_fast",
            Self::Direct => "direct",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动加速",
            Self::GhProxy => "gh-proxy.org",
            Self::GhFast => "ghfast.top",
            Self::Direct => "GitHub 直连",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Auto => "依次尝试加速代理，失败后回退 GitHub 直连；安装包均校验 SHA-256。",
            Self::GhProxy => "仅通过 gh-proxy.org 下载更新，不自动回退直连；安装包仍校验 SHA-256。",
            Self::GhFast => "仅通过 ghfast.top 下载更新，不自动回退直连；安装包仍校验 SHA-256。",
            Self::Direct => "直接从 GitHub Releases 下载更新包，不经过第三方代理。",
        }
    }

    fn mirror_host(self) -> Option<&'static str> {
        match self {
            Self::GhProxy => Some("gh-proxy.org"),
            Self::GhFast => Some("ghfast.top"),
            Self::Auto | Self::Direct => None,
        }
    }

    fn candidates(self, api_url: &str, asset_url: &str) -> Vec<(Self, String)> {
        // Never forward custom feeds, signed URLs or credentials to public mirrors.
        if api_url != GITHUB_RELEASES_API_URL
            || !asset_url.starts_with("https://github.com/arloor-dev/tuka/releases/download/")
            || asset_url.contains(['?', '#'])
        {
            return vec![(Self::Direct, asset_url.to_owned())];
        }
        Self::ROUTES
            .into_iter()
            .filter(|&source| self == Self::Auto || self == source)
            .map(|source| {
                let url = match source.mirror_host() {
                    Some(host) => format!("https://{host}/{asset_url}"),
                    None => asset_url.to_owned(),
                };
                (source, url)
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum PlatformKind {
    WindowsX64,
    WindowsArm64,
    MacOsArm64,
    MacOsX64,
    Unsupported,
}

impl PlatformKind {
    pub fn current() -> Self {
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            Self::WindowsX64
        }
        #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
        {
            Self::WindowsArm64
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            Self::MacOsArm64
        }
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        {
            Self::MacOsX64
        }
        #[cfg(not(any(
            all(target_os = "windows", target_arch = "x86_64"),
            all(target_os = "windows", target_arch = "aarch64"),
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "macos", target_arch = "x86_64"),
        )))]
        {
            Self::Unsupported
        }
    }

    pub fn tag_prefix_lowercase(self) -> Option<&'static str> {
        match self {
            Self::WindowsX64 | Self::WindowsArm64 => Some("windows-v"),
            Self::MacOsArm64 | Self::MacOsX64 => Some("macos-v"),
            Self::Unsupported => None,
        }
    }

    pub fn release_build_metadata(self) -> Option<&'static str> {
        match self {
            Self::WindowsX64 | Self::WindowsArm64 => Some("windows"),
            Self::MacOsArm64 | Self::MacOsX64 => Some("macos"),
            Self::Unsupported => None,
        }
    }

    #[allow(dead_code)]
    pub fn display_name(self) -> &'static str {
        match self {
            Self::WindowsX64 => "Windows (x64)",
            Self::WindowsArm64 => "Windows (arm64)",
            Self::MacOsArm64 => "macOS (Apple Silicon)",
            Self::MacOsX64 => "macOS (Intel)",
            Self::Unsupported => "Unsupported",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallTarget {
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    WindowsDir {
        install_dir: PathBuf,
        exe_path: PathBuf,
    },
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    MacAppBundle {
        app_bundle: PathBuf,
        exe_path: PathBuf,
    },
    Unsupported {
        reason: String,
    },
}

impl InstallTarget {
    pub fn can_auto_install(&self) -> bool {
        !matches!(self, Self::Unsupported { .. })
    }

    pub fn unsupported_reason(&self) -> Option<&str> {
        match self {
            Self::Unsupported { reason } => Some(reason.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub title: String,
    pub notes: String,
    pub html_url: String,
    pub published_at: String,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
    pub expected_sha256: Option<String>,
    pub sha256sums_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdatePhase {
    Idle,
    Checking,
    UpToDate,
    Available {
        release: UpdateReleaseInfo,
    },
    Downloading {
        release: UpdateReleaseInfo,
        source: DownloadSource,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    ReadyToInstall {
        release: UpdateReleaseInfo,
        downloaded_path: PathBuf,
    },
    Installing {
        release: UpdateReleaseInfo,
    },
    Error {
        message: String,
        release: Option<UpdateReleaseInfo>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSnapshot {
    pub current_version: String,
    pub can_auto_install: bool,
    pub install_unsupported_reason: Option<String>,
    pub macos_quarantine_fix_command: Option<String>,
    pub phase: UpdatePhase,
    pub last_checked_at_unix: Option<i64>,
    pub previous_install_error: Option<String>,
}

impl UpdateSnapshot {
    pub fn available_release(&self) -> Option<&UpdateReleaseInfo> {
        match &self.phase {
            UpdatePhase::Available { release }
            | UpdatePhase::Downloading { release, .. }
            | UpdatePhase::ReadyToInstall { release, .. }
            | UpdatePhase::Installing { release } => Some(release),
            UpdatePhase::Error { release, .. } => release.as_ref(),
            UpdatePhase::Idle | UpdatePhase::Checking | UpdatePhase::UpToDate => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.phase,
            UpdatePhase::Checking | UpdatePhase::Downloading { .. } | UpdatePhase::Installing { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSettings {
    pub channel: UpdateChannel,
    pub auto_check: bool,
    pub auto_download: bool,
    pub download_source: DownloadSource,
    pub skipped_version: Option<String>,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            channel: UpdateChannel::Stable,
            auto_check: true,
            auto_download: true,
            download_source: DownloadSource::default(),
            skipped_version: None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

struct UpdaterState {
    settings: UpdateSettings,
    // A subscription is a cancellation token even for rapid Stable → Alpha → Stable changes.
    epoch: watch::Sender<u64>,
    cached: Option<(String, Option<UpdateReleaseInfo>)>,
    check_in_flight: bool,
    download_in_flight: bool,
    last_checked_at_unix: Option<i64>,
    previous_install_error: Option<String>,
}

struct UpdaterInner {
    rt: tokio::runtime::Handle,
    releases_api_url: String,
    current_version: Version,
    platform: PlatformKind,
    install_target: InstallTarget,
    updates_dir: PathBuf,
    api_client: crate::system_proxy::DynamicClient,
    download_client: crate::system_proxy::DynamicClient,
    mirror_client: crate::system_proxy::DynamicClient,
    state: Mutex<UpdaterState>,
    tx: watch::Sender<UpdateSnapshot>,
    rx: watch::Receiver<UpdateSnapshot>,
}

/// Process-level update manager that survives main-window close-to-tray destruction.
#[derive(Clone)]
pub struct UpdateManager {
    inner: Arc<UpdaterInner>,
}

impl UpdateManager {
    pub fn new(
        rt: tokio::runtime::Handle,
        data_dir: PathBuf,
        initial_settings: UpdateSettings,
    ) -> Self {
        let releases_api_url = std::env::var("TUKA_UPDATE_RELEASES_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| GITHUB_RELEASES_API_URL.to_string());
        let current_version = Version::parse(CURRENT_VERSION).unwrap_or_else(|_| Version::new(0, 1, 0));
        let platform = PlatformKind::current();
        let install_target = detect_current_install_target(platform);
        Self::with_config(
            rt,
            releases_api_url,
            current_version,
            platform,
            install_target,
            data_dir.join("updates"),
            initial_settings,
        )
    }

    pub(crate) fn with_config(
        rt: tokio::runtime::Handle,
        releases_api_url: String,
        current_version: Version,
        platform: PlatformKind,
        install_target: InstallTarget,
        updates_dir: PathBuf,
        initial_settings: UpdateSettings,
    ) -> Self {
        let previous_install_error = consume_previous_install_error(&updates_dir);
        cleanup_obsolete_cached_updates(&updates_dir, &current_version);

        let initial_snapshot = UpdateSnapshot {
            current_version: current_version.to_string(),
            can_auto_install: install_target.can_auto_install(),
            install_unsupported_reason: install_target.unsupported_reason().map(str::to_string),
            macos_quarantine_fix_command: macos_quarantine_fix_command_for_target(
                platform,
                &install_target,
            ),
            phase: UpdatePhase::Idle,
            last_checked_at_unix: None,
            previous_install_error: previous_install_error.clone(),
        };
        let (tx, rx) = watch::channel(initial_snapshot);

        Self {
            inner: Arc::new(UpdaterInner {
                rt,
                releases_api_url,
                current_version,
                platform,
                install_target,
                updates_dir,
                api_client: Default::default(),
                download_client: Default::default(),
                mirror_client: Default::default(),
                state: Mutex::new(UpdaterState {
                    settings: initial_settings,
                    epoch: watch::channel(0).0,
                    cached: None,
                    check_in_flight: false,
                    download_in_flight: false,
                    last_checked_at_unix: None,
                    previous_install_error,
                }),
                tx,
                rx,
            }),
        }
    }

    pub fn snapshot(&self) -> UpdateSnapshot {
        self.inner.rx.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<UpdateSnapshot> {
        self.inner.rx.clone()
    }

    pub fn update_settings(&self, settings: UpdateSettings) -> bool {
        let mut guard = self.inner.state.lock().unwrap();
        let changed = guard.settings.channel != settings.channel;
        if changed && matches!(self.snapshot().phase, UpdatePhase::Installing { .. }) {
            return false;
        }
        guard.settings = settings;
        if changed {
            guard.epoch.send_modify(|n| *n += 1);
            guard.cached = None;
            guard.check_in_flight = false;
            guard.download_in_flight = false;
            guard.last_checked_at_unix = None;
            self.publish(&guard, UpdatePhase::Idle);
            drop(guard);
            self.trigger_manual_check();
        }
        true
    }

    pub fn clear_previous_install_error(&self) {
        let mut guard = self.inner.state.lock().unwrap();
        guard.previous_install_error = None;
        self.publish(&guard, self.snapshot().phase);
    }

    fn validate_target(&self, state: &UpdaterState, release: &UpdateReleaseInfo) -> Result<()> {
        let version = Version::parse(&release.version)?;
        if !state.settings.channel.accepts(&version)
            || !version.cmp_precedence(&self.inner.current_version).is_gt()
        {
            return Err(anyhow!("该版本不适用于当前更新通道"));
        }
        Ok(())
    }

    /// Spawns the process-level background auto-check timer loop.
    pub fn spawn_background_loop(&self) -> tokio::task::JoinHandle<()> {
        let manager = self.clone();
        self.inner.rt.spawn(async move {
            tokio::time::sleep(AUTO_CHECK_STARTUP_DELAY).await;
            loop {
                let should_check = manager.inner.state.lock().unwrap().settings.auto_check;
                if should_check {
                    manager.run_check_async(true).await;
                }
                tokio::time::sleep(AUTO_CHECK_INTERVAL).await;
            }
        })
    }

    /// Triggers an immediate manual update check in the background runtime.
    pub fn trigger_manual_check(&self) {
        let manager = self.clone();
        self.inner.rt.spawn(async move {
            manager.run_check_async(false).await;
        });
    }

    /// Triggers downloading the specified release in the background runtime.
    pub fn trigger_download(&self, release: UpdateReleaseInfo) {
        let manager = self.clone();
        self.inner.rt.spawn(async move {
            let _ = manager.run_download_async(release).await;
        });
    }

    /// Downloads the release (or reuses a verified cached file) and spawns the platform installer.
    /// Returns `Ok(())` once the detached installer process is running and the caller should quit.
    pub async fn download_and_launch_installer(&self, release: UpdateReleaseInfo) -> Result<()> {
        let downloaded_path = match self.snapshot().phase {
            UpdatePhase::ReadyToInstall {
                release: ready_rel,
                downloaded_path,
            } if ready_rel.tag_name == release.tag_name && downloaded_path.is_file() => {
                downloaded_path
            }
            _ => self.run_download_async(release.clone()).await?,
        };
        self.launch_installer_for_path(release, downloaded_path)
            .await
    }

    /// Launches the platform installer for an already-downloaded update package.
    /// Returns `Ok(())` once the detached installer process is running and the caller should quit.
    pub async fn launch_installer_for_path(
        &self,
        release: UpdateReleaseInfo,
        downloaded_path: PathBuf,
    ) -> Result<()> {
        let epoch = {
            let state = self.inner.state.lock().unwrap();
            self.validate_target(&state, &release)?;
            *state.epoch.borrow()
        };
        if !self.inner.install_target.can_auto_install() {
            let reason = self
                .inner
                .install_target
                .unsupported_reason()
                .unwrap_or("当前环境不支持应用内自动安装")
                .to_string();
            self.set_phase(
                epoch,
                UpdatePhase::Error {
                    message: reason.clone(),
                    release: Some(release),
                },
            );
            return Err(anyhow!(reason));
        }

        // Verify SHA-256 right before spawning the installer so a corrupted or modified file
        // on disk is never executed.
        let expected_sha = self
            .resolve_expected_sha256(&release)
            .await
            .context("校验安装包签名摘要失败")?;
        let verify_path = downloaded_path.clone();
        let actual_sha = tokio::task::spawn_blocking(move || compute_file_sha256(&verify_path))
            .await
            .context("等待 SHA-256 校验线程失败")??;
        if actual_sha != expected_sha {
            let _ = std::fs::remove_file(&downloaded_path);
            let msg = format!(
                "安装包 SHA-256 校验不匹配（预期 {}…，实际 {}…），已删除损坏文件，请重新下载。",
                &expected_sha[..12.min(expected_sha.len())],
                &actual_sha[..12.min(actual_sha.len())],
            );
            self.set_phase(
                epoch,
                UpdatePhase::Error {
                    message: msg.clone(),
                    release: Some(release),
                },
            );
            return Err(anyhow!(msg));
        }

        if !self.set_phase(
            epoch,
            UpdatePhase::Installing {
                release: release.clone(),
            },
        ) {
            return Err(anyhow!("更新通道已切换，已取消安装"));
        }

        let target = self.inner.install_target.clone();
        let updates_dir = self.inner.updates_dir.clone();
        let tag = release.tag_name.clone();
        let result = tokio::task::spawn_blocking(move || {
            spawn_platform_installer(&target, &updates_dir, &tag, &downloaded_path)
        })
        .await
        .context("等待安装器启动线程失败")?;

        if let Err(err) = result {
            let msg = format!("启动自动安装失败：{err}");
            self.set_phase(
                epoch,
                UpdatePhase::Error {
                    message: msg.clone(),
                    release: Some(release),
                },
            );
            return Err(anyhow!(msg));
        }

        Ok(())
    }

    pub(crate) async fn run_check_async(&self, is_background: bool) {
        let (channel, epoch, mut cancel, cached, prev_phase) = {
            let mut guard = self.inner.state.lock().unwrap();
            let prev = self.snapshot().phase;
            if guard.check_in_flight
                || guard.download_in_flight
                || matches!(prev, UpdatePhase::Installing { .. })
            {
                return;
            }
            guard.check_in_flight = true;
            if !is_background || matches!(prev, UpdatePhase::Idle | UpdatePhase::UpToDate) {
                self.publish(&guard, UpdatePhase::Checking);
            }
            (
                guard.settings.channel,
                *guard.epoch.borrow(),
                guard.epoch.subscribe(),
                guard.cached.clone(),
                prev,
            )
        };
        let outcome = tokio::select! {
            _ = cancel.changed() => return,
            result = self.fetch_latest_platform_release(channel, cached) => result,
        };
        let now = unix_now();
        let auto_download_release = {
            let mut guard = self.inner.state.lock().unwrap();
            if *guard.epoch.borrow() != epoch {
                return;
            }
            guard.check_in_flight = false;
            if matches!(self.snapshot().phase, UpdatePhase::Installing { .. }) {
                return;
            }
            let outcome = outcome.map(|(etag, release)| {
                guard.cached = etag.map(|tag| (tag, release.clone()));
                release
            });
            let (download, phase) = match outcome {
                Ok(Some(release)) => {
                    guard.last_checked_at_unix = Some(now);
                    let skipped = guard
                        .settings
                        .skipped_version
                        .as_deref()
                        .is_some_and(|v| v == release.version);
                    let already_ready = matches!(
                        &prev_phase,
                        UpdatePhase::ReadyToInstall {
                            release: prev_rel,
                            downloaded_path,
                        } if prev_rel.tag_name == release.tag_name && downloaded_path.is_file()
                    );
                    if already_ready {
                        (None, prev_phase)
                    } else if self.inner.install_target.can_auto_install()
                        && guard.settings.auto_download
                        && !(is_background && skipped)
                    {
                        (
                            Some(release.clone()),
                            UpdatePhase::Available { release },
                        )
                    } else {
                        (None, UpdatePhase::Available { release })
                    }
                }
                Ok(None) => {
                    guard.last_checked_at_unix = Some(now);
                    (None, UpdatePhase::UpToDate)
                }
                Err(err) => {
                    tracing::warn!(error = %err, is_background, "desktop update check failed");
                    if is_background {
                        // Do not disturb the user with transient network errors during background checks.
                        let restored = match prev_phase {
                            UpdatePhase::Checking => UpdatePhase::Idle,
                            other => other,
                        };
                        (None, restored)
                    } else {
                        let prev_release = match prev_phase {
                            UpdatePhase::Available { release }
                            | UpdatePhase::ReadyToInstall { release, .. } => Some(release),
                            _ => None,
                        };
                        (
                            None,
                            UpdatePhase::Error {
                                message: format!("检查更新失败：{err}"),
                                release: prev_release,
                            },
                        )
                    }
                }
            };
            self.publish(&guard, phase);
            download
        };

        if let Some(release) = auto_download_release {
            let _ = self.download_for_epoch(release, epoch).await;
        }
    }

    pub(crate) async fn run_download_async(&self, release: UpdateReleaseInfo) -> Result<PathBuf> {
        let epoch = *self.inner.state.lock().unwrap().epoch.borrow();
        self.download_for_epoch(release, epoch).await
    }

    async fn download_for_epoch(&self, release: UpdateReleaseInfo, epoch: u64) -> Result<PathBuf> {
        let mut cancel = {
            let mut guard = self.inner.state.lock().unwrap();
            self.validate_target(&guard, &release)?;
            if *guard.epoch.borrow() != epoch {
                return Err(anyhow!("更新通道已切换"));
            }
            if matches!(self.snapshot().phase, UpdatePhase::Installing { .. }) {
                return Err(anyhow!("正在安装更新"));
            }
            if guard.download_in_flight {
                return Err(anyhow!("已有更新正在下载中"));
            }
            guard.download_in_flight = true;
            guard.epoch.subscribe()
        };
        let result = tokio::select! {
            _ = cancel.changed() => return Err(anyhow!("更新通道已切换，已取消下载")),
            result = self.download_and_verify_inner(&release, epoch) => result,
        };
        let mut guard = self.inner.state.lock().unwrap();
        if *guard.epoch.borrow() != epoch {
            return Err(anyhow!("更新通道已切换"));
        }
        guard.download_in_flight = false;
        let phase = match &result {
            Ok(path) => UpdatePhase::ReadyToInstall {
                release,
                downloaded_path: path.clone(),
            },
            Err(err) => {
                tracing::warn!(error = %err, version = %release.version, "desktop update download failed");
                UpdatePhase::Error {
                    message: format!("下载更新失败：{err}"),
                    release: Some(release),
                }
            }
        };
        self.publish(&guard, phase);
        result
    }

    async fn download_and_verify_inner(
        &self,
        release: &UpdateReleaseInfo,
        epoch: u64,
    ) -> Result<PathBuf> {
        validate_download_url(&release.asset_url, &self.inner.releases_api_url)?;
        let expected_sha = self.resolve_expected_sha256(release).await?;
        let final_path = cached_asset_path(&self.inner.updates_dir, release);
        if let Some(parent) = final_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建更新缓存目录失败: {}", parent.display()))?;
        }
        if final_path.is_file() {
            let check_path = final_path.clone();
            if let Ok(Ok(existing_sha)) =
                tokio::task::spawn_blocking(move || compute_file_sha256(&check_path)).await
                && existing_sha == expected_sha
            {
                return Ok(final_path);
            }
            let _ = std::fs::remove_file(&final_path);
        }

        let source = self.inner.state.lock().unwrap().settings.download_source;
        let candidates = source.candidates(&self.inner.releases_api_url, &release.asset_url);
        self.download_from_sources(epoch, release, &expected_sha, &final_path, candidates)
            .await?;
        Ok(final_path)
    }

    async fn download_from_sources(
        &self,
        epoch: u64,
        release: &UpdateReleaseInfo,
        expected_sha: &str,
        final_path: &Path,
        candidates: Vec<(DownloadSource, String)>,
    ) -> Result<()> {
        let mut failures = Vec::new();
        for (source, url) in candidates {
            match self
                .download_package(epoch, release, expected_sha, final_path, source, &url)
                .await
            {
                Ok(()) => return Ok(()),
                Err(err) if err.is::<std::io::Error>() => return Err(err),
                Err(err) => {
                    tracing::warn!(source = source.label(), error = %err, "update source failed");
                    failures.push(format!("{}：{err}", source.label()));
                }
            }
        }
        Err(anyhow!("{}", failures.join("；")))
    }

    async fn download_package(
        &self,
        epoch: u64,
        release: &UpdateReleaseInfo,
        expected_sha: &str,
        final_path: &Path,
        source: DownloadSource,
        url: &str,
    ) -> Result<()> {
        self.set_phase(
            epoch,
            UpdatePhase::Downloading {
                release: release.clone(),
                source,
                downloaded_bytes: 0,
                total_bytes: (release.asset_size > 0).then_some(release.asset_size),
            },
        );

        // Only GitHub needs redirects to its release assets CDN. Do not let
        // third-party mirrors redirect the updater to arbitrary destinations.
        let direct = source == DownloadSource::Direct;
        let pool = if direct {
            &self.inner.download_client
        } else {
            &self.inner.mirror_client
        };
        let mut resp = pool
            .get(url, || {
                let builder = reqwest::Client::builder()
                    .user_agent(format!("TukaDesktop/{}", self.inner.current_version))
                    .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
                    .read_timeout(DOWNLOAD_READ_TIMEOUT)
                    .timeout(DOWNLOAD_TIMEOUT);
                if direct {
                    builder
                } else {
                    builder.redirect(reqwest::redirect::Policy::none())
                }
            })
            .await?
            .get(url)
            .send()
            .await
            .context("请求下载安装包失败")?;
        let status = resp.status();
        if status != reqwest::StatusCode::OK {
            return Err(anyhow!("下载服务器返回 HTTP {}", status.as_u16()));
        }

        if release.asset_size > 0 && resp.content_length().is_some_and(|n| n != release.asset_size)
        {
            return Err(anyhow!("安装包大小与发布信息不符"));
        }
        let total_bytes = resp
            .content_length()
            .or_else(|| (release.asset_size > 0).then_some(release.asset_size));
        let part_path = final_path.with_extension(format!(
            "{}.{epoch}.part",
            final_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("bin")
        ));
        // Dropping a cancelled download must clean up the partial file, too.
        struct PartialFile<'a>(&'a Path);
        impl Drop for PartialFile<'_> {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(self.0);
            }
        }
        let _cleanup = PartialFile(&part_path);
        let mut file = std::fs::File::create(&part_path)
            .with_context(|| format!("创建临时下载文件失败: {}", part_path.display()))?;
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut last_emit = Instant::now();

        let download_result: Result<()> = async {
            while let Some(chunk) = resp.chunk().await.context("读取安装包数据流失败")? {
                downloaded = downloaded.saturating_add(chunk.len() as u64);
                if total_bytes.is_some_and(|total| downloaded > total) {
                    return Err(anyhow!("安装包超出预期大小"));
                }
                file.write_all(&chunk).context("写入安装包临时文件失败")?;
                hasher.update(&chunk);

                if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL
                    || total_bytes.is_some_and(|total| downloaded >= total)
                {
                    last_emit = Instant::now();
                    self.set_phase(
                        epoch,
                        UpdatePhase::Downloading {
                            release: release.clone(),
                            source,
                            downloaded_bytes: downloaded,
                            total_bytes,
                        },
                    );
                }
            }
            if total_bytes.is_some_and(|total| downloaded != total) {
                return Err(anyhow!("安装包下载不完整"));
            }
            file.flush().context("刷新安装包临时文件失败")?;
            Ok(())
        }
        .await;

        drop(file);

        download_result?;

        let actual_sha = hex_lower(&hasher.finalize());
        if actual_sha != expected_sha {
            return Err(anyhow!(
                "安装包 SHA-256 校验失败（预期 {}…，实际 {}…）",
                &expected_sha[..12.min(expected_sha.len())],
                &actual_sha[..12.min(actual_sha.len())],
            ));
        }

        std::fs::rename(&part_path, final_path).with_context(|| {
            format!(
                "移动已校验安装包失败: {} -> {}",
                part_path.display(),
                final_path.display()
            )
        })?;

        Ok(())
    }

    async fn resolve_expected_sha256(&self, release: &UpdateReleaseInfo) -> Result<String> {
        let from_sums = if let Some(sums_url) = release.sha256sums_url.as_deref() {
            validate_download_url(sums_url, &self.inner.releases_api_url)?;
            let mut request = self.api_request(sums_url).await?;
            // A blocked github.com must not delay acceleration when the API
            // already provided the trusted digest. Still reject conflicting sums.
            if release.expected_sha256.is_some() {
                request = request.timeout(Duration::from_secs(5));
            }
            match request.send().await {
                Ok(resp) if resp.status().is_success() => {
                    let body = resp.text().await.unwrap_or_default();
                    parse_sha256sums(&body, &release.asset_name)
                }
                Ok(resp) => {
                    tracing::warn!(
                        status = resp.status().as_u16(),
                        url = sums_url,
                        "failed to fetch SHA256SUMS.txt"
                    );
                    None
                }
                Err(err) => {
                    tracing::warn!(error = %err, url = sums_url, "failed to fetch SHA256SUMS.txt");
                    None
                }
            }
        } else {
            None
        };

        match (release.expected_sha256.as_deref(), from_sums.as_deref()) {
            (Some(api_sha), Some(sums_sha)) => {
                if !api_sha.eq_ignore_ascii_case(sums_sha) {
                    return Err(anyhow!(
                        "GitHub API 摘要与 SHA256SUMS.txt 不一致，已中止安装"
                    ));
                }
                Ok(api_sha.to_ascii_lowercase())
            }
            (Some(api_sha), None) => Ok(api_sha.to_ascii_lowercase()),
            (None, Some(sums_sha)) => Ok(sums_sha.to_ascii_lowercase()),
            (None, None) => Err(anyhow!(
                "该发布版本缺少 SHA-256 校验信息，请前往 GitHub Releases 手动下载"
            )),
        }
    }

    async fn api_request(&self, url: &str) -> Result<reqwest::RequestBuilder> {
        let client = self
            .inner
            .api_client
            .get(url, || {
                reqwest::Client::builder()
                    .user_agent(format!("TukaDesktop/{}", self.inner.current_version))
                    .timeout(API_TIMEOUT)
            })
            .await?;
        Ok(client.get(url))
    }

    async fn fetch_latest_platform_release(
        &self,
        channel: UpdateChannel,
        cached: Option<(String, Option<UpdateReleaseInfo>)>,
    ) -> Result<(Option<String>, Option<UpdateReleaseInfo>)> {
        if self.inner.platform == PlatformKind::Unsupported {
            return Ok((None, None));
        }
        let mut etag = None;
        let mut page = 1;
        loop {
            let url = build_releases_page_url(&self.inner.releases_api_url, page);
            let mut req = self
                .api_request(&url)
                .await?
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28");
            if page == 1
                && let Some((tag, _)) = &cached
            {
                req = req.header("If-None-Match", tag);
            }
            let resp = req
                .send()
                .await
                .with_context(|| format!("连接 GitHub Releases API 失败 ({url})"))?;
            let status = resp.status();
            if page == 1
                && status == reqwest::StatusCode::NOT_MODIFIED
                && let Some((tag, info)) = cached
            {
                return Ok((Some(tag), info));
            }
            if status == reqwest::StatusCode::FORBIDDEN
                && resp
                    .headers()
                    .get("x-ratelimit-remaining")
                    .and_then(|v| v.to_str().ok())
                    == Some("0")
            {
                return Err(anyhow!("GitHub API 请求频率已达上限，请稍后再试"));
            }
            if !status.is_success() {
                return Err(anyhow!("GitHub API 返回 HTTP {}", status.as_u16()));
            }

            if page == 1 {
                etag = resp
                    .headers()
                    .get(reqwest::header::ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
            }
            let releases: Vec<GitHubRelease> = resp
                .json()
                .await
                .context("解析 GitHub Releases 响应 JSON 失败")?;
            // Versions advance monotonically per platform. Keep paging past Alpha-only
            // pages for Stable, but stop as soon as even a current/older match is found.
            if let Some((version, info)) =
                select_latest_release(&releases, channel, self.inner.platform)
            {
                let newer = version.cmp_precedence(&self.inner.current_version).is_gt();
                return Ok((etag, newer.then_some(info)));
            }
            if releases.len() < 100 {
                return Ok((etag, None));
            }
            page += 1;
        }
    }

    fn set_phase(&self, epoch: u64, phase: UpdatePhase) -> bool {
        let state = self.inner.state.lock().unwrap();
        if *state.epoch.borrow() != epoch {
            return false;
        }
        if matches!(phase, UpdatePhase::Installing { .. })
            && matches!(self.snapshot().phase, UpdatePhase::Installing { .. })
        {
            return false;
        }
        self.publish(&state, phase);
        true
    }

    fn publish(&self, state: &UpdaterState, phase: UpdatePhase) {
        self.inner.tx.send_if_modified(|snapshot| {
            if snapshot.phase == phase
                && snapshot.last_checked_at_unix == state.last_checked_at_unix
                && snapshot.previous_install_error == state.previous_install_error
            {
                return false;
            }
            snapshot.phase = phase;
            snapshot.last_checked_at_unix = state.last_checked_at_unix;
            snapshot
                .previous_install_error
                .clone_from(&state.previous_install_error);
            true
        });
    }
}

fn build_releases_page_url(base: &str, page: usize) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}per_page=100&page={page}")
}

fn select_latest_release(
    releases: &[GitHubRelease],
    channel: UpdateChannel,
    platform: PlatformKind,
) -> Option<(Version, UpdateReleaseInfo)> {
    let mut best: Option<(Version, UpdateReleaseInfo)> = None;
    for release in releases {
        if release.draft {
            continue;
        }
        let Some(version) = parse_platform_release_version(&release.tag_name, platform) else {
            continue;
        };
        let is_prerelease = !version.pre.is_empty();
        if release.prerelease != is_prerelease || !channel.accepts(&version) {
            continue;
        }
        let comparable = version_without_build(&version);
        let version_label = comparable.to_string();
        let Some(asset) = select_platform_asset(
            &release.assets,
            &version_label,
            platform,
            !release.tag_name.starts_with('v'),
        ) else {
            continue;
        };
        let sums_url = release
            .assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
            .map(|a| a.browser_download_url.clone());
        let expected_sha256 = asset
            .digest
            .as_deref()
            .and_then(parse_github_asset_digest);

        let title = release
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Tuka v{version_label}"));
        let info = UpdateReleaseInfo {
            version: version_label,
            tag_name: release.tag_name.clone(),
            title,
            notes: release.body.clone().unwrap_or_default(),
            html_url: if release.html_url.trim().is_empty() {
                GITHUB_RELEASES_WEB_URL.to_string()
            } else {
                release.html_url.clone()
            },
            published_at: release.published_at.clone().unwrap_or_default(),
            asset_name: asset.name.clone(),
            asset_url: asset.browser_download_url.clone(),
            asset_size: asset.size,
            expected_sha256,
            sha256sums_url: sums_url,
        };

        let replace = match &best {
            Some((existing, _)) => comparable > *existing,
            None => true,
        };
        if replace {
            best = Some((comparable, info));
        }
    }
    best
}

fn parse_platform_release_version(tag: &str, platform: PlatformKind) -> Option<Version> {
    let trimmed = tag.trim();
    if let Some(prefix) = platform.tag_prefix_lowercase()
        && let Some(version) = parse_legacy_prefixed_version(trimmed, prefix)
    {
        return Some(version);
    }
    parse_semver_metadata_version(trimmed, platform.release_build_metadata()?)
}

fn parse_legacy_prefixed_version(tag: &str, prefix_lowercase: &str) -> Option<Version> {
    if tag.len() <= prefix_lowercase.len() {
        return None;
    }
    let (head, tail) = tag.split_at_checked(prefix_lowercase.len())?;
    if !head.eq_ignore_ascii_case(prefix_lowercase) {
        return None;
    }
    Version::parse(tail).ok().filter(|v| v.build.is_empty())
}

fn parse_semver_metadata_version(tag: &str, expected_meta: &str) -> Option<Version> {
    let rest = tag.strip_prefix('v')?;
    let parsed = Version::parse(rest).ok().or_else(|| {
        let (core, meta) = rest.rsplit_once('_')?;
        Version::parse(&format!("{core}+{meta}")).ok()
    })?;
    if parsed.build.as_str().eq_ignore_ascii_case(expected_meta) {
        Some(parsed)
    } else {
        None
    }
}

fn version_without_build(version: &Version) -> Version {
    let mut version = version.clone();
    version.build = BuildMetadata::EMPTY;
    version
}

fn select_platform_asset<'a>(
    assets: &'a [GitHubAsset],
    version: &str,
    platform: PlatformKind,
    legacy: bool,
) -> Option<&'a GitHubAsset> {
    match platform {
        PlatformKind::WindowsX64 => {
            let exact = format!("Tuka-Setup-{version}-windows-x64.exe");
            assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(&exact))
                .or_else(|| {
                    if !legacy {
                        return None;
                    }
                    assets.iter().find(|a| {
                        let lower = a.name.to_ascii_lowercase();
                        lower.starts_with("tuka-setup-")
                            && lower.contains("-windows-x64")
                            && lower.ends_with(".exe")
                    })
                })
        }
        PlatformKind::WindowsArm64 => {
            let exact = format!("Tuka-Setup-{version}-windows-arm64.exe");
            assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(&exact))
                .or_else(|| {
                    if !legacy {
                        return None;
                    }
                    assets.iter().find(|a| {
                        let lower = a.name.to_ascii_lowercase();
                        lower.starts_with("tuka-setup-")
                            && lower.contains("-windows-arm64")
                            && lower.ends_with(".exe")
                    })
                })
        }
        PlatformKind::MacOsArm64 => {
            let exact = format!("Tuka-v{version}-macos-arm64.dmg");
            assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(&exact))
                .or_else(|| {
                    if !legacy {
                        return None;
                    }
                    assets.iter().find(|a| {
                        let lower = a.name.to_ascii_lowercase();
                        lower.ends_with("-macos-arm64.dmg")
                    })
                })
        }
        PlatformKind::MacOsX64 => {
            let exact_x86_64 = format!("Tuka-v{version}-macos-x86_64.dmg");
            let exact_x64 = format!("Tuka-v{version}-macos-x64.dmg");
            assets
                .iter()
                .find(|a| {
                    a.name.eq_ignore_ascii_case(&exact_x86_64)
                        || a.name.eq_ignore_ascii_case(&exact_x64)
                })
                .or_else(|| {
                    if !legacy {
                        return None;
                    }
                    assets.iter().find(|a| {
                        let lower = a.name.to_ascii_lowercase();
                        lower.ends_with("-macos-x86_64.dmg") || lower.ends_with("-macos-x64.dmg")
                    })
                })
        }
        PlatformKind::Unsupported => None,
    }
}

pub(crate) fn parse_github_asset_digest(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))?;
    if is_sha256_hex(hex) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

pub(crate) fn parse_sha256sums(content: &str, asset_name: &str) -> Option<String> {
    let mut case_insensitive_match = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let hash = parts.next()?.trim();
        let rest = parts.next()?.trim();
        if !is_sha256_hex(hash) || rest.is_empty() {
            continue;
        }
        let file = rest
            .trim_start_matches('*')
            .trim_start_matches("./")
            .trim_start_matches(".\\");
        let basename = Path::new(file)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(file);
        if basename == asset_name {
            return Some(hash.to_ascii_lowercase());
        }
        if basename.eq_ignore_ascii_case(asset_name) && case_insensitive_match.is_none() {
            case_insensitive_match = Some(hash.to_ascii_lowercase());
        }
    }
    case_insensitive_match
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn compute_file_sha256(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)
        .with_context(|| format!("打开文件以计算 SHA-256 失败: {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("读取文件以计算 SHA-256 失败: {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn validate_download_url(url: &str, api_base: &str) -> Result<()> {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Ok(());
    }
    let api_is_local = api_base.starts_with("http://127.0.0.1:")
        || api_base.starts_with("http://localhost:");
    if api_is_local
        && (lower.starts_with("http://127.0.0.1:") || lower.starts_with("http://localhost:"))
    {
        return Ok(());
    }
    Err(anyhow!("拒绝非 HTTPS 更新下载地址: {url}"))
}

fn sanitize_path_segment(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('.');
    if trimmed.is_empty() {
        "update".to_string()
    } else {
        trimmed.to_string()
    }
}

fn cached_asset_path(updates_dir: &Path, release: &UpdateReleaseInfo) -> PathBuf {
    updates_dir
        .join(sanitize_path_segment(&release.tag_name))
        .join(sanitize_path_segment(&release.asset_name))
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn detect_current_install_target(platform: PlatformKind) -> InstallTarget {
    let Ok(exe) = std::env::current_exe() else {
        return InstallTarget::Unsupported {
            reason: "无法确定当前 Tuka 可执行文件路径。".to_string(),
        };
    };
    let cleaned = strip_windows_verbatim_prefix(&exe);
    let allow_dev = std::env::var("TUKA_UPDATE_ALLOW_DEV_INSTALL")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    detect_install_target_from_exe(&cleaned, platform, allow_dev)
}

pub(crate) fn detect_install_target_from_exe(
    exe_path: &Path,
    platform: PlatformKind,
    allow_dev_install: bool,
) -> InstallTarget {
    match platform {
        PlatformKind::WindowsX64 | PlatformKind::WindowsArm64 => {
            let Some(install_dir) = exe_path.parent().map(Path::to_path_buf) else {
                return InstallTarget::Unsupported {
                    reason: "无法确定当前安装目录。".to_string(),
                };
            };
            if !allow_dev_install && is_cargo_dev_build_dir(&install_dir) {
                return InstallTarget::Unsupported {
                    reason: "当前运行于开发构建目录（target/debug 或 target/release），请使用正式安装包升级。".to_string(),
                };
            }
            InstallTarget::WindowsDir {
                install_dir,
                exe_path: exe_path.to_path_buf(),
            }
        }
        PlatformKind::MacOsArm64 | PlatformKind::MacOsX64 => {
            if let Some(app_bundle) = find_enclosing_macos_app_bundle(exe_path) {
                if is_translocated_macos_app_bundle(&app_bundle) {
                    return InstallTarget::Unsupported {
                        reason: "当前正从 macOS 临时隔离路径运行，请先将 Tuka.app 移入「应用程序」目录后再重新打开。".to_string(),
                    };
                }
                InstallTarget::MacAppBundle {
                    app_bundle,
                    exe_path: exe_path.to_path_buf(),
                }
            } else {
                InstallTarget::Unsupported {
                    reason: "当前未从 Tuka.app 应用包启动，请下载正式安装包手动更新。".to_string(),
                }
            }
        }
        PlatformKind::Unsupported => InstallTarget::Unsupported {
            reason: "当前操作系统暂不支持应用内自动安装更新。".to_string(),
        },
    }
}

fn is_cargo_dev_build_dir(dir: &Path) -> bool {
    if dir.join("version.txt").is_file() {
        return false;
    }
    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase());
    let parent_name = dir
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        (parent_name.as_deref(), name.as_deref()),
        (Some("target"), Some("debug" | "release"))
    )
}

fn find_enclosing_macos_app_bundle(exe_path: &Path) -> Option<PathBuf> {
    let macos_dir = exe_path.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let app_bundle = contents_dir.parent()?;
    if !app_bundle
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
    {
        return None;
    }
    if contents_dir.join("Info.plist").is_file() {
        Some(app_bundle.to_path_buf())
    } else {
        None
    }
}

fn consume_previous_install_error(updates_dir: &Path) -> Option<String> {
    let marker = updates_dir.join(ERROR_MARKER_FILENAME);
    let text = std::fs::read_to_string(&marker).ok()?;
    let _ = std::fs::remove_file(&marker);
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn cleanup_obsolete_cached_updates(updates_dir: &Path, current_version: &Version) {
    let Ok(entries) = std::fs::read_dir(updates_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().into_string().ok() else {
            continue;
        };
        let parsed = parse_platform_release_version(&name, PlatformKind::WindowsX64)
            .or_else(|| parse_platform_release_version(&name, PlatformKind::MacOsArm64));
        if let Some(ver) = parsed
            && ver <= *current_version
        {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
const WINDOWS_INSTALLER_SCRIPT: &str = r#"param(
    [int]$ParentPid,
    [string]$InstallerPath,
    [string]$InstallDir,
    [string]$RelaunchExe,
    [string]$LogPath,
    [string]$ErrorMarkerPath
)
$ErrorActionPreference = "Stop"

for ($i = 0; $i -lt 150; $i++) {
    if (-not (Get-Process -Id $ParentPid -ErrorAction SilentlyContinue)) {
        break
    }
    Start-Sleep -Milliseconds 200
}
Start-Sleep -Milliseconds 400

$cleanDir = $InstallDir.TrimEnd('\', '/')
$prefix = [System.IO.Path]::GetFullPath($cleanDir).TrimEnd('\', '/') + '\'
$targetBins = @('tuka.exe', 'tukad.exe', 'agent-browser.exe', 'win-ctl.exe', 'OpenConsole.exe', 'rg.exe')

function Get-InstallDirProcessIds([string[]]$Names) {
    $pids = New-Object System.Collections.Generic.HashSet[int]
    try {
        foreach ($p in (Get-CimInstance Win32_Process -ErrorAction Stop)) {
            $exe = $p.ExecutablePath
            if (-not $exe) { continue }
            $full = [System.IO.Path]::GetFullPath($exe)
            if (-not $full.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) { continue }
            $leaf = [System.IO.Path]::GetFileName($full).ToLowerInvariant()
            if ($Names -contains $leaf) { [void]$pids.Add([int]$p.ProcessId) }
        }
    } catch {
        $baseNames = $Names | ForEach-Object { [System.IO.Path]::GetFileNameWithoutExtension($_) }
        foreach ($p in (Get-Process -Name $baseNames -ErrorAction SilentlyContinue)) {
            $exe = $p.Path
            if (-not $exe) { continue }
            $full = [System.IO.Path]::GetFullPath($exe)
            if ($full.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) { [void]$pids.Add([int]$p.Id) }
        }
    }
    return @($pids)
}

function Stop-ProcessTreeById([int]$ProcessId) {
    if ($ProcessId -le 0 -or $ProcessId -eq $PID) { return }
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = 'SilentlyContinue'
    try {
        & taskkill.exe /T /F /PID $ProcessId 2>$null | Out-Null
        Stop-Process -Id $ProcessId -Force -ErrorAction SilentlyContinue
    } catch {
        # Ignore race when target process already exited.
    } finally {
        $ErrorActionPreference = $prevPref
    }
}

# Clean up any lingering bundled background helpers under $cleanDir (such as tukad or detached
# agent-browser daemons) so Inno Setup never hits file-in-use errors during silent updates.
try {
    for ($attempt = 0; $attempt -lt 15; $attempt++) {
        $remaining = @(Get-InstallDirProcessIds $targetBins)
        if ($remaining.Count -eq 0) { break }
        foreach ($id in $remaining) { Stop-ProcessTreeById $id }
        Start-Sleep -Milliseconds 300
    }
} catch {
    # Best-effort pre-cleanup; Inno Setup PrepareToInstall also cleans up under {app}.
}

$args = @(
    '/VERYSILENT',
    '/SUPPRESSMSGBOXES',
    '/NORESTART',
    '/NOCLOSEAPPLICATIONS',
    ('/DIR="' + $cleanDir + '"'),
    ('/LOG="' + $LogPath + '"')
)

try {
    $proc = Start-Process -FilePath $InstallerPath -ArgumentList $args -Wait -PassThru
    if ($null -eq $proc -or $proc.ExitCode -ne 0) {
        $code = if ($null -eq $proc) { 'unknown' } else { $proc.ExitCode }
        $msg = "自动安装程序退出码 $code（日志：$LogPath）"
        [System.IO.File]::WriteAllText($ErrorMarkerPath, $msg, [System.Text.UTF8Encoding]::new($false))
    }
} catch {
    $msg = "启动自动安装程序失败：$($_.Exception.Message)"
    [System.IO.File]::WriteAllText($ErrorMarkerPath, $msg, [System.Text.UTF8Encoding]::new($false))
}

if (Test-Path -LiteralPath $RelaunchExe) {
    Start-Process -FilePath $RelaunchExe -WorkingDirectory $cleanDir
}
"#;

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
const MACOS_INSTALLER_SCRIPT: &str = r#"#!/bin/sh
set -u
PARENT_PID="$1"
STAGED_APP="$2"
TARGET_APP="$3"
BACKUP_APP="$4"
CLEANUP_DIR="$5"
ERROR_MARKER="$6"
FIX_CMD="$7"
READY_ID="${8:-}"
READY_FILE="$(dirname "$ERROR_MARKER")/ready-$READY_ID"

i=0
while [ "$i" -lt 150 ]; do
  if ! kill -0 "$PARENT_PID" 2>/dev/null; then
    break
  fi
  sleep 0.2
  i=$((i + 1))
done
sleep 0.3

rm -rf "$BACKUP_APP"
if ! mv "$TARGET_APP" "$BACKUP_APP" 2>/dev/null; then
  printf '%s\n' "无法备份现有 Tuka.app，请检查应用目录写入权限" > "$ERROR_MARKER"
  open "$TARGET_APP" >/dev/null 2>&1 || true
  exit 1
fi

if ! mv "$STAGED_APP" "$TARGET_APP" 2>/dev/null; then
  rm -rf "$TARGET_APP"
  if ! ditto "$STAGED_APP" "$TARGET_APP" 2>/dev/null; then
    rm -rf "$TARGET_APP"
    mv "$BACKUP_APP" "$TARGET_APP" 2>/dev/null || true
    printf '%s\n' "替换新版本 Tuka.app 失败，已自动回滚到原版本" > "$ERROR_MARKER"
    open "$TARGET_APP" >/dev/null 2>&1 || true
    exit 1
  fi
fi

/usr/bin/xattr -dr com.apple.quarantine "$TARGET_APP" >/dev/null 2>&1 || true
touch "$TARGET_APP" 2>/dev/null || true
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$TARGET_APP" >/dev/null 2>&1 || true

TARGET_EXEC="$TARGET_APP/Contents/MacOS/tuka"
REAL_TARGET_APP="$(cd "$TARGET_APP" 2>/dev/null && pwd -P || printf '%s' "$TARGET_APP")"
REAL_TARGET_EXEC="$REAL_TARGET_APP/Contents/MacOS/tuka"

is_target_running() {
  ps -ax -o command= 2>/dev/null | awk -v a="$TARGET_EXEC" -v b="$REAL_TARGET_EXEC" '
    $0 == a || index($0, a " ") == 1 || $0 == b || index($0, b " ") == 1 { found = 1; exit }
    END { exit !found }
  '
}

rollback_and_relaunch() {
  REASON="$1"
  rm -rf "$TARGET_APP"
  mv "$BACKUP_APP" "$TARGET_APP" 2>/dev/null || true
  /usr/bin/xattr -dr com.apple.quarantine "$TARGET_APP" >/dev/null 2>&1 || true
  touch "$TARGET_APP" 2>/dev/null || true
  /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$TARGET_APP" >/dev/null 2>&1 || true
  printf '%s\n' "$REASON" > "$ERROR_MARKER"
  rm -rf "$CLEANUP_DIR"
  open "$TARGET_APP" >/dev/null 2>&1 || true
  exit 1
}

if ! open "$TARGET_APP" --args "--tuka-update=$READY_ID" >/dev/null 2>&1; then
  rollback_and_relaunch "新版本 Tuka.app 启动失败，已自动回滚到原版本。若系统拦截未公证应用，请在终端执行：${FIX_CMD}"
fi

LAUNCHED=0
j=0
while [ "$j" -lt 25 ]; do
  if is_target_running; then
    sleep 0.5
    if is_target_running; then
      LAUNCHED=1
      break
    fi
  fi
  sleep 0.2
  j=$((j + 1))
done

if [ "$LAUNCHED" -ne 1 ]; then
  rollback_and_relaunch "新版本 Tuka.app 启动超时或被系统拦截，已自动回滚到原版本。若系统拦截未公证应用，请在终端执行：${FIX_CMD}"
fi

# A locked Keychain can leave a healthy UI waiting for the user. Preserve
# the backup while waiting, and never replace an app that is still running.
if [ -n "$READY_ID" ]; then
  j=0
  while [ ! -f "$READY_FILE" ]; do
    if ! is_target_running; then
      rollback_and_relaunch "新版本在本地数据库就绪前退出，已回滚到原版本。"
    fi
    if [ "$j" -ge 600 ]; then
      printf '%s\n' "仍在等待本地数据库解锁，已保留应用备份 $BACKUP_APP" > "$ERROR_MARKER"
      exit 1
    fi
    sleep 0.5
    j=$((j + 1))
  done
  rm -f "$READY_FILE"
fi
rm -rf "$BACKUP_APP" "$CLEANUP_DIR"
if [ "${TUKA_SKIP_DOCK_REFRESH:-0}" != "1" ]; then
  if defaults read com.apple.dock persistent-apps 2>/dev/null | grep -q 'com.arloor.tuka'; then
    killall Dock >/dev/null 2>&1 || true
  fi
fi
"#;

pub fn format_macos_quarantine_fix_command(app_bundle: Option<&Path>) -> String {
    let raw_path = app_bundle
        .and_then(|p| p.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("/Applications/Tuka.app");
    format!(
        "xattr -dr com.apple.quarantine {}",
        shell_quote_posix_if_needed(raw_path)
    )
}

fn macos_quarantine_fix_command_for_target(
    platform: PlatformKind,
    install_target: &InstallTarget,
) -> Option<String> {
    if !matches!(platform, PlatformKind::MacOsArm64 | PlatformKind::MacOsX64) {
        return None;
    }
    let bundle = match install_target {
        InstallTarget::MacAppBundle { app_bundle, .. } => Some(app_bundle.as_path()),
        _ => None,
    };
    Some(format_macos_quarantine_fix_command(bundle))
}

fn is_translocated_macos_app_bundle(app_bundle: &Path) -> bool {
    app_bundle
        .components()
        .any(|component| component.as_os_str() == "AppTranslocation")
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_translocated_macos_exe_path(exe_path: &Path) -> bool {
    find_enclosing_macos_app_bundle(exe_path)
        .is_some_and(|app_bundle| is_translocated_macos_app_bundle(&app_bundle))
}

/// Returns `true` when the running macOS app was launched from a read-only
/// Gatekeeper App Translocation path (for example directly from `~/Downloads` or
/// a mounted `.dmg` instead of `/Applications`).
pub fn is_running_from_translocated_macos_app() -> bool {
    #[cfg(target_os = "macos")]
    {
        std::env::current_exe()
            .map(|exe| is_translocated_macos_exe_path(&exe))
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Best-effort: if this process is running from `Tuka.app` and Gatekeeper stamped
/// `com.apple.quarantine` on it, strip the xattr so later double-clicks work.
///
/// This cannot bypass the first Gatekeeper prompt (the app must already be allowed
/// to launch), but it covers first install after 「仍要打开 / 右键打开」 without
/// requiring the user to run `xattr` in Terminal.
#[cfg(target_os = "macos")]
pub fn maybe_clear_running_macos_app_quarantine() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(app_bundle) = find_enclosing_macos_app_bundle(&exe) else {
        return;
    };
    if clear_macos_app_quarantine_if_needed(&app_bundle) {
        let _ = std::thread::Builder::new()
            .name("tuka-macos-lsregister".into())
            .spawn(move || refresh_macos_app_bundle(&app_bundle));
    }
}

#[cfg(target_os = "macos")]
fn macos_path_has_quarantine(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn getxattr(
            path: *const std::ffi::c_char,
            name: *const std::ffi::c_char,
            value: *mut std::ffi::c_void,
            size: usize,
            position: u32,
            options: std::ffi::c_int,
        ) -> isize;
    }

    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: Both strings are NUL-terminated and a null buffer queries the size.
    unsafe {
        getxattr(
            c_path.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            0,
        ) >= 0
    }
}

#[cfg(target_os = "macos")]
fn macos_app_bundle_has_quarantine(app_bundle: &Path) -> bool {
    macos_path_has_quarantine(app_bundle)
        || [
            "Contents/MacOS/tuka",
            "Contents/MacOS/tukad",
            "Contents/MacOS/agent-browser",
            "Contents/MacOS/rg",
            "Contents/Helpers/mac-ctl",
            "Contents/XPCServices/com.arloor.tuka.credentials.xpc",
            "Contents/XPCServices/com.arloor.tuka.credentials.xpc/Contents/MacOS/tuka-credentials",
        ]
        .into_iter()
        .any(|path| macos_path_has_quarantine(&app_bundle.join(path)))
}

#[cfg(target_os = "macos")]
fn clear_macos_quarantine_xattr(path: &Path) -> bool {
    use std::process::{Command, Stdio};
    Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(target_os = "macos")]
fn refresh_macos_app_bundle(app_bundle: &Path) {
    use std::process::{Command, Stdio};
    const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";
    let _ = Command::new("/usr/bin/touch")
        .arg(app_bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new(LSREGISTER)
        .arg("-f")
        .arg(app_bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "macos")]
fn clear_macos_app_quarantine_if_needed(app_bundle: &Path) -> bool {
    if is_translocated_macos_app_bundle(app_bundle) {
        tracing::info!(
            path = %app_bundle.display(),
            "skipping quarantine clear for translocated macOS app bundle"
        );
        return false;
    }
    if !macos_app_bundle_has_quarantine(app_bundle) {
        return false;
    }
    if !clear_macos_quarantine_xattr(app_bundle) {
        tracing::warn!(
            path = %app_bundle.display(),
            "failed to clear com.apple.quarantine from macOS app bundle"
        );
        return false;
    }
    tracing::info!(
        path = %app_bundle.display(),
        "cleared com.apple.quarantine from running macOS app bundle"
    );
    true
}

fn shell_quote_posix_if_needed(raw: &str) -> String {
    if !raw.is_empty()
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_'))
    {
        raw.to_string()
    } else {
        format!("'{}'", raw.replace('\'', "'\\''"))
    }
}

fn spawn_platform_installer(
    target: &InstallTarget,
    updates_dir: &Path,
    tag_name: &str,
    downloaded_path: &Path,
) -> Result<()> {
    match target {
        #[cfg(target_os = "windows")]
        InstallTarget::WindowsDir {
            install_dir,
            exe_path,
        } => spawn_windows_installer(updates_dir, install_dir, exe_path, downloaded_path),
        #[cfg(target_os = "macos")]
        InstallTarget::MacAppBundle { app_bundle, .. } => {
            spawn_macos_installer(updates_dir, tag_name, app_bundle, downloaded_path)
        }
        _ => {
            let _ = (updates_dir, tag_name, downloaded_path);
            Err(anyhow!("当前平台或运行方式不支持应用内自动安装"))
        }
    }
}

#[cfg(target_os = "windows")]
fn spawn_windows_installer(
    updates_dir: &Path,
    install_dir: &Path,
    exe_path: &Path,
    installer_path: &Path,
) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    if !installer_path.is_file() {
        return Err(anyhow!("安装包文件不存在: {}", installer_path.display()));
    }
    std::fs::create_dir_all(updates_dir)
        .with_context(|| format!("创建更新脚本目录失败: {}", updates_dir.display()))?;

    let script_path = updates_dir.join("apply-update.ps1");
    let log_path = updates_dir.join("inno-install.log");
    let error_marker = updates_dir.join(ERROR_MARKER_FILENAME);
    let _ = std::fs::remove_file(&error_marker);

    // Write UTF-8 with BOM so Windows PowerShell 5.1 always parses non-ASCII messages cleanly.
    let mut script_bytes = Vec::with_capacity(3 + WINDOWS_INSTALLER_SCRIPT.len());
    script_bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    script_bytes.extend_from_slice(WINDOWS_INSTALLER_SCRIPT.as_bytes());
    std::fs::write(&script_path, script_bytes)
        .with_context(|| format!("写入更新安装脚本失败: {}", script_path.display()))?;

    let powershell = std::env::var_os("SystemRoot")
        .map(|root| {
            PathBuf::from(root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        })
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("powershell.exe"));

    Command::new(powershell)
        .arg("-NoProfile")
        .arg("-NonInteractive")
        .arg("-WindowStyle")
        .arg("Hidden")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-File")
        .arg(&script_path)
        .arg("-ParentPid")
        .arg(std::process::id().to_string())
        .arg("-InstallerPath")
        .arg(installer_path)
        .arg("-InstallDir")
        .arg(install_dir)
        .arg("-RelaunchExe")
        .arg(exe_path)
        .arg("-LogPath")
        .arg(&log_path)
        .arg("-ErrorMarkerPath")
        .arg(&error_marker)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .context("拉起后台自动安装进程失败")?;

    Ok(())
}

#[cfg(target_os = "macos")]
fn spawn_macos_installer(
    updates_dir: &Path,
    tag_name: &str,
    app_bundle: &Path,
    dmg_path: &Path,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    if !dmg_path.is_file() {
        return Err(anyhow!("更新磁盘映像不存在: {}", dmg_path.display()));
    }
    let target_parent = app_bundle
        .parent()
        .ok_or_else(|| anyhow!("无法确定应用包所在目录: {}", app_bundle.display()))?;

    // Verify write permission before quitting the running app.
    let probe = target_parent.join(format!(".tuka-update-probe-{}", std::process::id()));
    std::fs::File::create(&probe).with_context(|| {
        format!(
            "无权写入 {}，请从发布页下载安装包手动更新",
            target_parent.display()
        )
    })?;
    let _ = std::fs::remove_file(&probe);

    let tag_dir = updates_dir.join(sanitize_path_segment(tag_name));
    let staged_dir = stage_macos_update(dmg_path, &tag_dir)?;
    let staged_app = staged_dir.path().join("Tuka.app");
    let _ = clear_macos_quarantine_xattr(&staged_app);

    let script_path = updates_dir.join("apply-update.sh");
    let error_marker = updates_dir.join(ERROR_MARKER_FILENAME);
    let _ = std::fs::remove_file(&error_marker);
    std::fs::write(&script_path, MACOS_INSTALLER_SCRIPT.as_bytes())
        .with_context(|| format!("写入 macOS 更新脚本失败: {}", script_path.display()))?;
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("设置 macOS 更新脚本执行权限失败: {}", script_path.display()))?;

    let backup_app = target_parent.join(format!(
        ".{}.backup.{}",
        app_bundle
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Tuka.app"),
        std::process::id()
    ));

    let fix_cmd = format_macos_quarantine_fix_command(Some(app_bundle));

    Command::new("/bin/sh")
        .arg(&script_path)
        .arg(std::process::id().to_string())
        .arg(&staged_app)
        .arg(app_bundle)
        .arg(&backup_app)
        .arg(&tag_dir)
        .arg(&error_marker)
        .arg(&fix_cmd)
        .arg(format!("{:032x}", rand::random::<u128>()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("拉起后台更新替换脚本失败")?;

    // The detached installer now owns this directory and removes tag_dir after installation.
    let _ = staged_dir.keep();
    Ok(())
}

#[cfg(target_os = "macos")]
fn stage_macos_update(dmg: &Path, tag_dir: &Path) -> Result<tempfile::TempDir> {
    use std::process::{Command, Stdio};

    std::fs::create_dir_all(tag_dir).context("创建更新缓存目录失败")?;
    let staged = tempfile::Builder::new()
        .prefix("staged-")
        .tempdir_in(tag_dir)
        .context("创建更新暂存目录失败")?;
    let copy = Command::new("/bin/sh")
        .args([
            "-c",
            include_str!("../macos/stage-update.sh"),
            "stage-update",
        ])
        .arg(dmg)
        .arg(staged.path().join("Tuka.app"))
        .stdin(Stdio::null())
        .output()
        .context("无法启动 DMG 更新暂存脚本")?;
    if !copy.status.success() {
        return Err(anyhow!(
            "暂存 macOS 更新失败: {}",
            String::from_utf8_lossy(&copy.stderr).trim()
        ));
    }
    Ok(staged)
}

/// Formats byte sizes cleanly for update progress display.
pub fn format_bytes_human(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else if bytes as f64 >= KIB {
        format!("{:.0} KB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats an ISO-8601 published_at timestamp (e.g. `2026-12-09T14:11:28Z`) into a concise date.
pub fn format_published_date(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 10 && trimmed.as_bytes()[4] == b'-' && trimmed.as_bytes()[7] == b'-' {
        trimmed[..10].to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::RngCore;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let mut bytes = [0u8; 6];
        rand::rng().fill_bytes(&mut bytes);
        let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        std::env::temp_dir().join(format!("{prefix}-{suffix}"))
    }

    fn sample_releases() -> Vec<GitHubRelease> {
        vec![
            // Android release marked latest (higher semver, wrong metadata) — must be ignored!
            GitHubRelease {
                tag_name: "v1.1.20+code.214".into(),
                name: Some("v1.1.20".into()),
                body: Some("Android release".into()),
                html_url: "https://github.com/arloor/tuka/releases/tag/v1.1.20+code.214".into(),
                draft: false,
                prerelease: false,
                published_at: Some("2026-12-09T11:06:00Z".into()),
                assets: vec![GitHubAsset {
                    name: "release.apk".into(),
                    browser_download_url: "https://example.com/release.apk".into(),
                    size: 1000,
                    digest: None,
                }],
            },
            GitHubRelease {
                tag_name: "v0.1.11+android.code.300".into(),
                name: Some("Tuka Android v0.1.11".into()),
                body: Some("Unified Android tag".into()),
                html_url: "https://github.com/arloor/tuka/releases/tag/v0.1.11+android.code.300"
                    .into(),
                draft: false,
                prerelease: false,
                published_at: Some("2026-12-10T08:00:00Z".into()),
                assets: vec![GitHubAsset {
                    name: "release.apk".into(),
                    browser_download_url: "https://example.com/release-new.apk".into(),
                    size: 1000,
                    digest: None,
                }],
            },
            // Draft release — must be ignored!
            GitHubRelease {
                tag_name: "Windows-v0.2.0".into(),
                name: Some("Draft".into()),
                body: None,
                html_url: "https://github.com/arloor/tuka/releases/tag/Windows-v0.2.0".into(),
                draft: true,
                prerelease: false,
                published_at: Some("2026-12-10T00:00:00Z".into()),
                assets: vec![GitHubAsset {
                    name: "Tuka-Setup-0.2.0-windows-x64.exe".into(),
                    browser_download_url: "https://example.com/draft.exe".into(),
                    size: 50_000_000,
                    digest: None,
                }],
            },
            // Unsupported prerelease — ignored by both channels.
            GitHubRelease {
                tag_name: "Windows-v0.1.10-beta.1".into(),
                name: Some("Tuka Windows v0.1.10-beta.1".into()),
                body: Some("Beta notes".into()),
                html_url: "https://github.com/arloor/tuka/releases/tag/Windows-v0.1.10-beta.1".into(),
                draft: false,
                prerelease: true,
                published_at: Some("2026-12-10T01:00:00Z".into()),
                assets: vec![GitHubAsset {
                    name: "Tuka-Setup-0.1.10-beta.1-windows-x64.exe".into(),
                    browser_download_url: "https://example.com/beta.exe".into(),
                    size: 51_000_000,
                    digest: Some(format!("sha256:{}", "a".repeat(64))),
                }],
            },
            // Matching stable Windows release
            GitHubRelease {
                tag_name: "Windows-v0.1.9".into(),
                name: Some("Tuka Windows v0.1.9".into()),
                body: Some("## Highlights\n- Auto update".into()),
                html_url: "https://github.com/arloor/tuka/releases/tag/Windows-v0.1.9".into(),
                draft: false,
                prerelease: false,
                published_at: Some("2026-12-09T14:11:28Z".into()),
                assets: vec![
                    GitHubAsset {
                        name: "SHA256SUMS.txt".into(),
                        browser_download_url: "https://example.com/SHA256SUMS.txt".into(),
                        size: 99,
                        digest: None,
                    },
                    GitHubAsset {
                        name: "Tuka-Setup-0.1.9-windows-x64.exe".into(),
                        browser_download_url: "https://example.com/Tuka-Setup-0.1.9-windows-x64.exe"
                            .into(),
                        size: 51_237_458,
                        digest: Some(format!("sha256:{}", "f".repeat(64))),
                    },
                ],
            },
            // Matching macOS arm64 release
            GitHubRelease {
                tag_name: "macos-v0.1.9".into(),
                name: Some("Tuka macOS v0.1.9".into()),
                body: Some("macOS notes".into()),
                html_url: "https://github.com/arloor/tuka/releases/tag/macos-v0.1.9".into(),
                draft: false,
                prerelease: false,
                published_at: Some("2026-12-09T10:39:56Z".into()),
                assets: vec![
                    GitHubAsset {
                        name: "Tuka-v0.1.9-macos-arm64.dmg".into(),
                        browser_download_url: "https://example.com/Tuka-v0.1.9-macos-arm64.dmg"
                            .into(),
                        size: 57_000_000,
                        digest: None,
                    },
                    GitHubAsset {
                        name: "Tuka-v0.1.9-macos-arm64.zip".into(),
                        browser_download_url: "https://example.com/Tuka-v0.1.9-macos-arm64.zip"
                            .into(),
                        size: 50_469_277,
                        digest: Some(format!("sha256:{}", "d".repeat(64))),
                    },
                    GitHubAsset {
                        name: "SHA256SUMS.txt".into(),
                        browser_download_url: "https://example.com/macos-SHA256SUMS.txt".into(),
                        size: 188,
                        digest: None,
                    },
                ],
            },
            GitHubRelease {
                tag_name: "v0.1.10+windows".into(),
                name: Some("Tuka Windows v0.1.10".into()),
                body: Some("Unified Windows tag".into()),
                html_url: "https://github.com/arloor/tuka/releases/tag/v0.1.10+windows".into(),
                draft: false,
                prerelease: false,
                published_at: Some("2026-12-10T09:00:00Z".into()),
                assets: vec![
                    GitHubAsset {
                        name: "SHA256SUMS.txt".into(),
                        browser_download_url: "https://example.com/win-new-SHA256SUMS.txt".into(),
                        size: 99,
                        digest: None,
                    },
                    GitHubAsset {
                        name: "Tuka-Setup-0.1.10-windows-x64.exe".into(),
                        browser_download_url:
                            "https://example.com/Tuka-Setup-0.1.10-windows-x64.exe".into(),
                        size: 52_000_000,
                        digest: Some(format!("sha256:{}", "c".repeat(64))),
                    },
                ],
            },
            GitHubRelease {
                tag_name: "v0.1.10+macos".into(),
                name: Some("Tuka macOS v0.1.10".into()),
                body: Some("Unified macOS tag".into()),
                html_url: "https://github.com/arloor/tuka/releases/tag/v0.1.10+macos".into(),
                draft: false,
                prerelease: false,
                published_at: Some("2026-12-10T09:30:00Z".into()),
                assets: vec![
                    GitHubAsset {
                        name: "Tuka-v0.1.10-macos-arm64.dmg".into(),
                        browser_download_url: "https://example.com/Tuka-v0.1.10-macos-arm64.dmg"
                            .into(),
                        size: 51_000_000,
                        digest: Some(format!("sha256:{}", "b".repeat(64))),
                    },
                    GitHubAsset {
                        name: "SHA256SUMS.txt".into(),
                        browser_download_url: "https://example.com/macos-new-SHA256SUMS.txt".into(),
                        size: 188,
                        digest: None,
                    },
                ],
            },
        ]
    }

    #[test]
    fn parses_legacy_and_semver_metadata_platform_tags() {
        let win = parse_platform_release_version("Windows-v0.1.9", PlatformKind::WindowsX64)
            .expect("legacy windows");
        assert_eq!(win, Version::parse("0.1.9").unwrap());

        let mac = parse_platform_release_version("macos-v0.1.9", PlatformKind::MacOsArm64)
            .expect("legacy macos");
        assert_eq!(mac, Version::parse("0.1.9").unwrap());

        let win_meta = parse_platform_release_version("v0.1.10+windows", PlatformKind::WindowsX64)
            .expect("windows metadata");
        assert_eq!(version_without_build(&win_meta), Version::parse("0.1.10").unwrap());

        let mac_meta = parse_platform_release_version("v0.1.10+macos", PlatformKind::MacOsArm64)
            .expect("macos metadata");
        assert_eq!(version_without_build(&mac_meta), Version::parse("0.1.10").unwrap());

        let cache_dir = parse_platform_release_version("v0.1.10_macos", PlatformKind::MacOsArm64)
            .expect("sanitized cache dir");
        assert_eq!(version_without_build(&cache_dir), Version::parse("0.1.10").unwrap());

        assert!(
            parse_platform_release_version("v0.1.11+android.code.300", PlatformKind::MacOsArm64)
                .is_none()
        );
        assert!(
            parse_platform_release_version("v0.1.10+macos", PlatformKind::WindowsX64).is_none()
        );
        assert!(parse_platform_release_version("v1.1.20+code.214", PlatformKind::WindowsX64).is_none());
    }

    #[test]
    fn selects_platform_specific_release_and_ignores_android_draft_and_prerelease() {
        let releases = sample_releases();
        let channel = UpdateChannel::Stable;

        let (ver, win) = select_latest_release(&releases, channel, PlatformKind::WindowsX64)
            .expect("win update");
        assert_eq!(ver, Version::parse("0.1.10").unwrap());
        assert_eq!(win.tag_name, "v0.1.10+windows");
        assert_eq!(win.version, "0.1.10");
        assert_eq!(win.asset_name, "Tuka-Setup-0.1.10-windows-x64.exe");
        assert_eq!(win.expected_sha256.as_deref(), Some("c".repeat(64).as_str()));

        // DMG-only macOS releases work without a ZIP companion.
        let (mac_ver, mac) = select_latest_release(&releases, channel, PlatformKind::MacOsArm64)
            .expect("mac update");
        assert_eq!(mac_ver, Version::parse("0.1.10").unwrap());
        assert_eq!(mac.tag_name, "v0.1.10+macos");
        assert_eq!(mac.version, "0.1.10");
        assert_eq!(mac.asset_name, "Tuka-v0.1.10-macos-arm64.dmg");

        // Releases lacking the matching CPU arch asset are skipped cleanly.
        assert!(
            !ver.cmp_precedence(&Version::parse("0.1.10").unwrap())
                .is_gt()
        );
        let (newer, _) =
            select_latest_release(&releases, UpdateChannel::Alpha, PlatformKind::WindowsX64)
                .unwrap();
        assert!(
            newer
                .cmp_precedence(&Version::parse("0.1.10-alpha.3").unwrap())
                .is_gt()
        );
    }

    #[test]
    fn macos_selects_only_matching_dmg_assets() {
        let assets: Vec<GitHubAsset> = [
            "Tuka-v1.2.3-macos-arm64.zip",
            "Tuka-v1.2.3-macos-x86_64.dmg",
            "Tuka-v1.2.3-macos-x64.dmg",
            "Tuka-v1.2.3-macos-arm64.dmg",
        ]
        .map(|name| GitHubAsset {
            name: name.into(),
            browser_download_url: String::new(),
            size: 1,
            digest: None,
        })
        .into();
        for legacy in [false, true] {
            let arm =
                |assets| select_platform_asset(assets, "1.2.3", PlatformKind::MacOsArm64, legacy);
            let intel =
                |assets| select_platform_asset(assets, "1.2.3", PlatformKind::MacOsX64, legacy);
            assert!(arm(&assets[..3]).is_none());
            assert_eq!(arm(&assets).unwrap().name, assets[3].name);
            assert_eq!(intel(&assets).unwrap().name, assets[1].name);
            assert_eq!(intel(&assets[2..]).unwrap().name, assets[2].name);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stages_app_from_dmg_and_rejects_invalid_bundle() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let volume = temp.path().join("source volume");
        let exe = volume.join("Tuka.app/Contents/MacOS/tuka");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "test executable").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(volume.join("Tuka.app/Contents/Info.plist"), "<plist/>").unwrap();
        symlink("/Applications", volume.join("Applications")).unwrap();
        let cache = temp.path().join("update cache");
        for valid in [true, false] {
            let dmg = temp.path().join(format!("update {valid}.dmg"));
            if !valid {
                std::fs::remove_file(&exe).unwrap();
            }
            let image = std::process::Command::new("/usr/bin/hdiutil")
                .args(["create", "-fs", "HFS+", "-srcfolder"])
                .arg(&volume)
                .arg(&dmg)
                .output()
                .unwrap();
            assert!(
                image.status.success(),
                "{}",
                String::from_utf8_lossy(&image.stderr)
            );
            let staged = stage_macos_update(&dmg, &cache);
            if valid {
                let staged = staged.unwrap();
                assert_eq!(
                    std::fs::read(staged.path().join("Tuka.app/Contents/MacOS/tuka")).unwrap(),
                    b"test executable"
                );
                assert!(!staged.path().join("Applications").exists());
            } else {
                assert!(
                    staged
                        .unwrap_err()
                        .to_string()
                        .contains("DMG 中未找到有效的 Tuka.app")
                );
            }
            assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
        }
    }

    fn windows_release(version: &str, prerelease: bool) -> serde_json::Value {
        serde_json::json!({
            "tag_name": format!("v{version}+windows"), "draft": false, "prerelease": prerelease,
            "assets": [{"name": format!("Tuka-Setup-{version}-windows-x64.exe"),
                        "browser_download_url": "https://example.com/setup.exe"}]
        })
    }

    #[test]
    fn alpha_is_opt_in_and_stable_promotion_wins() {
        let mut releases = vec![
            windows_release("0.1.56", false),
            windows_release("0.1.57-alpha.10", true),
            windows_release("0.1.57-alpha.2", true),
            windows_release("0.1.58-alpha.1", false),
            windows_release("0.1.59", true),
            windows_release("0.1.60-beta.1", true),
            windows_release("0.1.61-alpha.0", true),
            windows_release("0.1.62-alpha.1.2", true),
        ];
        let best = |rows: &[serde_json::Value], channel| {
            let releases: Vec<GitHubRelease> =
                serde_json::from_value(serde_json::json!(rows)).unwrap();
            select_latest_release(&releases, channel, PlatformKind::WindowsX64)
                .unwrap()
                .1
                .version
        };
        assert_eq!(best(&releases, UpdateChannel::Stable), "0.1.56");
        assert_eq!(best(&releases, UpdateChannel::Alpha), "0.1.57-alpha.10");
        releases.push(windows_release("0.1.57", false));
        assert_eq!(best(&releases, UpdateChannel::Alpha), "0.1.57");
    }

    #[tokio::test]
    async fn switch_cancels_inflight_alpha_and_finds_stable_beyond_three_pages() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let temp = unique_temp_dir("tuka-channel-switch");
        let manager = UpdateManager::with_config(
            tokio::runtime::Handle::current(),
            format!("{base}/releases"),
            Version::parse("0.1.57-alpha.1").unwrap(),
            PlatformKind::WindowsX64,
            InstallTarget::Unsupported {
                reason: "test".into(),
            },
            temp.clone(),
            UpdateSettings {
                channel: UpdateChannel::Alpha,
                ..Default::default()
            },
        );
        let rows = serde_json::json!([windows_release("0.1.57-alpha.2", true)]);
        let releases: Vec<GitHubRelease> = serde_json::from_value(rows).unwrap();
        let (_, mut alpha) =
            select_latest_release(&releases, UpdateChannel::Alpha, PlatformKind::WindowsX64)
                .unwrap();
        alpha.expected_sha256 = Some("a".repeat(64));
        alpha.asset_url = format!("{base}/blocked");
        let task = tokio::spawn({
            let (manager, release) = (manager.clone(), alpha.clone());
            async move { manager.run_download_async(release).await }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            let (mut blocked, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 4096];
            blocked.read(&mut buffer).await.unwrap();
            manager.inner.state.lock().unwrap().cached = Some(("old".into(), Some(alpha.clone())));
            let mut rx = manager.subscribe();
            assert!(manager.update_settings(UpdateSettings::default()));
            assert!(task.await.unwrap().unwrap_err().to_string().contains("通道"));
            assert!(!manager.set_phase(0, UpdatePhase::Available { release: alpha.clone() }));
            assert!(manager.launch_installer_for_path(alpha, temp.join("old.exe")).await.is_err());
            for page in 1..=4 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let n = socket.read(&mut buffer).await.unwrap();
                let request = String::from_utf8_lossy(&buffer[..n]);
                assert!(request.contains(&format!("page={page} ")));
                assert!(!request.to_lowercase().contains("if-none-match"));
                let body = if page == 4 { vec![windows_release("0.1.57", false)] }
                    else { vec![windows_release("0.1.58-alpha.1", true); 100] };
                let body = serde_json::to_string(&body).unwrap();
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            }
            rx.wait_for(|s| matches!(s.phase, UpdatePhase::Available { .. })).await.unwrap();
            assert_eq!(manager.snapshot().available_release().unwrap().version, "0.1.57");
        }).await.unwrap();
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn parses_sha256sums_and_github_digest_formats() {
        let digest = "f7333ae8adaadd90eb50d39f2047ce8f18d6126ef2ec82ce196bc159d7f7e054";
        let sums = format!(
            "# comment\n\
             d3216d11441980b820ce4d07c41d76daf630f29cb1136af7858802cfb8edfc68  Tuka-v0.1.8-macos-arm64.dmg\n\
             {digest}  *./Tuka-Setup-0.1.8-windows-x64.exe\n"
        );
        assert_eq!(
            parse_sha256sums(&sums, "Tuka-Setup-0.1.8-windows-x64.exe").as_deref(),
            Some(digest)
        );
        assert_eq!(
            parse_sha256sums(&sums, "Tuka-v0.1.8-macos-arm64.dmg").as_deref(),
            Some("d3216d11441980b820ce4d07c41d76daf630f29cb1136af7858802cfb8edfc68")
        );
        assert!(parse_sha256sums(&sums, "missing.exe").is_none());

        assert_eq!(
            parse_github_asset_digest(&format!("SHA256:{}", digest.to_uppercase())).as_deref(),
            Some(digest)
        );
        assert!(parse_github_asset_digest("md5:1234").is_none());
        assert!(parse_github_asset_digest("sha256:too-short").is_none());
    }

    #[test]
    fn detects_dev_vs_installed_targets_on_windows_and_macos() {
        // Build native path components so the Windows branch is exercised on Unix too.
        let dev_win: PathBuf = ["desktop", "target", "debug", "tuka.exe"].iter().collect();
        let target_dev = detect_install_target_from_exe(&dev_win, PlatformKind::WindowsX64, false);
        assert!(!target_dev.can_auto_install());

        let prod_win: PathBuf = ["AppData", "Local", "Programs", "Tuka", "tuka.exe"]
            .iter()
            .collect();
        let target_prod = detect_install_target_from_exe(&prod_win, PlatformKind::WindowsX64, false);
        assert!(target_prod.can_auto_install());

        let temp = unique_temp_dir("tuka-mac-bundle");
        let app_dir = temp.join("Tuka.app");
        let macos_exe = app_dir.join("Contents").join("MacOS").join("tuka");
        std::fs::create_dir_all(macos_exe.parent().unwrap()).unwrap();
        std::fs::write(app_dir.join("Contents").join("Info.plist"), b"<plist/>").unwrap();
        std::fs::write(&macos_exe, b"bin").unwrap();

        let mac_target =
            detect_install_target_from_exe(&macos_exe, PlatformKind::MacOsArm64, false);
        assert_eq!(
            mac_target,
            InstallTarget::MacAppBundle {
                app_bundle: app_dir.clone(),
                exe_path: macos_exe.clone(),
            }
        );

        let unbundled_mac = temp.join("target").join("debug").join("tuka");
        assert!(
            !detect_install_target_from_exe(&unbundled_mac, PlatformKind::MacOsArm64, false)
                .can_auto_install()
        );

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn cleans_up_obsolete_cached_updates_and_consumes_error_marker() {
        let dir = unique_temp_dir("tuka-updater-cleanup");
        let old_dir = dir.join("Windows-v0.1.7");
        let cur_dir = dir.join("Windows-v0.1.8");
        let new_dir = dir.join("Windows-v0.1.9");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&cur_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::write(dir.join(ERROR_MARKER_FILENAME), "上次安装失败测试\n").unwrap();

        assert_eq!(
            consume_previous_install_error(&dir).as_deref(),
            Some("上次安装失败测试")
        );
        assert!(consume_previous_install_error(&dir).is_none());

        cleanup_obsolete_cached_updates(&dir, &Version::parse("0.1.8").unwrap());
        assert!(!old_dir.exists());
        assert!(!cur_dir.exists());
        assert!(new_dir.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_sources_only_proxy_public_tuka_assets_and_preserve_encoded_tags() {
        use DownloadSource::*;
        let url = "https://github.com/arloor-dev/tuka/releases/download/v0.1.24%2Bmacos/Tuka.dmg";
        let routes = UpdateSettings::default()
            .download_source
            .candidates(GITHUB_RELEASES_API_URL, url);
        assert_eq!(
            routes,
            vec![
                (GhProxy, format!("https://gh-proxy.org/{url}")),
                (GhFast, format!("https://ghfast.top/{url}")),
                (Direct, url.to_owned()),
            ]
        );
        for (source, target) in routes {
            assert_eq!(
                source.candidates(GITHUB_RELEASES_API_URL, url),
                vec![(source, target)]
            );
        }
        for custom in [
            format!("{url}?signature=example"),
            format!("{url}#fragment"),
            url.replace("github.com", "github.com.example.org"),
            url.replace("arloor-dev/tuka", "other/repo"),
        ] {
            assert_eq!(
                Auto.candidates(GITHUB_RELEASES_API_URL, &custom),
                vec![(Direct, custom)]
            );
        }
        assert_eq!(
            GhFast.candidates("https://example.org/releases", url),
            vec![(Direct, url.to_owned())]
        );
    }

    #[tokio::test]
    async fn mirrors_reject_redirects_corruption_and_truncation_before_direct_fallback() {
        use DownloadSource::*;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let candidates = [GhProxy, GhFast, GhProxy, Direct]
            .into_iter()
            .enumerate()
            .map(|(index, source)| (source, format!("{base}/{index}")))
            .collect();
        let server = tokio::spawn(async move {
            for (index, response) in [
                "302 Found\r\nLocation: /unexpected\r\nContent-Length: 0\r\n\r\n",
                "200 OK\r\nContent-Length: 4\r\n\r\nfake",
                "200 OK\r\nContent-Length: 4\r\n\r\nok",
                "200 OK\r\nContent-Length: 4\r\n\r\nreal",
            ]
            .into_iter()
            .enumerate()
            {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 2048];
                let n = socket.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..n]);
                assert!(request.starts_with(&format!("GET /{index} ")));
                socket
                    .write_all(format!("HTTP/1.1 {response}").as_bytes())
                    .await
                    .unwrap();
            }
        });

        let temp = unique_temp_dir("tuka-mirror-fallback");
        std::fs::create_dir_all(&temp).unwrap();
        let version = Version::new(0, 1, 8);
        let (_, mut release) = select_latest_release(
            &sample_releases(),
            UpdateChannel::Stable,
            PlatformKind::WindowsX64,
        )
        .unwrap();
        release.asset_size = 4;
        let manager = UpdateManager::with_config(
            tokio::runtime::Handle::current(),
            GITHUB_RELEASES_API_URL.into(),
            version,
            PlatformKind::WindowsX64,
            InstallTarget::WindowsDir {
                install_dir: temp.clone(),
                exe_path: temp.join("tuka.exe"),
            },
            temp.join("updates"),
            UpdateSettings::default(),
        );
        let path = temp.join("setup.exe");
        let sha = hex_lower(&Sha256::digest(b"real"));
        manager
            .download_from_sources(0, &release, &sha, &path, candidates)
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"real");
        assert!(!path.with_extension("exe.0.part").exists());
        assert!(matches!(
            manager.snapshot().phase,
            UpdatePhase::Downloading { source: Direct, downloaded_bytes: 4, .. }
        ));
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn checks_downloads_verifies_sha256_and_uses_etag_against_mock_server() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = unique_temp_dir("tuka-updater-e2e");
        let updates_dir = temp.join("updates");

        let payload = b"fake-tuka-installer-binary-payload-v0.1.9".to_vec();
        let digest = hex_lower(&Sha256::digest(&payload));

        let (base_url, server_handle) = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let base = format!("http://{addr}");
            let base_for_server = base.clone();
            let payload_clone = payload.clone();
            let digest_clone = digest.clone();

            let task = tokio::spawn(async move {
                // Handle 4 sequential requests:
                // 1) GET /releases -> 200 JSON with ETag
                // 2) GET /SHA256SUMS.txt -> 200 text
                // 3) GET /Tuka-Setup-0.1.9-windows-x64.exe -> 200 bytes
                // 4) GET /releases with If-None-Match -> 304 Not Modified
                for _ in 0..4 {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        break;
                    };
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("/");

                    if path.starts_with("/releases") {
                        if req.to_ascii_lowercase().contains("if-none-match: \"v019\"") {
                            let resp = "HTTP/1.1 304 Not Modified\r\nETag: \"v019\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = socket.write_all(resp.as_bytes()).await;
                        } else {
                            let body = serde_json::json!([
                                {
                                    "tag_name": "Windows-v0.1.9",
                                    "name": "Tuka Windows v0.1.9",
                                    "body": "Release notes for 0.1.9",
                                    "html_url": "https://github.com/arloor/tuka/releases/tag/Windows-v0.1.9",
                                    "draft": false,
                                    "prerelease": false,
                                    "published_at": "2026-12-10T00:00:00Z",
                                    "assets": [
                                        {
                                            "name": "SHA256SUMS.txt",
                                            "browser_download_url": format!("{base_for_server}/SHA256SUMS.txt"),
                                            "size": 100
                                        },
                                        {
                                            "name": "Tuka-Setup-0.1.9-windows-x64.exe",
                                            "browser_download_url": format!("{base_for_server}/Tuka-Setup-0.1.9-windows-x64.exe"),
                                            "size": payload_clone.len(),
                                            "digest": format!("sha256:{digest_clone}")
                                        }
                                    ]
                                }
                            ])
                            .to_string();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"v019\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = socket.write_all(resp.as_bytes()).await;
                        }
                    } else if path == "/SHA256SUMS.txt" {
                        let body = format!("{digest_clone}  Tuka-Setup-0.1.9-windows-x64.exe\n");
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = socket.write_all(resp.as_bytes()).await;
                    } else if path == "/Tuka-Setup-0.1.9-windows-x64.exe" {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload_clone.len()
                        );
                        let _ = socket.write_all(header.as_bytes()).await;
                        let _ = socket.write_all(&payload_clone).await;
                    }
                }
            });
            (base, task)
        });

        let manager = UpdateManager::with_config(
            rt.handle().clone(),
            format!("{base_url}/releases"),
            Version::parse("0.1.8").unwrap(),
            PlatformKind::WindowsX64,
            InstallTarget::WindowsDir {
                install_dir: temp.clone(),
                exe_path: temp.join("tuka.exe"),
            },
            updates_dir.clone(),
            UpdateSettings::default(),
        );

        rt.block_on(async {
            // 1. Check + auto-download + SHA-256 verification
            manager.run_check_async(false).await;
            let snap = manager.snapshot();
            match &snap.phase {
                UpdatePhase::ReadyToInstall {
                    release,
                    downloaded_path,
                } => {
                    assert_eq!(release.version, "0.1.9");
                    assert!(downloaded_path.is_file());
                    assert_eq!(std::fs::read(downloaded_path).unwrap(), payload);
                }
                other => panic!("expected ReadyToInstall, got {other:?}"),
            }

            // 2. Second check hits 304 Not Modified and stays ReadyToInstall
            manager.run_check_async(false).await;
            assert!(matches!(
                manager.snapshot().phase,
                UpdatePhase::ReadyToInstall { .. }
            ));

            server_handle.await.unwrap();
        });

        rt.shutdown_timeout(Duration::from_millis(200));
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn rejects_corrupted_download_on_sha256_mismatch() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = unique_temp_dir("tuka-updater-badsha");
        let updates_dir = temp.join("updates");

        let (base_url, server_handle) = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let base = format!("http://{addr}");
            let task = tokio::spawn(async move {
                if let Ok((mut socket, _)) = listener.accept().await {
                    let mut buf = [0u8; 2048];
                    let _ = socket.read(&mut buf).await;
                    let body = b"tampered-bytes";
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(body).await;
                }
            });
            (base, task)
        });

        let manager = UpdateManager::with_config(
            rt.handle().clone(),
            format!("{base_url}/releases"),
            Version::parse("0.1.8").unwrap(),
            PlatformKind::WindowsX64,
            InstallTarget::WindowsDir {
                install_dir: temp.clone(),
                exe_path: temp.join("tuka.exe"),
            },
            updates_dir.clone(),
            UpdateSettings::default(),
        );

        let release = UpdateReleaseInfo {
            version: "0.1.9".into(),
            tag_name: "Windows-v0.1.9".into(),
            title: "Tuka Windows v0.1.9".into(),
            notes: String::new(),
            html_url: GITHUB_RELEASES_WEB_URL.into(),
            published_at: String::new(),
            asset_name: "Tuka-Setup-0.1.9-windows-x64.exe".into(),
            asset_url: format!("{base_url}/Tuka-Setup-0.1.9-windows-x64.exe"),
            asset_size: 14,
            expected_sha256: Some("0".repeat(64)),
            sha256sums_url: None,
        };

        rt.block_on(async {
            let err = manager.run_download_async(release.clone()).await.unwrap_err();
            assert!(err.to_string().contains("SHA-256"), "unexpected err: {err}");
            assert!(!cached_asset_path(&updates_dir, &release).exists());
            assert!(matches!(manager.snapshot().phase, UpdatePhase::Error { .. }));
            server_handle.await.unwrap();
        });

        rt.shutdown_timeout(Duration::from_millis(200));
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn formats_human_sizes_and_dates() {
        assert_eq!(format_bytes_human(512), "512 B");
        assert_eq!(format_bytes_human(1536), "2 KB");
        assert_eq!(format_bytes_human(51_237_458), "48.9 MB");
        assert_eq!(format_published_date("2026-12-09T14:11:28Z"), "2026-12-09");
        assert!(WINDOWS_INSTALLER_SCRIPT.contains("/VERYSILENT"));
        assert!(WINDOWS_INSTALLER_SCRIPT.contains("/NOCLOSEAPPLICATIONS"));
        assert!(!WINDOWS_INSTALLER_SCRIPT.contains("'/CLOSEAPPLICATIONS'"));
        assert!(WINDOWS_INSTALLER_SCRIPT.contains("tukad.exe"));
        assert!(WINDOWS_INSTALLER_SCRIPT.contains("agent-browser.exe"));
        assert!(MACOS_INSTALLER_SCRIPT.contains("lsregister"));
        assert!(MACOS_INSTALLER_SCRIPT.contains("/usr/bin/xattr -dr com.apple.quarantine"));
        assert!(MACOS_INSTALLER_SCRIPT.contains("rollback_and_relaunch"));
        let rm_backup_pos = MACOS_INSTALLER_SCRIPT
            .rfind("rm -rf \"$BACKUP_APP\"")
            .expect("final backup cleanup");
        let open_pos = MACOS_INSTALLER_SCRIPT
            .find("if ! open \"$TARGET_APP\"")
            .expect("open launch check");
        assert!(
            rm_backup_pos > open_pos,
            "backup app must only be deleted after new app launch succeeds"
        );
    }

    #[test]
    fn formats_macos_quarantine_fix_command_for_paths_and_platforms() {
        assert_eq!(
            format_macos_quarantine_fix_command(None),
            "xattr -dr com.apple.quarantine /Applications/Tuka.app"
        );
        assert_eq!(
            format_macos_quarantine_fix_command(Some(Path::new("/Applications/Tuka.app"))),
            "xattr -dr com.apple.quarantine /Applications/Tuka.app"
        );
        assert_eq!(
            format_macos_quarantine_fix_command(Some(Path::new("/Users/me/My Apps/Tuka.app"))),
            "xattr -dr com.apple.quarantine '/Users/me/My Apps/Tuka.app'"
        );
        assert_eq!(
            macos_quarantine_fix_command_for_target(
                PlatformKind::WindowsX64,
                &InstallTarget::WindowsDir {
                    install_dir: PathBuf::from(r"C:\Tuka"),
                    exe_path: PathBuf::from(r"C:\Tuka\tuka.exe"),
                }
            ),
            None
        );
        assert_eq!(
            macos_quarantine_fix_command_for_target(
                PlatformKind::MacOsArm64,
                &InstallTarget::Unsupported {
                    reason: "dev".into()
                }
            ),
            Some("xattr -dr com.apple.quarantine /Applications/Tuka.app".into())
        );
        assert_eq!(
            macos_quarantine_fix_command_for_target(
                PlatformKind::MacOsArm64,
                &InstallTarget::MacAppBundle {
                    app_bundle: PathBuf::from("/Users/test/Applications/Tuka.app"),
                    exe_path: PathBuf::from("/Users/test/Applications/Tuka.app/Contents/MacOS/tuka"),
                }
            ),
            Some("xattr -dr com.apple.quarantine /Users/test/Applications/Tuka.app".into())
        );
    }

    #[test]
    fn skips_translocated_macos_app_bundles() {
        assert!(is_translocated_macos_app_bundle(Path::new(
            "/private/var/folders/ab/cd/T/AppTranslocation/ABCDEF/d/Tuka.app"
        )));
        assert!(!is_translocated_macos_app_bundle(Path::new(
            "/Applications/Tuka.app"
        )));
        assert!(!is_translocated_macos_app_bundle(Path::new(
            "/Users/me/Applications/Tuka.app"
        )));
    }

    #[test]
    fn rejects_translocated_macos_install_target() {
        let temp = unique_temp_dir("tuka-translocated-bundle");
        let app = temp.join("AppTranslocation/ABCDEF/d/Tuka.app");
        let exe = app.join("Contents/MacOS/tuka");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(app.join("Contents/Info.plist"), b"<plist/>").unwrap();
        std::fs::write(&exe, b"bin").unwrap();

        let platform = PlatformKind::MacOsArm64;
        let target = detect_install_target_from_exe(&exe, platform, false);
        assert!(is_translocated_macos_exe_path(&exe));
        assert_eq!(
            target,
            InstallTarget::Unsupported {
                reason: "当前正从 macOS 临时隔离路径运行，请先将 Tuka.app 移入「应用程序」目录后再重新打开。".to_string(),
            }
        );
        assert_eq!(
            macos_quarantine_fix_command_for_target(platform, &target).as_deref(),
            Some("xattr -dr com.apple.quarantine /Applications/Tuka.app")
        );

        let installed_app = temp.join("Applications/Tuka.app");
        let installed_exe = installed_app.join("Contents/MacOS/tuka");
        std::fs::create_dir_all(installed_exe.parent().unwrap()).unwrap();
        std::fs::write(installed_app.join("Contents/Info.plist"), b"<plist/>").unwrap();
        std::fs::write(&installed_exe, b"bin").unwrap();
        assert!(!is_translocated_macos_exe_path(&installed_exe));

        let dev_exe = temp.join("target/debug/tuka");
        assert!(!is_translocated_macos_exe_path(&dev_exe));

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn clears_quarantine_xattr_on_installed_app_bundle() {
        use std::process::Command;

        let translocated =
            Path::new("/private/var/folders/ab/cd/T/AppTranslocation/ABCDEF/d/Tuka.app");
        assert!(!clear_macos_app_quarantine_if_needed(translocated));

        let temp = unique_temp_dir("tuka-quarantine-clear");
        let app = temp.join("Tuka.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(app.join("Contents/Info.plist"), b"<plist/>").unwrap();

        let stamp_quarantine = |path: &Path| {
            let stamped = Command::new("/usr/bin/xattr")
                .args([
                    "-w",
                    "com.apple.quarantine",
                    "0081;0;Safari;00000000-0000-0000-0000-000000000000",
                ])
                .arg(path)
                .status()
                .expect("stamp quarantine xattr");
            assert!(stamped.success());
        };
        stamp_quarantine(&app);
        assert!(macos_path_has_quarantine(&app));
        assert!(clear_macos_app_quarantine_if_needed(&app));
        assert!(!macos_path_has_quarantine(&app));
        assert!(!clear_macos_app_quarantine_if_needed(&app));

        let tukad = app.join("Contents/MacOS/tukad");
        let mac_ctl = app.join("Contents/Helpers/mac-ctl");
        std::fs::create_dir_all(mac_ctl.parent().unwrap()).unwrap();
        for path in [&tukad, &mac_ctl] {
            std::fs::write(path, b"bin").unwrap();
            stamp_quarantine(path);
            assert!(macos_path_has_quarantine(path));
        }
        assert!(!macos_path_has_quarantine(&app));
        assert!(macos_app_bundle_has_quarantine(&app));
        assert!(clear_macos_app_quarantine_if_needed(&app));
        assert!(!macos_path_has_quarantine(&tukad));
        assert!(!macos_path_has_quarantine(&mac_ctl));
        assert!(!clear_macos_app_quarantine_if_needed(&app));

        let credentials = app.join(
            "Contents/XPCServices/com.arloor.tuka.credentials.xpc/Contents/MacOS/tuka-credentials",
        );
        std::fs::create_dir_all(credentials.parent().unwrap()).unwrap();
        std::fs::write(&credentials, b"bin").unwrap();
        stamp_quarantine(&credentials);
        assert!(clear_macos_app_quarantine_if_needed(&app));
        assert!(!macos_path_has_quarantine(&credentials));

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_installer_script_rolls_back_when_open_fails() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let temp = unique_temp_dir("tuka-macos-rollback");
        let bin_dir = temp.join("bin");
        let cleanup_dir = temp.join("cleanup");
        let staged_app = cleanup_dir.join("Tuka.app");
        let target_app = temp.join("Tuka.app");
        let backup_app = temp.join(".Tuka.app.backup");
        let error_marker = temp.join("install-error.txt");
        let script_path = temp.join("apply-update.sh");

        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(staged_app.join("Contents/MacOS")).unwrap();
        std::fs::create_dir_all(target_app.join("Contents/MacOS")).unwrap();
        std::fs::write(staged_app.join("Contents/version.txt"), "new-version").unwrap();
        std::fs::write(target_app.join("Contents/version.txt"), "old-version").unwrap();

        let stub_open = bin_dir.join("open");
        std::fs::write(&stub_open, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&stub_open, std::fs::Permissions::from_mode(0o755)).unwrap();

        std::fs::write(&script_path, MACOS_INSTALLER_SCRIPT.as_bytes()).unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700)).unwrap();

        let fix_cmd = format_macos_quarantine_fix_command(Some(&target_app));
        let path_env = format!(
            "{}:{}",
            bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let status = Command::new("/bin/sh")
            .env("PATH", path_env)
            .arg(&script_path)
            .arg("999999")
            .arg(&staged_app)
            .arg(&target_app)
            .arg(&backup_app)
            .arg(&cleanup_dir)
            .arg(&error_marker)
            .arg(&fix_cmd)
            .status()
            .unwrap();

        assert!(!status.success(), "expected non-zero exit on rollback");
        assert_eq!(
            std::fs::read_to_string(target_app.join("Contents/version.txt")).unwrap(),
            "old-version"
        );
        let err_text = std::fs::read_to_string(&error_marker).unwrap();
        assert!(
            err_text.contains(&fix_cmd),
            "error marker should include fix command, got: {err_text}"
        );
        assert!(!backup_app.exists());
        assert!(!cleanup_dir.exists());

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_installer_script_commits_and_cleans_backup_after_launch_verified() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let temp = unique_temp_dir("tuka-macos-commit");
        let bin_dir = temp.join("bin");
        let cleanup_dir = temp.join("cleanup");
        let staged_app = cleanup_dir.join("Tuka.app");
        let target_app = temp.join("Tuka.app");
        let backup_app = temp.join(".Tuka.app.backup");
        let error_marker = temp.join("install-error.txt");
        let script_path = temp.join("apply-update.sh");

        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(staged_app.join("Contents/MacOS")).unwrap();
        std::fs::create_dir_all(target_app.join("Contents/MacOS")).unwrap();
        std::fs::write(staged_app.join("Contents/version.txt"), "new-version").unwrap();
        std::fs::write(target_app.join("Contents/version.txt"), "old-version").unwrap();

        // Keep Apple's original signature: even a re-signed copy of /bin/sleep can
        // be killed on launch. A symlink still gives ps the bundle path as argv[0].
        let fake_tuka = staged_app.join("Contents/MacOS/tuka");
        std::os::unix::fs::symlink("/bin/sleep", &fake_tuka).unwrap();

        // Stub `open` that launches Contents/MacOS/tuka in the background.
        let stub_open = bin_dir.join("open");
        std::fs::write(
            &stub_open,
            "#!/bin/sh\n\"$1/Contents/MacOS/tuka\" 2 >/dev/null 2>&1 &\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub_open, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Stub `defaults` and `killall` so the test verifies Dock refresh without touching the
        // host's real Dock process.
        let dock_refresh_marker = temp.join("killall-args.txt");
        let stub_defaults = bin_dir.join("defaults");
        std::fs::write(
            &stub_defaults,
            "#!/bin/sh\nprintf '\"bundle-identifier\" = \"com.arloor.tuka\";\\n'\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub_defaults, std::fs::Permissions::from_mode(0o755)).unwrap();

        let stub_killall = bin_dir.join("killall");
        std::fs::write(
            &stub_killall,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
                dock_refresh_marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub_killall, std::fs::Permissions::from_mode(0o755)).unwrap();

        std::fs::write(&script_path, MACOS_INSTALLER_SCRIPT.as_bytes()).unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700)).unwrap();

        let fix_cmd = format_macos_quarantine_fix_command(Some(&target_app));
        let path_env = format!(
            "{}:{}",
            bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let status = Command::new("/bin/sh")
            .env("PATH", path_env)
            .arg(&script_path)
            .arg("999999")
            .arg(&staged_app)
            .arg(&target_app)
            .arg(&backup_app)
            .arg(&cleanup_dir)
            .arg(&error_marker)
            .arg(&fix_cmd)
            .status()
            .unwrap();

        assert!(status.success(), "expected zero exit on healthy launch");
        assert_eq!(
            std::fs::read_to_string(target_app.join("Contents/version.txt")).unwrap(),
            "new-version"
        );
        assert!(!backup_app.exists(), "backup should be removed after verified launch");
        assert!(!cleanup_dir.exists(), "cleanup dir should be removed");
        assert!(!error_marker.exists(), "no error marker expected");
        assert_eq!(
            std::fs::read_to_string(&dock_refresh_marker)
                .expect("pinned Dock tile should trigger killall Dock after commit")
                .trim(),
            "Dock"
        );

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_installer_script_rolls_back_when_launched_app_exits_immediately() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let temp = unique_temp_dir("tuka-macos-crash-rollback");
        let bin_dir = temp.join("bin");
        let cleanup_dir = temp.join("cleanup");
        let staged_app = cleanup_dir.join("Tuka.app");
        let target_app = temp.join("Tuka.app");
        let backup_app = temp.join(".Tuka.app.backup");
        let error_marker = temp.join("install-error.txt");
        let script_path = temp.join("apply-update.sh");

        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(staged_app.join("Contents/MacOS")).unwrap();
        std::fs::create_dir_all(target_app.join("Contents/MacOS")).unwrap();
        std::fs::write(staged_app.join("Contents/version.txt"), "new-version").unwrap();
        std::fs::write(target_app.join("Contents/version.txt"), "old-version").unwrap();

        // Stub `open` returns 0 (simulating Gatekeeper / immediate crash where the app never stays alive).
        let stub_open = bin_dir.join("open");
        std::fs::write(&stub_open, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&stub_open, std::fs::Permissions::from_mode(0o755)).unwrap();

        std::fs::write(&script_path, MACOS_INSTALLER_SCRIPT.as_bytes()).unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700)).unwrap();

        let fix_cmd = format_macos_quarantine_fix_command(Some(&target_app));
        let path_env = format!(
            "{}:{}",
            bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let status = Command::new("/bin/sh")
            .env("PATH", path_env)
            .arg(&script_path)
            .arg("999999")
            .arg(&staged_app)
            .arg(&target_app)
            .arg(&backup_app)
            .arg(&cleanup_dir)
            .arg(&error_marker)
            .arg(&fix_cmd)
            .status()
            .unwrap();

        assert!(!status.success(), "expected non-zero exit when app never stays running");
        assert_eq!(
            std::fs::read_to_string(target_app.join("Contents/version.txt")).unwrap(),
            "old-version"
        );
        let err_text = std::fs::read_to_string(&error_marker).unwrap();
        assert!(
            err_text.contains(&fix_cmd),
            "error marker should include fix command, got: {err_text}"
        );
        assert!(!backup_app.exists());
        assert!(!cleanup_dir.exists());

        let _ = std::fs::remove_dir_all(&temp);
    }
}
