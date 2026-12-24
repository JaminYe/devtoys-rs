//! Installation execution, pre-install verification, process handshake, and failure recovery.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::download::compute_sha256;
use super::runtime::UpdaterRuntime;

pub const INNO_APP_ID: &str = "{9E3C1D42-58A7-4B61-B0AE-F3621C79A5D8}";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallType {
    Installed { install_dir: PathBuf },
    PortableOrDev,
}

/// Detects whether current running binary belongs to an installed instance.
/// Cached for the lifetime of the process so repeated queries never re-spawn `reg.exe`.
pub fn detect_install_type() -> InstallType {
    static CACHED: OnceLock<InstallType> = OnceLock::new();
    CACHED.get_or_init(probe_install_type).clone()
}

fn probe_install_type() -> InstallType {
    if cfg!(debug_assertions) {
        return InstallType::PortableOrDev;
    }

    #[cfg(windows)]
    {
        let current_exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(_) => return InstallType::PortableOrDev,
        };

        let reg_keys = [
            format!(r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\{INNO_APP_ID}_is1"),
            format!(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\{INNO_APP_ID}_is1"),
            format!(
                r"HKLM\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\{INNO_APP_ID}_is1"
            ),
        ];

        for key in &reg_keys {
            if let Some(dir) = super::runtime::query_registry_sz(key, "InstallLocation") {
                let dir = PathBuf::from(dir);
                if is_subpath_of(&current_exe, &dir) {
                    return InstallType::Installed { install_dir: dir };
                }
            }
        }

        InstallType::PortableOrDev
    }

    #[cfg(not(windows))]
    {
        InstallType::PortableOrDev
    }
}

pub fn is_subpath_of(child: &Path, parent: &Path) -> bool {
    let child_can = child.canonicalize().unwrap_or_else(|_| child.to_path_buf());
    let parent_can = parent
        .canonicalize()
        .unwrap_or_else(|_| parent.to_path_buf());
    child_can.starts_with(parent_can)
}

/// Re-verifies installer SHA-256 checksum immediately before execution.
pub fn verify_installer_before_execution(
    installer_path: &Path,
    expected_sha256: &str,
) -> Result<(), String> {
    if !installer_path.exists() {
        return Err("待执行的安装包文件不存在，请重新下载".into());
    }

    let hash = compute_sha256(installer_path).map_err(|e| format!("重新校验安装包失败：{e}"))?;

    if !hash.eq_ignore_ascii_case(expected_sha256) {
        let _ = fs::remove_file(installer_path);
        return Err(format!(
            "待执行安装包摘要校验失败：预期 {expected_sha256}，实际 {hash}，文件可能已被篡改"
        ));
    }

    Ok(())
}

static HANDSHAKE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn create_handshake_file(dir: &Path) -> Result<PathBuf, String> {
    let _ = fs::create_dir_all(dir);
    let counter = HANDSHAKE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("handshake-{}-{}.txt", std::process::id(), counter));
    let mut file = File::create(&path).map_err(|e| format!("创建握手文件失败：{e}"))?;
    file.write_all(b"INIT\n")
        .map_err(|e| format!("初始化握手文件失败：{e}"))?;
    Ok(path)
}

fn wait_for_handshake(runtime: &dyn UpdaterRuntime, handshake_file: &Path) -> Result<(), String> {
    let start = runtime.now();
    let timeout = runtime.handshake_timeout();
    let poll_interval = runtime.handshake_poll_interval();
    loop {
        if let Ok(content) = fs::read_to_string(handshake_file) {
            if content.contains("READY") {
                return Ok(());
            } else if content.contains("ABORT") {
                return Err("安装程序握手返回中止信号".into());
            }
        }
        let elapsed = runtime.now().saturating_duration_since(start);
        if elapsed >= timeout {
            return Err("等待安装程序就绪握手超时".into());
        }
        let remaining = timeout.saturating_sub(elapsed);
        runtime.sleep(poll_interval.min(remaining));
    }
}

pub(super) fn execute_update_pipeline(
    runtime: &dyn UpdaterRuntime,
    installer_path: &Path,
    expected_sha256: &str,
    install_dir: &Path,
    save_settings: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    // 1. Re-verify SHA-256
    verify_installer_before_execution(installer_path, expected_sha256)?;

    // 2. Prepare handshake file
    let handshake_path = create_handshake_file(&runtime.handshake_dir())?;

    // 3. Launch installer process
    let pid = std::process::id();
    if let Err(e) = runtime.launch_installer(installer_path, install_dir, &handshake_path, pid) {
        let _ = runtime.remove_file(&handshake_path);
        return Err(e);
    }

    // 4. Wait for installer ready handshake
    if let Err(e) = wait_for_handshake(runtime, &handshake_path) {
        let _ = runtime.remove_file(&handshake_path);
        return Err(format!("安装程序就绪确认失败：{e}"));
    }

    // 5. Save settings before exit
    if let Err(e) = save_settings() {
        let _ = fs::write(&handshake_path, "ABORT\n");
        let _ = runtime.remove_file(&handshake_path);
        return Err(format!("保存设置失败，已中止安装以防数据丢失：{e}"));
    }

    // 6. Graceful exit
    let _ = runtime.remove_file(&handshake_path);
    runtime.exit_app();

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::runtime::test_support::TestRuntime;
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn pipeline_tampered_installer_is_rejected_and_removed_before_launch() {
        let dir = tempfile::tempdir().unwrap();
        let installer = dir.path().join("setup.exe");
        fs::write(&installer, b"valid-data").unwrap();
        let expected = compute_sha256(&installer).unwrap();

        // Tamper before installation starts
        fs::write(&installer, b"tampered-data").unwrap();

        let runtime = TestRuntime::in_dir(dir.path());
        let saved = Arc::new(AtomicBool::new(false));
        let saved_flag = saved.clone();

        let err = execute_update_pipeline(&runtime, &installer, &expected, dir.path(), move || {
            saved_flag.store(true, Ordering::Relaxed);
            Ok(())
        })
        .unwrap_err();

        assert!(err.contains("摘要校验失败"));
        assert!(!installer.exists(), "Tampered file must be removed");
        assert!(runtime.launched_handshakes().is_empty());
        assert!(!saved.load(Ordering::Relaxed));
        assert!(!runtime.exited());
    }

    #[test]
    fn pipeline_delayed_ready_handshake_saves_cleans_handshake_and_exits() {
        let dir = tempfile::tempdir().unwrap();
        let installer = dir.path().join("setup.exe");
        fs::write(&installer, b"setup-bytes").unwrap();
        let hash = compute_sha256(&installer).unwrap();

        let active_handshake: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let hs_for_launch = active_handshake.clone();
        let hs_for_sleep = active_handshake.clone();

        let runtime = TestRuntime::in_dir(dir.path())
            .with_launch_handler(move |_, _, handshake_file, _| {
                *hs_for_launch.lock().unwrap() = Some(handshake_file.to_path_buf());
                Ok(())
            })
            .with_on_sleep(move |call_idx, _| {
                if call_idx == 2 {
                    if let Some(path) = hs_for_sleep.lock().unwrap().as_ref() {
                        let _ = fs::write(path, "READY\n");
                    }
                }
            });

        let saved = Arc::new(AtomicBool::new(false));
        let saved_flag = saved.clone();

        let res = execute_update_pipeline(&runtime, &installer, &hash, dir.path(), move || {
            saved_flag.store(true, Ordering::Relaxed);
            Ok(())
        });

        assert!(res.is_ok());
        assert_eq!(runtime.sleep_calls(), 2);
        assert!(saved.load(Ordering::Relaxed));
        assert!(runtime.exited());

        let handshakes = runtime.launched_handshakes();
        assert_eq!(handshakes.len(), 1);
        assert!(
            !handshakes[0].exists(),
            "Handshake file must be cleaned up after success"
        );
    }

    #[test]
    fn pipeline_handshake_timeout_cleans_handshake_and_returns_readable_error() {
        let dir = tempfile::tempdir().unwrap();
        let installer = dir.path().join("setup.exe");
        fs::write(&installer, b"setup-bytes").unwrap();
        let hash = compute_sha256(&installer).unwrap();

        // Uses default 15s timeout / 100ms poll interval on deterministic virtual clock (0ms real wait)
        let runtime = TestRuntime::in_dir(dir.path());
        let saved = Arc::new(AtomicBool::new(false));
        let saved_flag = saved.clone();

        let err = execute_update_pipeline(&runtime, &installer, &hash, dir.path(), move || {
            saved_flag.store(true, Ordering::Relaxed);
            Ok(())
        })
        .unwrap_err();

        assert!(
            err.contains("安装程序就绪确认失败"),
            "Expected wrapped user-facing error, got: {err}"
        );
        assert!(err.contains("超时"), "Expected timeout reason, got: {err}");
        assert_eq!(runtime.sleep_calls(), 150);
        assert!(!saved.load(Ordering::Relaxed));
        assert!(!runtime.exited());

        let handshakes = runtime.launched_handshakes();
        assert_eq!(handshakes.len(), 1);
        assert!(
            !handshakes[0].exists(),
            "Handshake file must be removed after timeout"
        );
    }

    #[test]
    fn pipeline_handshake_abort_cleans_handshake_and_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let installer = dir.path().join("setup.exe");
        fs::write(&installer, b"setup-bytes").unwrap();
        let hash = compute_sha256(&installer).unwrap();

        let runtime =
            TestRuntime::in_dir(dir.path()).with_launch_handler(|_, _, handshake_file, _| {
                fs::write(handshake_file, "ABORT\n").unwrap();
                Ok(())
            });
        let saved = Arc::new(AtomicBool::new(false));
        let saved_flag = saved.clone();

        let err = execute_update_pipeline(&runtime, &installer, &hash, dir.path(), move || {
            saved_flag.store(true, Ordering::Relaxed);
            Ok(())
        })
        .unwrap_err();

        assert!(err.contains("安装程序就绪确认失败"));
        assert!(err.contains("中止信号"));
        assert!(!saved.load(Ordering::Relaxed));
        assert!(!runtime.exited());

        let handshakes = runtime.launched_handshakes();
        assert_eq!(handshakes.len(), 1);
        assert!(!handshakes[0].exists());
    }

    #[test]
    fn pipeline_settings_save_failure_aborts_and_does_not_exit() {
        let dir = tempfile::tempdir().unwrap();
        let installer = dir.path().join("setup.exe");
        fs::write(&installer, b"setup-bytes").unwrap();
        let hash = compute_sha256(&installer).unwrap();

        let runtime =
            TestRuntime::in_dir(dir.path()).with_launch_handler(|_, _, handshake_file, _| {
                fs::write(handshake_file, "READY\n").unwrap();
                Ok(())
            });
        let saved = Arc::new(AtomicBool::new(false));
        let saved_flag = saved.clone();

        let err = execute_update_pipeline(&runtime, &installer, &hash, dir.path(), move || {
            saved_flag.store(true, Ordering::Relaxed);
            Err("磁盘空间不足".into())
        })
        .unwrap_err();

        assert!(err.contains("保存设置失败"));
        assert!(saved.load(Ordering::Relaxed));
        assert!(
            !runtime.exited(),
            "App must NOT exit on settings save error"
        );
        let handshakes = runtime.launched_handshakes();
        assert_eq!(handshakes.len(), 1);
        assert!(!handshakes[0].exists());
    }

    #[test]
    fn pipeline_launch_failure_cleans_handshake_without_save_or_exit() {
        let dir = tempfile::tempdir().unwrap();
        let installer = dir.path().join("setup.exe");
        fs::write(&installer, b"setup-bytes").unwrap();
        let hash = compute_sha256(&installer).unwrap();

        let runtime = TestRuntime::in_dir(dir.path())
            .with_launch_handler(|_, _, _, _| Err("拒绝访问 (UAC 取消)".into()));
        let saved = Arc::new(AtomicBool::new(false));
        let saved_flag = saved.clone();

        let err = execute_update_pipeline(&runtime, &installer, &hash, dir.path(), move || {
            saved_flag.store(true, Ordering::Relaxed);
            Ok(())
        })
        .unwrap_err();

        assert!(err.contains("拒绝访问"));
        assert!(!saved.load(Ordering::Relaxed));
        assert!(!runtime.exited());

        let handshakes = runtime.launched_handshakes();
        assert_eq!(handshakes.len(), 1);
        assert!(
            !handshakes[0].exists(),
            "Handshake file must be cleaned up if installer launch fails"
        );
    }
}
