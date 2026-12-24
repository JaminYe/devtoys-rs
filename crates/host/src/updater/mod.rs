//! Update manager orchestrating version checks, download, toast visibility,
//! install eligibility, and installation lifecycle without UI framework coupling.

pub mod client;
pub mod download;
pub mod install;
mod runtime;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};

use crate::version::SemVer;
pub use client::{CheckOutcome, ReleasePackage, UpdateAsset};
pub use download::{DownloadEvent, DownloadOutcome};
pub use install::InstallType;
use runtime::{SystemUpdaterRuntime, UpdaterRuntime};

#[cfg(test)]
use client::RELEASES_PAGE_URL;

#[cfg(test)]
pub(crate) use runtime::test_support::TestRuntime;

// The release workflow overrides CURRENT_VERSION from the Git tag.
#[cfg(test)]
pub(crate) fn test_release_version(patches_ahead: u64) -> String {
    let current = SemVer::current();
    format!(
        "{}.{}.{}",
        current.major,
        current.minor,
        current.patch + patches_ahead
    )
}

/// Lightweight callback invoked by background updater workers whenever UI state may need redraw.
pub type RepaintCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckOrigin {
    Auto,
    Manual,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    Latest {
        current_version: String,
    },
    UpdateAvailable(ReleasePackage),
    Downloading {
        package: ReleasePackage,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Cancelling {
        package: ReleasePackage,
    },
    CleanupFailed {
        package: ReleasePackage,
        failed_path: PathBuf,
        reason: String,
    },
    Verifying(ReleasePackage),
    ReadyToInstall {
        target_version: String,
        installer_path: PathBuf,
        expected_sha256: String,
    },
    PreparingInstall {
        target_version: String,
    },
    NoRelease,
    Failed {
        reason: String,
        can_retry: bool,
    },
}

impl UpdateStatus {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking
                | Self::Downloading { .. }
                | Self::Cancelling { .. }
                | Self::CleanupFailed { .. }
                | Self::Verifying { .. }
                | Self::PreparingInstall { .. }
        )
    }

    #[allow(dead_code)]
    pub fn is_downloading(&self) -> bool {
        matches!(
            self,
            Self::Downloading { .. } | Self::Verifying { .. } | Self::Cancelling { .. }
        )
    }
}

enum UpdateMsg {
    Check {
        origin: CheckOrigin,
        outcome: CheckOutcome,
    },
    DownloadProgress {
        task_id: u64,
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying {
        task_id: u64,
    },
    DownloadDone {
        task_id: u64,
        outcome: DownloadOutcome,
    },
    InstallFailed(String),
}

pub struct UpdateManager {
    status: UpdateStatus,
    sender: Sender<UpdateMsg>,
    receiver: Receiver<UpdateMsg>,
    runtime: Arc<dyn UpdaterRuntime>,
    on_repaint: Option<RepaintCallback>,
    cancel_token: Option<Arc<AtomicBool>>,
    active_task_id: Option<u64>,
    next_task_id: u64,
    startup_checked: bool,
    last_check_origin: Option<CheckOrigin>,
    dismissed_toast_version: Option<String>,
    confirm_install_open: bool,
    cached_install_type: OnceLock<InstallType>,
}

impl UpdateManager {
    pub fn new(on_repaint: Option<RepaintCallback>) -> Self {
        Self::from_parts(Arc::new(SystemUpdaterRuntime), on_repaint)
    }

    fn from_parts(runtime: Arc<dyn UpdaterRuntime>, on_repaint: Option<RepaintCallback>) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            status: UpdateStatus::Idle,
            sender,
            receiver,
            runtime,
            on_repaint,
            cancel_token: None,
            active_task_id: None,
            next_task_id: 1,
            startup_checked: false,
            last_check_origin: None,
            dismissed_toast_version: None,
            confirm_install_open: false,
            cached_install_type: OnceLock::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_runtime(
        runtime: Arc<TestRuntime>,
        on_repaint: Option<RepaintCallback>,
    ) -> Self {
        Self::from_parts(runtime, on_repaint)
    }

    fn notify_repaint(on_repaint: &Option<RepaintCallback>) {
        if let Some(cb) = on_repaint {
            cb();
        }
    }

    pub fn status(&self) -> &UpdateStatus {
        &self.status
    }

    /// Returns cached installation eligibility for the lifetime of this manager.
    pub fn install_type(&self) -> &InstallType {
        self.cached_install_type
            .get_or_init(|| self.runtime.detect_install_type())
    }

    /// Returns the version string to display in an update toast when visible.
    pub fn visible_toast_version(&self, on_settings_page: bool) -> Option<&str> {
        if on_settings_page || self.last_check_origin != Some(CheckOrigin::Auto) {
            return None;
        }
        match &self.status {
            UpdateStatus::UpdateAvailable(pkg) => {
                if self.dismissed_toast_version.as_deref() == Some(pkg.latest_version.as_str()) {
                    None
                } else {
                    Some(pkg.latest_version.as_str())
                }
            }
            _ => None,
        }
    }

    /// Dismisses the toast for the currently available version.
    pub fn dismiss_toast(&mut self) {
        if let UpdateStatus::UpdateAvailable(pkg) = &self.status {
            self.dismissed_toast_version = Some(pkg.latest_version.clone());
        }
    }

    /// Whether the restart-and-update confirmation modal is currently open.
    pub fn is_install_confirmation_open(&self) -> bool {
        self.confirm_install_open && matches!(self.status, UpdateStatus::ReadyToInstall { .. })
    }

    /// Requests opening the restart-and-update confirmation modal when eligible.
    pub fn request_install_confirmation(&mut self) -> bool {
        if matches!(self.status, UpdateStatus::ReadyToInstall { .. })
            && matches!(self.install_type(), InstallType::Installed { .. })
        {
            self.confirm_install_open = true;
            true
        } else {
            false
        }
    }

    /// Closes the restart-and-update confirmation modal without installing.
    pub fn cancel_install_confirmation(&mut self) {
        self.confirm_install_open = false;
    }

    /// Advances the updater state machine by draining pending background messages.
    /// Returns true if the status changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.receiver.try_recv() {
            match msg {
                UpdateMsg::Check { origin, outcome } => {
                    self.last_check_origin = Some(origin);
                    let new_status = match outcome {
                        CheckOutcome::Latest { current_version } => match origin {
                            CheckOrigin::Auto => UpdateStatus::Idle,
                            CheckOrigin::Manual => UpdateStatus::Latest { current_version },
                        },
                        CheckOutcome::UpdateAvailable(pkg) => UpdateStatus::UpdateAvailable(*pkg),
                        CheckOutcome::NoRelease => match origin {
                            CheckOrigin::Auto => UpdateStatus::Idle,
                            CheckOrigin::Manual => UpdateStatus::NoRelease,
                        },
                        CheckOutcome::Failed { reason, can_retry } => {
                            UpdateStatus::Failed { reason, can_retry }
                        }
                    };
                    if self.status != new_status {
                        self.status = new_status;
                        changed = true;
                    }
                }
                UpdateMsg::DownloadProgress {
                    task_id,
                    downloaded,
                    total,
                } => {
                    if self.active_task_id == Some(task_id) {
                        if let UpdateStatus::Downloading { ref package, .. } = self.status {
                            self.status = UpdateStatus::Downloading {
                                package: package.clone(),
                                downloaded_bytes: downloaded,
                                total_bytes: total,
                            };
                            changed = true;
                        }
                    }
                }
                UpdateMsg::Verifying { task_id } => {
                    if self.active_task_id == Some(task_id) {
                        if let UpdateStatus::Downloading { ref package, .. } = self.status {
                            self.status = UpdateStatus::Verifying(package.clone());
                            changed = true;
                        }
                    }
                }
                UpdateMsg::DownloadDone { task_id, outcome } => {
                    if self.active_task_id != Some(task_id) {
                        continue;
                    }
                    self.active_task_id = None;
                    self.cancel_token = None;
                    let new_status = match outcome {
                        DownloadOutcome::Success {
                            installer_path,
                            expected_sha256,
                            target_version,
                        } => UpdateStatus::ReadyToInstall {
                            target_version,
                            installer_path,
                            expected_sha256,
                        },
                        DownloadOutcome::Cancelled => match &self.status {
                            UpdateStatus::Downloading { package, .. }
                            | UpdateStatus::Verifying(package)
                            | UpdateStatus::Cancelling { package } => {
                                UpdateStatus::UpdateAvailable(package.clone())
                            }
                            _ => UpdateStatus::Idle,
                        },
                        DownloadOutcome::Failed { reason, can_retry } => {
                            UpdateStatus::Failed { reason, can_retry }
                        }
                        DownloadOutcome::CleanupFailed {
                            failed_path,
                            reason,
                        } => {
                            let package = match &self.status {
                                UpdateStatus::Downloading { package, .. }
                                | UpdateStatus::Verifying(package)
                                | UpdateStatus::Cancelling { package } => package.clone(),
                                _ => ReleasePackage {
                                    current_version: "0.0.0".into(),
                                    latest_version: "0.0.0".into(),
                                    release_url: String::new(),
                                    release_notes: None,
                                    asset: UpdateAsset {
                                        name: String::new(),
                                        download_url: String::new(),
                                        size: 0,
                                        sha256: None,
                                    },
                                    checksum_asset: None,
                                },
                            };
                            UpdateStatus::CleanupFailed {
                                package,
                                failed_path,
                                reason,
                            }
                        }
                    };
                    if self.status != new_status {
                        self.status = new_status;
                        changed = true;
                    }
                }
                UpdateMsg::InstallFailed(reason) => {
                    self.status = UpdateStatus::Failed {
                        reason,
                        can_retry: true,
                    };
                    changed = true;
                }
            }
        }
        changed
    }

    /// Triggers the one-time startup automatic update check when enabled.
    pub fn trigger_startup_check(
        &mut self,
        auto_check_enabled: bool,
        include_prerelease: bool,
    ) -> bool {
        if self.startup_checked {
            return false;
        }
        self.startup_checked = true;
        if !auto_check_enabled {
            return false;
        }
        self.check_auto(include_prerelease)
    }

    /// Triggers an automatic background update check.
    pub fn check_auto(&mut self, include_prerelease: bool) -> bool {
        self.start_check(CheckOrigin::Auto, include_prerelease)
    }

    /// Triggers a manual update check (used for both Check Now and Retry).
    pub fn check_now(&mut self, include_prerelease: bool) -> bool {
        self.start_check(CheckOrigin::Manual, include_prerelease)
    }

    fn start_check(&mut self, origin: CheckOrigin, include_prerelease: bool) -> bool {
        if self.status.is_busy() {
            return false;
        }

        self.confirm_install_open = false;
        self.status = UpdateStatus::Checking;
        let sender = self.sender.clone();
        let runtime = self.runtime.clone();
        let on_repaint = self.on_repaint.clone();

        let spawn_res = self.runtime.spawn_task(
            "devtoys-update-checker",
            Box::new(move || {
                let current_version = SemVer::current();
                let outcome = client::check_updates(
                    runtime.as_ref(),
                    client::DEFAULT_RELEASES_URL,
                    &current_version,
                    include_prerelease,
                );
                let _ = sender.send(UpdateMsg::Check { origin, outcome });
                Self::notify_repaint(&on_repaint);
            }),
        );

        if let Err(e) = spawn_res {
            self.last_check_origin = Some(origin);
            self.status = UpdateStatus::Failed {
                reason: format!("启动更新检查后台线程失败：{e}"),
                can_retry: true,
            };
            return false;
        }

        true
    }

    /// Starts downloading the selected update asset in a background thread.
    /// If already busy downloading or checking, returns false.
    pub fn start_download(&mut self) -> bool {
        if self.status.is_busy() {
            return false;
        }

        let package = match &self.status {
            UpdateStatus::UpdateAvailable(pkg) => pkg.clone(),
            _ => return false,
        };
        self.dismissed_toast_version = Some(package.latest_version.clone());

        let task_id = self.next_task_id;
        self.next_task_id += 1;
        self.active_task_id = Some(task_id);

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_token = Some(cancel.clone());

        self.status = UpdateStatus::Downloading {
            package: package.clone(),
            downloaded_bytes: 0,
            total_bytes: Some(package.asset.size),
        };

        let sender = self.sender.clone();
        let runtime = self.runtime.clone();
        let on_repaint = self.on_repaint.clone();

        let spawn_res = self.runtime.spawn_task(
            "devtoys-update-downloader",
            Box::new(move || {
                let s_events = sender.clone();
                let repaint_events = on_repaint.clone();
                let outcome = download::download_and_verify(
                    runtime.as_ref(),
                    &package,
                    task_id,
                    &cancel,
                    move |event| {
                        let msg = match event {
                            DownloadEvent::Progress {
                                downloaded_bytes,
                                total_bytes,
                            } => UpdateMsg::DownloadProgress {
                                task_id,
                                downloaded: downloaded_bytes,
                                total: total_bytes,
                            },
                            DownloadEvent::Verifying => UpdateMsg::Verifying { task_id },
                        };
                        let _ = s_events.send(msg);
                        Self::notify_repaint(&repaint_events);
                    },
                );

                let _ = sender.send(UpdateMsg::DownloadDone { task_id, outcome });
                Self::notify_repaint(&on_repaint);
            }),
        );

        if let Err(e) = spawn_res {
            self.active_task_id = None;
            self.cancel_token = None;
            self.status = UpdateStatus::Failed {
                reason: format!("启动下载后台线程失败：{e}"),
                can_retry: true,
            };
            return false;
        }

        true
    }

    /// Cancels an in-progress download, entering Cancelling cleanup state.
    pub fn cancel_download(&mut self) -> bool {
        match &self.status {
            UpdateStatus::Downloading { package, .. } | UpdateStatus::Verifying(package) => {
                if let Some(token) = &self.cancel_token {
                    token.store(true, Ordering::Relaxed);
                }
                self.status = UpdateStatus::Cancelling {
                    package: package.clone(),
                };
                true
            }
            _ => false,
        }
    }

    /// Retries cleaning up temporary files after a cleanup failure.
    pub fn retry_cleanup(&mut self) -> bool {
        if let UpdateStatus::CleanupFailed {
            package,
            failed_path,
            ..
        } = &self.status
        {
            let pkg = package.clone();
            let path = failed_path.clone();
            if !path.exists() {
                self.status = UpdateStatus::UpdateAvailable(pkg);
                return true;
            }
            match self.runtime.remove_file(&path) {
                Ok(_) => {
                    self.status = UpdateStatus::UpdateAvailable(pkg);
                    true
                }
                Err(e) => {
                    self.status = UpdateStatus::CleanupFailed {
                        package: pkg,
                        failed_path: path,
                        reason: format!("清理临时文件失败：{e}"),
                    };
                    false
                }
            }
        } else {
            false
        }
    }

    /// Confirms and launches the automated in-place installer pipeline (or safely rejects portable/dev builds).
    pub fn confirm_install<F>(&mut self, save_settings: F) -> bool
    where
        F: FnOnce() -> Result<(), String> + Send + 'static,
    {
        self.confirm_install_open = false;
        if self.status.is_busy() {
            return false;
        }

        let (target_version, installer_path, expected_sha256) = match &self.status {
            UpdateStatus::ReadyToInstall {
                target_version,
                installer_path,
                expected_sha256,
            } => (
                target_version.clone(),
                installer_path.clone(),
                expected_sha256.clone(),
            ),
            _ => return false,
        };

        let install_dir = match self.install_type() {
            InstallType::Installed { install_dir } => install_dir.clone(),
            InstallType::PortableOrDev => {
                self.status = UpdateStatus::Failed {
                    reason: "检测到当前运行的是开发或便携版本，无法自动执行覆盖更新。请前往发布页面手动下载。".into(),
                    can_retry: false,
                };
                return false;
            }
        };

        self.status = UpdateStatus::PreparingInstall { target_version };

        let sender = self.sender.clone();
        let runtime = self.runtime.clone();
        let on_repaint = self.on_repaint.clone();

        let spawn_res = self.runtime.spawn_task(
            "devtoys-update-installer",
            Box::new(move || {
                if let Err(e) = install::execute_update_pipeline(
                    runtime.as_ref(),
                    &installer_path,
                    &expected_sha256,
                    &install_dir,
                    save_settings,
                ) {
                    let _ = sender.send(UpdateMsg::InstallFailed(e));
                    Self::notify_repaint(&on_repaint);
                }
            }),
        );

        if let Err(e) = spawn_res {
            self.status = UpdateStatus::Failed {
                reason: format!("启动安装后台线程失败：{e}"),
                can_retry: true,
            };
            return false;
        }

        true
    }

    /// Opens the current release's notes page (when UpdateAvailable) or the centralized releases page.
    pub fn open_release_page(&self) -> Result<(), String> {
        let url = match &self.status {
            UpdateStatus::UpdateAvailable(pkg) if !pkg.release_url.is_empty() => {
                pkg.release_url.as_str()
            }
            _ => client::RELEASES_PAGE_URL,
        };
        self.runtime.open_url(url)
    }

    /// Reveals the downloaded installer in the OS file manager.
    pub fn open_installer_folder(&self) -> Result<(), String> {
        let installer_path = match &self.status {
            UpdateStatus::ReadyToInstall { installer_path, .. } => installer_path,
            _ => return Err("当前没有已就绪的安装包".into()),
        };
        self.runtime.reveal_in_file_manager(installer_path)
    }

    /// Re-verifies SHA-256 and launches the downloaded local installer for portable/dev builds.
    pub fn run_downloaded_installer(&mut self) -> Result<(), String> {
        let (installer_path, expected_sha256) = match &self.status {
            UpdateStatus::ReadyToInstall {
                installer_path,
                expected_sha256,
                ..
            } => (installer_path.clone(), expected_sha256.clone()),
            _ => return Err("当前没有已就绪的安装包".into()),
        };

        if let Err(reason) =
            install::verify_installer_before_execution(&installer_path, &expected_sha256)
        {
            self.confirm_install_open = false;
            self.status = UpdateStatus::Failed {
                reason: reason.clone(),
                can_retry: true,
            };
            return Err(reason);
        }

        if let Err(reason) = self.runtime.launch_local_installer(&installer_path) {
            self.confirm_install_open = false;
            self.status = UpdateStatus::Failed {
                reason: reason.clone(),
                can_retry: true,
            };
            return Err(reason);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::runtime::DownloadStream;
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::{self, Read};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::channel;
    use std::sync::Mutex;
    use std::time::Duration;

    fn releases_json_for(version: &str, size: u64, sha256: Option<&str>) -> String {
        let mut asset = serde_json::json!({
            "name": "devtoys-x86_64-pc-windows-msvc-setup.exe",
            "browser_download_url": "http://mock/setup.exe",
            "size": size
        });
        if let Some(hash) = sha256 {
            asset["digest"] = serde_json::json!(format!("sha256:{hash}"));
        }
        serde_json::json!([{
            "tag_name": format!("v{version}"),
            "name": format!("Release v{version}"),
            "draft": false,
            "prerelease": false,
            "html_url": format!("https://github.com/JaminYe/devtoys-rs/releases/tag/v{version}"),
            "body": "Notes",
            "assets": [
                asset,
                {
                    "name": "checksums.txt",
                    "browser_download_url": "http://mock/checksums.txt",
                    "size": 100
                }
            ]
        }])
        .to_string()
    }

    fn newer_release_json(size: u64, sha256: Option<&str>) -> String {
        releases_json_for(&test_release_version(1), size, sha256)
    }

    fn releases_json_latest() -> String {
        releases_json_for(crate::version::CURRENT_VERSION, 1024, None)
    }

    #[test]
    fn startup_auto_check_triggers_only_once_when_enabled_and_stays_silent_on_latest() {
        let repaints = Arc::new(AtomicUsize::new(0));
        let repaints_cb = repaints.clone();
        let runtime = Arc::new(TestRuntime::new().with_releases(Ok((200, releases_json_latest()))));
        let mut manager = UpdateManager::with_test_runtime(
            runtime.clone(),
            Some(Arc::new(move || {
                repaints_cb.fetch_add(1, Ordering::Relaxed);
            })),
        );

        // First startup check starts an auto check and runs once
        assert!(manager.trigger_startup_check(true, false));
        assert_eq!(runtime.releases_calls(), 1);
        assert!(repaints.load(Ordering::Relaxed) >= 1);

        // Auto check returning Latest is silent -> returns to Idle with no toast
        assert!(manager.tick());
        assert_eq!(*manager.status(), UpdateStatus::Idle);
        assert_eq!(manager.visible_toast_version(false), None);

        // Subsequent startup check invocations are no-ops
        assert!(!manager.trigger_startup_check(true, false));
        assert_eq!(runtime.releases_calls(), 1);
        assert_eq!(*manager.status(), UpdateStatus::Idle);
    }

    #[test]
    fn startup_auto_check_does_not_trigger_when_disabled() {
        let runtime = Arc::new(TestRuntime::new().with_releases(Ok((200, releases_json_latest()))));
        let mut manager = UpdateManager::with_test_runtime(runtime.clone(), None);

        assert!(!manager.trigger_startup_check(false, false));
        assert_eq!(runtime.releases_calls(), 0);
        assert_eq!(*manager.status(), UpdateStatus::Idle);

        // Startup gate stays closed even if called again with enabled=true
        assert!(!manager.trigger_startup_check(true, false));
        assert_eq!(runtime.releases_calls(), 0);
    }

    #[test]
    fn auto_check_no_update_is_silent_while_manual_check_displays_result() {
        let runtime = Arc::new(TestRuntime::new());
        runtime.queue_releases(Ok((200, releases_json_latest())));
        runtime.queue_releases(Ok((200, "[]".into())));
        runtime.queue_releases(Ok((200, releases_json_latest())));
        runtime.queue_releases(Ok((200, "[]".into())));

        let mut manager = UpdateManager::with_test_runtime(runtime, None);

        // Auto check -> Latest => silent Idle
        assert!(manager.check_auto(false));
        assert!(manager.tick());
        assert_eq!(*manager.status(), UpdateStatus::Idle);
        assert_eq!(manager.visible_toast_version(false), None);

        // Auto check -> NoRelease => silent Idle
        assert!(manager.check_auto(false));
        assert!(manager.tick());
        assert_eq!(*manager.status(), UpdateStatus::Idle);
        assert_eq!(manager.visible_toast_version(false), None);

        // Manual check -> Latest => displays Latest
        assert!(manager.check_now(false));
        assert!(manager.tick());
        assert_eq!(
            *manager.status(),
            UpdateStatus::Latest {
                current_version: crate::version::CURRENT_VERSION.into()
            }
        );

        // Manual check -> NoRelease => displays NoRelease
        assert!(manager.check_now(false));
        assert!(manager.tick());
        assert_eq!(*manager.status(), UpdateStatus::NoRelease);
    }

    #[test]
    fn retry_after_auto_check_failure_is_classified_as_manual_check() {
        let runtime = Arc::new(TestRuntime::new());
        // 1. Startup auto check fails
        runtime.queue_releases(Err("网络连接超时".into()));
        // 2. Manual retry gets Latest -> must NOT be silenced to Idle
        runtime.queue_releases(Ok((200, releases_json_latest())));
        // 3. Another auto check fails
        runtime.queue_releases(Err("速率限制".into()));
        // 4. Manual retry gets an update -> must NOT arm auto toast
        runtime.queue_releases(Ok((200, newer_release_json(1024, None))));

        let mut manager = UpdateManager::with_test_runtime(runtime, None);

        // Startup auto check fails
        assert!(manager.trigger_startup_check(true, false));
        assert!(manager.tick());
        assert!(matches!(
            manager.status(),
            UpdateStatus::Failed {
                can_retry: true,
                ..
            }
        ));
        assert_eq!(manager.visible_toast_version(false), None);

        // Retry via check_now -> Latest must be visible (manual classification)
        assert!(manager.check_now(false));
        assert!(manager.tick());
        assert_eq!(
            *manager.status(),
            UpdateStatus::Latest {
                current_version: crate::version::CURRENT_VERSION.into()
            }
        );

        // Auto check fails again, then Retry discovers an update -> no auto toast
        assert!(manager.check_auto(false));
        assert!(manager.tick());
        assert!(matches!(manager.status(), UpdateStatus::Failed { .. }));

        assert!(manager.check_now(false));
        assert!(manager.tick());
        assert!(matches!(
            manager.status(),
            UpdateStatus::UpdateAvailable(pkg) if pkg.latest_version == test_release_version(1)
        ));
        assert_eq!(manager.visible_toast_version(false), None);
    }

    #[test]
    fn toast_deduplicates_per_version_and_reappears_for_newer_release() {
        let runtime = Arc::new(TestRuntime::new());
        let first = test_release_version(1);
        let second = test_release_version(2);
        runtime.queue_releases(Ok((200, releases_json_for(&first, 1024, None))));
        runtime.queue_releases(Ok((200, releases_json_for(&first, 1024, None))));
        runtime.queue_releases(Ok((200, releases_json_for(&second, 1024, None))));

        let mut manager = UpdateManager::with_test_runtime(runtime, None);

        // Auto check discovers the first release -> toast visible off settings page, hidden on settings page
        assert!(manager.trigger_startup_check(true, false));
        assert!(manager.tick());
        assert_eq!(manager.visible_toast_version(false), Some(first.as_str()));
        assert_eq!(manager.visible_toast_version(true), None);

        // Dismiss the first release -> toast hidden
        manager.dismiss_toast();
        assert_eq!(manager.visible_toast_version(false), None);

        // Repeat auto check still sees the first release -> remains suppressed
        assert!(manager.check_auto(false));
        assert!(manager.tick());
        assert_eq!(manager.visible_toast_version(false), None);

        // Newer release discovered -> toast reappears!
        assert!(manager.check_auto(false));
        assert!(manager.tick());
        assert_eq!(manager.visible_toast_version(false), Some(second.as_str()));

        // Dismiss the second release -> suppressed again
        manager.dismiss_toast();
        assert_eq!(manager.visible_toast_version(false), None);
    }

    struct GatedReader {
        first_chunk: Option<Vec<u8>>,
        second_chunk: Option<Vec<u8>>,
        entered_gate_tx: Option<mpsc::Sender<()>>,
        release_gate_rx: mpsc::Receiver<()>,
    }

    impl Read for GatedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if let Some(chunk) = self.first_chunk.take() {
                let n = chunk.len().min(buf.len());
                buf[..n].copy_from_slice(&chunk[..n]);
                return Ok(n);
            }
            if let Some(tx) = self.entered_gate_tx.take() {
                let _ = tx.send(());
                let _ = self.release_gate_rx.recv_timeout(Duration::from_secs(5));
            }
            if let Some(chunk) = self.second_chunk.take() {
                let n = chunk.len().min(buf.len());
                buf[..n].copy_from_slice(&chunk[..n]);
                return Ok(n);
            }
            Ok(0)
        }
    }

    #[test]
    fn manager_prevents_duplicate_checks_and_downloads() {
        let (entered_tx, entered_rx) = channel();
        let (release_tx, release_rx) = channel();
        let release_rx = Arc::new(Mutex::new(release_rx));

        let runtime = Arc::new(
            TestRuntime::new()
                .with_threaded_spawner()
                .with_releases_handler(move |_| {
                    let _ = entered_tx.send(());
                    let _ = release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5));
                    Ok((200, releases_json_latest()))
                }),
        );
        let mut manager = UpdateManager::with_test_runtime(runtime, None);
        assert_eq!(*manager.status(), UpdateStatus::Idle);
        assert!(!manager.status().is_busy());

        assert!(manager.check_now(false));
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(manager.status().is_busy());

        assert!(!manager.check_now(false));
        assert!(!manager.check_auto(false));
        assert!(!manager.start_download());
        assert!(!manager.confirm_install(|| Ok(())));

        release_tx.send(()).unwrap();
        while manager.status().is_busy() {
            manager.tick();
            std::thread::yield_now();
        }
        assert!(matches!(manager.status(), UpdateStatus::Latest { .. }));
    }

    #[test]
    fn manager_cancel_during_verifying_cleans_staging_and_restores_available() {
        let payload = b"installer-cancelled-while-verifying";
        let expected_hash = hex::encode(Sha256::digest(payload));
        let (verifying_reached_tx, verifying_reached_rx) = channel();
        let (allow_verify_tx, allow_verify_rx) = channel();
        let allow_verify_rx = Arc::new(Mutex::new(allow_verify_rx));

        let runtime = Arc::new(
            TestRuntime::new()
                .with_releases(Ok((
                    200,
                    newer_release_json(payload.len() as u64, Some(&expected_hash)),
                )))
                .with_download_bytes(payload.to_vec())
                .with_open_file_handler(move |path| {
                    let _ = verifying_reached_tx.send(());
                    let _ = allow_verify_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5));
                    Ok(Box::new(std::fs::File::open(path)?))
                })
                .with_threaded_spawner(),
        );
        let mut manager = UpdateManager::with_test_runtime(runtime.clone(), None);
        assert!(manager.check_now(false));
        while manager.status().is_busy() {
            manager.tick();
            std::thread::yield_now();
        }
        assert!(matches!(
            manager.status(),
            UpdateStatus::UpdateAvailable(..)
        ));

        assert!(manager.start_download());
        verifying_reached_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert!(manager.tick());
        assert!(matches!(manager.status(), UpdateStatus::Verifying(..)));

        assert!(manager.cancel_download());
        assert!(matches!(manager.status(), UpdateStatus::Cancelling { .. }));
        assert!(!manager.cancel_download());

        allow_verify_tx.send(()).unwrap();
        while manager.active_task_id.is_some() {
            manager.tick();
            std::thread::yield_now();
        }
        assert!(matches!(
            manager.status(),
            UpdateStatus::UpdateAvailable(..)
        ));
        assert!(!runtime
            .update_dir_path()
            .join("devtoys-x86_64-pc-windows-msvc-setup.exe.task_1.tmp")
            .exists());
        assert!(!runtime
            .update_dir_path()
            .join("devtoys-x86_64-pc-windows-msvc-setup.exe")
            .exists());
    }

    #[test]
    fn manager_cleanup_failure_blocks_download_and_supports_retry() {
        let (entered_tx, entered_rx) = channel();
        let (release_tx, release_rx) = channel();
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let release_rx = Arc::new(Mutex::new(Some(release_rx)));

        let runtime = Arc::new(
            TestRuntime::new()
                .with_releases(Ok((
                    200,
                    newer_release_json(
                        23,
                        Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
                    ),
                )))
                .with_threaded_spawner()
                .with_download_factory(move |_| {
                    Ok(DownloadStream {
                        reader: Box::new(GatedReader {
                            first_chunk: Some(b"partial-bytes".to_vec()),
                            second_chunk: Some(b"more-bytes".to_vec()),
                            entered_gate_tx: entered_tx.lock().unwrap().take(),
                            release_gate_rx: release_rx.lock().unwrap().take().unwrap(),
                        }),
                        total_bytes: Some(23),
                    })
                }),
        );
        runtime.queue_remove_failure("文件正由另一进程使用");

        let mut manager = UpdateManager::with_test_runtime(runtime.clone(), None);
        assert!(manager.check_now(false));
        while manager.status().is_busy() {
            manager.tick();
            std::thread::yield_now();
        }
        assert!(matches!(
            manager.status(),
            UpdateStatus::UpdateAvailable(..)
        ));

        assert!(manager.start_download());
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        assert!(manager.cancel_download());
        assert!(matches!(manager.status(), UpdateStatus::Cancelling { .. }));
        release_tx.send(()).unwrap();

        while manager.active_task_id.is_some() {
            manager.tick();
            std::thread::yield_now();
        }

        let failed_file = match manager.status() {
            UpdateStatus::CleanupFailed {
                failed_path,
                reason,
                ..
            } => {
                assert!(failed_path.exists());
                assert!(reason.contains("文件正由另一进程使用"));
                failed_path.clone()
            }
            other => panic!("Expected CleanupFailed status, got {other:?}"),
        };

        // While in CleanupFailed, starting download or checking updates is blocked
        assert!(manager.status().is_busy());
        assert!(!manager.start_download());
        assert!(!manager.check_now(false));

        // First retry fails again -> remains in CleanupFailed
        runtime.queue_remove_failure("句柄尚未释放");
        assert!(!manager.retry_cleanup());
        assert!(matches!(
            manager.status(),
            UpdateStatus::CleanupFailed { reason, .. } if reason.contains("句柄尚未释放")
        ));
        assert!(failed_file.exists());

        // Second retry succeeds -> deletes file and restores UpdateAvailable
        assert!(manager.retry_cleanup());
        assert!(!failed_file.exists());
        assert!(matches!(
            manager.status(),
            UpdateStatus::UpdateAvailable(..)
        ));
        assert!(!manager.status().is_busy());
    }

    #[test]
    fn manager_deterministic_flow_download_a_cancel_reject_retry_download_b() {
        let final_payload = b"task-c-complete-installer-payload";
        let final_hash = hex::encode(Sha256::digest(final_payload));

        let (task_a_entered_tx, task_a_entered_rx) = channel();
        let (task_a_release_tx, task_a_release_rx) = channel();
        let (task_b_entered_tx, task_b_entered_rx) = channel();
        let (task_b_release_tx, task_b_release_rx) = channel();

        let task_a_pair = Arc::new(Mutex::new(Some((task_a_entered_tx, task_a_release_rx))));
        let task_b_pair = Arc::new(Mutex::new(Some((task_b_entered_tx, task_b_release_rx))));
        let attempt = Arc::new(AtomicUsize::new(0));
        let payload_c = final_payload.to_vec();

        let runtime = Arc::new(
            TestRuntime::new()
                .with_releases(Ok((
                    200,
                    newer_release_json(final_payload.len() as u64, Some(&final_hash)),
                )))
                .with_threaded_spawner()
                .with_download_factory(move |_| {
                    let n = attempt.fetch_add(1, Ordering::SeqCst) + 1;
                    match n {
                        1 => {
                            let (tx, rx) = task_a_pair.lock().unwrap().take().unwrap();
                            Ok(DownloadStream {
                                reader: Box::new(GatedReader {
                                    first_chunk: Some(b"task-a-1".to_vec()),
                                    second_chunk: Some(b"task-a-2".to_vec()),
                                    entered_gate_tx: Some(tx),
                                    release_gate_rx: rx,
                                }),
                                total_bytes: Some(16),
                            })
                        }
                        2 => {
                            let (tx, rx) = task_b_pair.lock().unwrap().take().unwrap();
                            Ok(DownloadStream {
                                reader: Box::new(GatedReader {
                                    first_chunk: Some(b"task-b-1".to_vec()),
                                    second_chunk: Some(b"task-b-2".to_vec()),
                                    entered_gate_tx: Some(tx),
                                    release_gate_rx: rx,
                                }),
                                total_bytes: Some(16),
                            })
                        }
                        3 => Ok(DownloadStream {
                            reader: Box::new(io::Cursor::new(payload_c.clone())),
                            total_bytes: Some(payload_c.len() as u64),
                        }),
                        other => panic!("Unexpected download attempt {other}"),
                    }
                }),
        );

        let mut manager = UpdateManager::with_test_runtime(runtime, None);
        assert!(manager.check_now(false));
        while manager.status().is_busy() {
            manager.tick();
            std::thread::yield_now();
        }
        assert!(matches!(
            manager.status(),
            UpdateStatus::UpdateAvailable(..)
        ));

        // 1. Start Download A (Task 1)
        assert!(manager.start_download());
        assert_eq!(manager.active_task_id, Some(1));
        assert!(matches!(manager.status(), UpdateStatus::Downloading { .. }));

        task_a_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();

        // 2. Cancel Download A -> enters Cancelling
        assert!(manager.cancel_download());
        assert!(matches!(manager.status(), UpdateStatus::Cancelling { .. }));

        // 3. During Cancelling, duplicate cancel and new download are rejected
        assert!(!manager.cancel_download());
        assert!(!manager.start_download());
        assert!(!manager.check_now(false));

        // 4. Release Task A so it observes cancel and completes cleanup
        task_a_release_tx.send(()).unwrap();
        while manager.active_task_id.is_some() {
            manager.tick();
            std::thread::yield_now();
        }
        assert!(matches!(
            manager.status(),
            UpdateStatus::UpdateAvailable(..)
        ));

        // 5. Start Download B (Task 2)
        assert!(manager.start_download());
        assert_eq!(manager.active_task_id, Some(2));
        task_b_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        manager.tick();
        assert!(matches!(manager.status(), UpdateStatus::Downloading { .. }));

        // 6. Stale late messages from Task 1 arrive during Task 2
        manager
            .sender
            .send(UpdateMsg::DownloadProgress {
                task_id: 1,
                downloaded: 9999,
                total: Some(9999),
            })
            .unwrap();
        manager
            .sender
            .send(UpdateMsg::Verifying { task_id: 1 })
            .unwrap();
        manager
            .sender
            .send(UpdateMsg::DownloadDone {
                task_id: 1,
                outcome: DownloadOutcome::Cancelled,
            })
            .unwrap();
        assert!(
            !manager.tick(),
            "Stale messages from Task 1 must be ignored"
        );
        assert!(matches!(manager.status(), UpdateStatus::Downloading { .. }));
        assert_eq!(manager.active_task_id, Some(2));

        // 7. Cancel Task B and let cleanup finish
        assert!(manager.cancel_download());
        assert!(matches!(manager.status(), UpdateStatus::Cancelling { .. }));
        task_b_release_tx.send(()).unwrap();
        while manager.active_task_id.is_some() {
            manager.tick();
            std::thread::yield_now();
        }
        assert!(matches!(
            manager.status(),
            UpdateStatus::UpdateAvailable(..)
        ));

        // 8. Start Download C (Task 3) and complete full download + SHA-256 verification
        assert!(manager.start_download());
        assert_eq!(manager.active_task_id, Some(3));
        while manager.active_task_id.is_some() {
            manager.tick();
            std::thread::yield_now();
        }
        assert!(matches!(
            manager.status(),
            UpdateStatus::ReadyToInstall { .. }
        ));

        // 9. Stale messages from Task 1 and Task 2 must not corrupt ReadyToInstall
        manager
            .sender
            .send(UpdateMsg::DownloadDone {
                task_id: 1,
                outcome: DownloadOutcome::Failed {
                    reason: "Late failure from task 1".into(),
                    can_retry: true,
                },
            })
            .unwrap();
        manager
            .sender
            .send(UpdateMsg::DownloadDone {
                task_id: 2,
                outcome: DownloadOutcome::Cancelled,
            })
            .unwrap();
        assert!(!manager.tick());
        assert!(matches!(
            manager.status(),
            UpdateStatus::ReadyToInstall { .. }
        ));
    }

    #[test]
    fn install_type_is_cached_across_repeated_queries() {
        let install_dir = PathBuf::from(r"C:\Program Files\DevToys");
        let runtime = Arc::new(
            TestRuntime::new().with_install_type(InstallType::Installed {
                install_dir: install_dir.clone(),
            }),
        );
        let manager = UpdateManager::with_test_runtime(runtime.clone(), None);

        for _ in 0..20 {
            assert_eq!(
                manager.install_type(),
                &InstallType::Installed {
                    install_dir: install_dir.clone()
                }
            );
        }
        assert_eq!(
            runtime.detect_install_type_calls(),
            1,
            "install eligibility probe must be cached per manager/process"
        );
    }

    #[test]
    fn manager_full_lifecycle_reaches_verifying_then_ready_confirms_and_installs() {
        let payload = b"verified-installer-binary-payload";
        let expected_hash = hex::encode(Sha256::digest(payload));
        let checksum_text = format!("{expected_hash}  devtoys-x86_64-pc-windows-msvc-setup.exe\n");

        let (verifying_reached_tx, verifying_reached_rx) = channel();
        let (allow_verify_tx, allow_verify_rx) = channel();
        let allow_verify_rx = Arc::new(Mutex::new(allow_verify_rx));

        let temp_install = tempfile::tempdir().unwrap();
        let runtime = Arc::new(
            TestRuntime::new()
                .with_install_type(InstallType::Installed {
                    install_dir: temp_install.path().to_path_buf(),
                })
                .with_releases(Ok((200, newer_release_json(payload.len() as u64, None))))
                .with_default_text(Ok(checksum_text))
                .with_download_bytes(payload.to_vec())
                .with_open_file_handler(move |path| {
                    let _ = verifying_reached_tx.send(());
                    let _ = allow_verify_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5));
                    Ok(Box::new(std::fs::File::open(path)?))
                })
                .with_threaded_spawner()
                .with_launch_handler(|_, _, handshake_file, _| {
                    std::fs::write(handshake_file, "READY\n").unwrap();
                    Ok(())
                }),
        );

        let repaints = Arc::new(AtomicUsize::new(0));
        let repaints_cb = repaints.clone();
        let mut manager = UpdateManager::with_test_runtime(
            runtime.clone(),
            Some(Arc::new(move || {
                repaints_cb.fetch_add(1, Ordering::Relaxed);
            })),
        );

        // 1. Check updates via runtime seam
        assert!(manager.check_now(false));
        assert_eq!(*manager.status(), UpdateStatus::Checking);
        while *manager.status() == UpdateStatus::Checking {
            manager.tick();
            std::thread::yield_now();
        }
        assert!(matches!(
            manager.status(),
            UpdateStatus::UpdateAvailable(pkg) if pkg.latest_version == test_release_version(1)
        ));

        // 2. Download -> deterministic Verifying -> ReadyToInstall
        assert!(manager.start_download());
        assert!(matches!(manager.status(), UpdateStatus::Downloading { .. }));

        verifying_reached_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker must emit Verifying before opening staging file for SHA-256");
        assert!(manager.tick());
        assert!(
            matches!(manager.status(), UpdateStatus::Verifying(pkg) if pkg.latest_version == test_release_version(1)),
            "Expected Verifying state, got {:?}",
            manager.status()
        );
        assert!(manager.status().is_downloading());

        allow_verify_tx.send(()).unwrap();
        while manager.active_task_id.is_some() {
            manager.tick();
            std::thread::yield_now();
        }

        let (target_version, installer_path, ready_sha256) = match manager.status().clone() {
            UpdateStatus::ReadyToInstall {
                target_version,
                installer_path,
                expected_sha256,
            } => (target_version, installer_path, expected_sha256),
            other => panic!("Expected ReadyToInstall, got {other:?}"),
        };
        assert_eq!(target_version, test_release_version(1));
        assert_eq!(ready_sha256, expected_hash);
        assert!(installer_path.exists());

        // 3. Open confirmation modal -> cancel -> reopen -> confirm install (FnOnce save closure)
        assert!(manager.request_install_confirmation());
        assert!(manager.is_install_confirmation_open());
        manager.cancel_install_confirmation();
        assert!(!manager.is_install_confirmation_open());
        assert!(matches!(
            manager.status(),
            UpdateStatus::ReadyToInstall { .. }
        ));

        assert!(manager.request_install_confirmation());
        let saved = Arc::new(AtomicBool::new(false));
        let saved_flag = saved.clone();
        let (install_saved_tx, install_saved_rx) = channel();
        let one_shot_token = String::from("persisted");
        assert!(manager.confirm_install(move || {
            drop(one_shot_token);
            saved_flag.store(true, Ordering::Relaxed);
            let _ = install_saved_tx.send(());
            Ok(())
        }));
        assert!(!manager.is_install_confirmation_open());

        install_saved_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        while !runtime.exited() {
            std::thread::yield_now();
        }
        assert!(saved.load(Ordering::Relaxed));
        assert!(runtime.exited());
        assert!(repaints.load(Ordering::Relaxed) >= 3);
        assert_eq!(runtime.detect_install_type_calls(), 1);
        assert!(runtime
            .launched_handshakes()
            .iter()
            .all(|path| !path.exists()));
    }

    #[test]
    fn portable_or_dev_branch_handles_local_actions_and_blocks_tampered_installer() {
        let payload = b"portable-installer-payload-bytes";
        let expected_hash = hex::encode(Sha256::digest(payload));
        let runtime = Arc::new(
            TestRuntime::new()
                .with_install_type(InstallType::PortableOrDev)
                .with_releases(Ok((
                    200,
                    newer_release_json(payload.len() as u64, Some(&expected_hash)),
                )))
                .with_download_bytes(payload.to_vec()),
        );
        let mut manager = UpdateManager::with_test_runtime(runtime.clone(), None);

        // Reach UpdateAvailable and verify release notes link
        assert!(manager.check_now(false));
        assert!(manager.tick());
        assert!(manager.open_release_page().is_ok());
        assert_eq!(
            runtime.opened_urls(),
            vec![format!(
                "https://github.com/JaminYe/devtoys-rs/releases/tag/v{}",
                test_release_version(1)
            )]
        );

        // Download to ReadyToInstall
        assert!(manager.start_download());
        assert!(manager.tick());
        let installer_path = match manager.status() {
            UpdateStatus::ReadyToInstall { installer_path, .. } => installer_path.clone(),
            other => panic!("Expected ReadyToInstall, got {other:?}"),
        };

        // Portable/dev build cannot open automated restart confirmation modal
        assert!(!manager.request_install_confirmation());
        assert!(!manager.is_install_confirmation_open());

        // Centralized releases page URL & open folder
        assert!(manager.open_release_page().is_ok());
        assert_eq!(
            runtime.opened_urls().last().map(String::as_str),
            Some(RELEASES_PAGE_URL)
        );
        assert!(manager.open_installer_folder().is_ok());
        assert_eq!(runtime.revealed_paths(), vec![installer_path.clone()]);

        // Running untampered local installer passes SHA-256 verification and launches
        assert!(manager.run_downloaded_installer().is_ok());
        assert_eq!(
            runtime.local_installer_launches(),
            vec![installer_path.clone()]
        );

        // Local installer spawn failure surfaces retryable Failed state
        runtime.set_local_installer_error(Some("启动本地安装包失败：权限不足".into()));
        let spawn_err = manager
            .run_downloaded_installer()
            .expect_err("spawn failure should surface error");
        assert!(spawn_err.contains("权限不足"));
        assert!(matches!(
            manager.status(),
            UpdateStatus::Failed {
                can_retry: true,
                ..
            }
        ));
        runtime.set_local_installer_error(None);

        // Re-download to ReadyToInstall, then tamper with file -> must block launch, delete file, and surface clear error
        assert!(manager.check_now(false));
        assert!(manager.tick());
        assert!(manager.start_download());
        assert!(manager.tick());
        let installer_path = match manager.status() {
            UpdateStatus::ReadyToInstall { installer_path, .. } => installer_path.clone(),
            other => panic!("Expected ReadyToInstall, got {other:?}"),
        };
        std::fs::write(&installer_path, b"malicious-tampered-bytes").unwrap();
        let err = manager
            .run_downloaded_installer()
            .expect_err("tampered local installer must be blocked");
        assert!(err.contains("摘要校验失败"));
        assert!(
            !installer_path.exists(),
            "tampered installer must be removed"
        );
        assert_eq!(
            runtime.local_installer_launches().len(),
            1,
            "tampered installer must never be spawned"
        );
        match manager.status() {
            UpdateStatus::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("摘要校验失败"));
            }
            other => panic!("Expected Failed after tamper detection, got {other:?}"),
        }

        // Defensive guard: calling confirm_install directly on PortableOrDev fails safely
        assert!(manager.check_now(false));
        assert!(manager.tick());
        assert!(manager.start_download());
        assert!(manager.tick());
        let saved = Arc::new(AtomicBool::new(false));
        let saved_flag = saved.clone();
        assert!(!manager.confirm_install(move || {
            saved_flag.store(true, Ordering::Relaxed);
            Ok(())
        }));
        assert!(!saved.load(Ordering::Relaxed));
        assert!(runtime.launched_handshakes().is_empty());
        assert!(!runtime.exited());
        match manager.status() {
            UpdateStatus::Failed { reason, can_retry } => {
                assert!(!can_retry);
                assert!(reason.contains("开发或便携版本"));
            }
            other => {
                panic!("Expected non-retryable Failed on portable confirm_install, got {other:?}")
            }
        }
    }

    #[test]
    fn confirm_install_settings_save_failure_aborts_cleanly_without_exiting() {
        let payload = b"installer-payload-save-failure";
        let expected_hash = hex::encode(Sha256::digest(payload));
        let temp_install = tempfile::tempdir().unwrap();
        let runtime = Arc::new(
            TestRuntime::new()
                .with_install_type(InstallType::Installed {
                    install_dir: temp_install.path().to_path_buf(),
                })
                .with_releases(Ok((
                    200,
                    newer_release_json(payload.len() as u64, Some(&expected_hash)),
                )))
                .with_download_bytes(payload.to_vec())
                .with_launch_handler(|_, _, handshake_file, _| {
                    std::fs::write(handshake_file, "READY\n").unwrap();
                    Ok(())
                }),
        );
        let mut manager = UpdateManager::with_test_runtime(runtime.clone(), None);

        assert!(manager.check_now(false));
        assert!(manager.tick());
        assert!(manager.start_download());
        assert!(manager.tick());
        assert!(manager.request_install_confirmation());

        assert!(manager.confirm_install(|| Err("磁盘空间不足".into())));
        assert!(manager.tick());

        assert!(!manager.status().is_busy());
        assert!(!manager.is_install_confirmation_open());
        assert!(!runtime.exited());
        match manager.status() {
            UpdateStatus::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("保存设置失败"));
                assert!(reason.contains("磁盘空间不足"));
            }
            other => panic!("Expected Failed on settings save error, got {other:?}"),
        }
        let handshakes = runtime.launched_handshakes();
        assert_eq!(handshakes.len(), 1);
        assert!(!handshakes[0].exists());
    }

    #[test]
    fn manager_install_handshake_timeout_reports_failure_and_cleans_handshake() {
        let payload = b"installer-bytes-timeout";
        let expected_hash = hex::encode(Sha256::digest(payload));
        let temp_install = tempfile::tempdir().unwrap();
        let runtime = Arc::new(
            TestRuntime::new()
                .with_install_type(InstallType::Installed {
                    install_dir: temp_install.path().to_path_buf(),
                })
                .with_releases(Ok((
                    200,
                    newer_release_json(payload.len() as u64, Some(&expected_hash)),
                )))
                .with_download_bytes(payload.to_vec()),
        );
        let mut manager = UpdateManager::with_test_runtime(runtime.clone(), None);

        assert!(manager.check_now(false));
        assert!(manager.tick());
        assert!(manager.start_download());
        assert!(manager.tick());

        let saved = Arc::new(AtomicBool::new(false));
        let saved_flag = saved.clone();

        // Synchronous TestRuntime + virtual clock: full 15s timeout completes in 0ms
        assert!(manager.confirm_install(move || {
            saved_flag.store(true, Ordering::Relaxed);
            Ok(())
        }));
        assert!(manager.tick());
        match manager.status() {
            UpdateStatus::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("安装程序就绪确认失败"));
                assert!(reason.contains("超时"));
            }
            other => panic!("Expected Failed after handshake timeout, got {other:?}"),
        }
        assert!(!saved.load(Ordering::Relaxed));
        assert!(!runtime.exited());
        let handshakes = runtime.launched_handshakes();
        assert_eq!(handshakes.len(), 1);
        assert!(!handshakes[0].exists());
    }

    #[test]
    fn manager_background_thread_spawn_failure_exits_busy_across_operations() {
        let payload = b"installer-bytes-spawn-failure";
        let expected_hash = hex::encode(Sha256::digest(payload));
        let fail_spawn = Arc::new(AtomicBool::new(true));
        let fail_flag = fail_spawn.clone();
        let temp_install = tempfile::tempdir().unwrap();

        let runtime = Arc::new(
            TestRuntime::new()
                .with_install_type(InstallType::Installed {
                    install_dir: temp_install.path().to_path_buf(),
                })
                .with_releases(Ok((
                    200,
                    newer_release_json(payload.len() as u64, Some(&expected_hash)),
                )))
                .with_download_bytes(payload.to_vec())
                .with_task_spawner(move |_, task| {
                    if fail_flag.load(Ordering::Relaxed) {
                        Err(io::Error::other("线程池资源已耗尽"))
                    } else {
                        task();
                        Ok(())
                    }
                }),
        );
        let mut manager = UpdateManager::with_test_runtime(runtime, None);

        // 1. Check spawn failure
        assert!(!manager.check_now(false));
        assert!(!manager.status().is_busy());
        match manager.status() {
            UpdateStatus::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("线程池资源已耗尽"));
            }
            other => panic!("Expected Failed, got {other:?}"),
        }

        // Reach UpdateAvailable cleanly, then fail download spawn
        fail_spawn.store(false, Ordering::Relaxed);
        assert!(manager.check_now(false));
        assert!(manager.tick());
        assert!(matches!(
            manager.status(),
            UpdateStatus::UpdateAvailable(..)
        ));

        fail_spawn.store(true, Ordering::Relaxed);
        assert!(!manager.start_download());
        assert!(!manager.status().is_busy());
        assert_eq!(manager.active_task_id, None);
        assert!(manager.cancel_token.is_none());
        match manager.status() {
            UpdateStatus::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("启动下载后台线程失败"));
                assert!(reason.contains("线程池资源已耗尽"));
            }
            other => panic!("Expected Failed status, got {other:?}"),
        }

        // Reach ReadyToInstall cleanly, then fail install spawn
        fail_spawn.store(false, Ordering::Relaxed);
        assert!(manager.check_now(false));
        assert!(manager.tick());
        assert!(manager.start_download());
        assert!(manager.tick());
        assert!(manager.request_install_confirmation());

        fail_spawn.store(true, Ordering::Relaxed);
        assert!(!manager.confirm_install(|| Ok(())));
        assert!(!manager.status().is_busy());
        assert!(!manager.is_install_confirmation_open());
        match manager.status() {
            UpdateStatus::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("启动安装后台线程失败"));
                assert!(reason.contains("线程池资源已耗尽"));
            }
            other => panic!("Expected Failed status, got {other:?}"),
        }
    }
}
