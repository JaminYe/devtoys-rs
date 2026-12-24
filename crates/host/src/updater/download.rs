//! Streaming download, progress tracking, and SHA-256 verification.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use super::client::ReleasePackage;
use super::runtime::UpdaterRuntime;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadEvent {
    Progress {
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Verifying,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DownloadOutcome {
    Success {
        installer_path: PathBuf,
        expected_sha256: String,
        target_version: String,
    },
    Cancelled,
    Failed {
        reason: String,
        can_retry: bool,
    },
    CleanupFailed {
        failed_path: PathBuf,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DownloadError {
    Cancelled,
    CleanupFailed {
        failed_path: PathBuf,
        reason: String,
    },
    Failed(String),
}

pub fn parse_checksums_txt(content: &str, target_filename: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() >= 2 {
            let hash = parts[0].trim().to_lowercase();
            let fname = parts[1].trim().trim_start_matches('*');
            if fname.eq_ignore_ascii_case(target_filename)
                && hash.len() == 64
                && hash.chars().all(|c| c.is_ascii_hexdigit())
            {
                return Some(hash);
            }
        }
    }
    None
}

enum HashReadError {
    Cancelled,
    Io(std::io::Error),
}

fn compute_sha256_from_reader(
    reader: &mut dyn Read,
    cancel: &AtomicBool,
) -> Result<String, HashReadError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(HashReadError::Cancelled);
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(HashReadError::Cancelled);
        }
        let n = reader.read(&mut buffer).map_err(HashReadError::Io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn compute_sha256(path: &Path) -> Result<String, std::io::Error> {
    let mut file = File::open(path)?;
    let never_cancel = AtomicBool::new(false);
    match compute_sha256_from_reader(&mut file, &never_cancel) {
        Ok(hash) => Ok(hash),
        Err(HashReadError::Io(err)) => Err(err),
        Err(HashReadError::Cancelled) => unreachable!("never_cancel is always false"),
    }
}

fn cleanup_part_file(runtime: &dyn UpdaterRuntime, path: &Path) -> Result<(), DownloadError> {
    if path.exists() {
        if let Err(cleanup_err) = runtime.remove_file(path) {
            return Err(DownloadError::CleanupFailed {
                failed_path: path.to_path_buf(),
                reason: format!("清理临时文件失败：{cleanup_err}"),
            });
        }
    }
    Ok(())
}

fn cleanup_staging_file(
    runtime: &dyn UpdaterRuntime,
    path: &Path,
    action_desc: &str,
) -> Result<(), DownloadOutcome> {
    if path.exists() {
        if let Err(err) = runtime.remove_file(path) {
            return Err(DownloadOutcome::CleanupFailed {
                failed_path: path.to_path_buf(),
                reason: format!("{action_desc}：{err}"),
            });
        }
    }
    Ok(())
}

fn stream_to_staging(
    runtime: &dyn UpdaterRuntime,
    url: &str,
    staging_dest: &Path,
    cancel: &AtomicBool,
    on_event: &impl Fn(DownloadEvent),
) -> Result<(), DownloadError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }

    let mut stream = runtime.open_download(url).map_err(DownloadError::Failed)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }

    let part_path = staging_dest.with_extension("part");
    if let Some(parent) = part_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let mut file = File::create(&part_path)
        .map_err(|e| DownloadError::Failed(format!("创建临时下载文件失败：{e}")))?;

    let mut buffer = [0u8; 64 * 1024];
    let mut downloaded: u64 = 0;

    let download_res = (|| -> Result<(), DownloadError> {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(DownloadError::Cancelled);
            }

            let n = stream
                .reader
                .read(&mut buffer)
                .map_err(|e| DownloadError::Failed(format!("数据流读取中断：{e}")))?;

            if n == 0 {
                break;
            }

            file.write_all(&buffer[..n])
                .map_err(|e| DownloadError::Failed(format!("写入临时文件失败：{e}")))?;

            downloaded += n as u64;
            on_event(DownloadEvent::Progress {
                downloaded_bytes: downloaded,
                total_bytes: stream.total_bytes,
            });
        }

        file.flush()
            .map_err(|e| DownloadError::Failed(format!("刷新文件缓冲区失败：{e}")))?;
        Ok(())
    })();

    drop(file);

    if let Err(err) = download_res {
        cleanup_part_file(runtime, &part_path)?;
        return Err(err);
    }

    if cancel.load(Ordering::Relaxed) {
        cleanup_part_file(runtime, &part_path)?;
        return Err(DownloadError::Cancelled);
    }

    if let Some(expected_size) = stream.total_bytes {
        if downloaded != expected_size {
            cleanup_part_file(runtime, &part_path)?;
            return Err(DownloadError::Failed(format!(
                "下载文件大小与 Content-Length 不符（已下载 {downloaded} 字节，预期 {expected_size} 字节）"
            )));
        }
    }

    if let Err(e) = fs::rename(&part_path, staging_dest) {
        cleanup_part_file(runtime, &part_path)?;
        return Err(DownloadError::Failed(format!("重命名下载文件失败：{e}")));
    }

    Ok(())
}

pub(super) fn download_and_verify(
    runtime: &dyn UpdaterRuntime,
    package: &ReleasePackage,
    task_id: u64,
    cancel: &AtomicBool,
    on_event: impl Fn(DownloadEvent),
) -> DownloadOutcome {
    let installer_asset = &package.asset;

    // 1. Resolve expected SHA-256 hash
    // Priority 1: Direct Release asset SHA-256 digest
    // Priority 2: Fallback to checksums.txt in the same release
    let expected_hash = match &installer_asset.sha256 {
        Some(hash) => hash.clone(),
        None => match package.checksum_asset.as_ref() {
            Some(cs_asset) => match runtime.fetch_text(&cs_asset.download_url) {
                Ok(content) => match parse_checksums_txt(&content, &installer_asset.name) {
                    Some(hash) => hash,
                    None => {
                        return DownloadOutcome::Failed {
                            reason: format!(
                                "校验文件 checksums.txt 中未包含安装包 {} 的 SHA-256 摘要",
                                installer_asset.name
                            ),
                            can_retry: true,
                        };
                    }
                },
                Err(e) => {
                    return DownloadOutcome::Failed {
                        reason: format!("获取校验文件失败：{e}"),
                        can_retry: true,
                    };
                }
            },
            None => {
                return DownloadOutcome::Failed {
                    reason: "此版本未提供 SHA-256 校验摘要或校验文件，禁止下载未经校验的安装包"
                        .into(),
                    can_retry: true,
                };
            }
        },
    };
    if cancel.load(Ordering::Relaxed) {
        return DownloadOutcome::Cancelled;
    }

    // 2. Stream download to task-specific staging file
    let target_dir = runtime.update_dir();
    let _ = fs::create_dir_all(&target_dir);
    let final_dest = target_dir.join(&installer_asset.name);
    let staging_dest = target_dir.join(format!("{}.task_{}.tmp", installer_asset.name, task_id));

    match stream_to_staging(
        runtime,
        &installer_asset.download_url,
        &staging_dest,
        cancel,
        &on_event,
    ) {
        Ok(()) => {}
        Err(DownloadError::CleanupFailed {
            failed_path,
            reason,
        }) => {
            return DownloadOutcome::CleanupFailed {
                failed_path,
                reason,
            };
        }
        Err(DownloadError::Cancelled) => {
            if let Err(outcome) = cleanup_staging_file(runtime, &staging_dest, "清理临时文件失败")
            {
                return outcome;
            }
            return DownloadOutcome::Cancelled;
        }
        Err(DownloadError::Failed(reason)) => {
            if let Err(outcome) = cleanup_staging_file(runtime, &staging_dest, "清理临时文件失败")
            {
                return outcome;
            }
            if cancel.load(Ordering::Relaxed) {
                return DownloadOutcome::Cancelled;
            }
            return DownloadOutcome::Failed {
                reason: format!("下载安装包失败：{reason}"),
                can_retry: true,
            };
        }
    }

    if cancel.load(Ordering::Relaxed) {
        if let Err(outcome) = cleanup_staging_file(runtime, &staging_dest, "清理临时文件失败")
        {
            return outcome;
        }
        return DownloadOutcome::Cancelled;
    }

    // 3. Notify verifying phase before computing SHA-256
    on_event(DownloadEvent::Verifying);

    let computed_hash = match runtime
        .open_file(&staging_dest)
        .map_err(HashReadError::Io)
        .and_then(|mut reader| compute_sha256_from_reader(&mut *reader, cancel))
    {
        Ok(h) => h,
        Err(HashReadError::Cancelled) => {
            if let Err(outcome) = cleanup_staging_file(runtime, &staging_dest, "清理临时文件失败")
            {
                return outcome;
            }
            return DownloadOutcome::Cancelled;
        }
        Err(HashReadError::Io(e)) => {
            if let Err(outcome) =
                cleanup_staging_file(runtime, &staging_dest, "校验失败后清理临时文件失败")
            {
                return outcome;
            }
            return DownloadOutcome::Failed {
                reason: format!("计算安装包 SHA-256 摘要失败：{e}"),
                can_retry: true,
            };
        }
    };

    if !computed_hash.eq_ignore_ascii_case(&expected_hash) {
        if let Err(outcome) =
            cleanup_staging_file(runtime, &staging_dest, "校验失败后清理损坏文件失败")
        {
            return outcome;
        }
        return DownloadOutcome::Failed {
            reason: format!(
                "SHA-256 校验不匹配：预期 {expected_hash}，实际计算得到 {computed_hash}，文件可能已损坏"
            ),
            can_retry: true,
        };
    }

    // Check cancellation after verification so a cancelled task never becomes ReadyToInstall
    if cancel.load(Ordering::Relaxed) {
        if let Err(outcome) = cleanup_staging_file(runtime, &staging_dest, "清理临时文件失败")
        {
            return outcome;
        }
        return DownloadOutcome::Cancelled;
    }

    // 4. Verified - promote staging file to final destination
    if let Err(e) = fs::rename(&staging_dest, &final_dest) {
        if let Err(outcome) =
            cleanup_staging_file(runtime, &staging_dest, "重命名失败后清理临时文件失败")
        {
            return outcome;
        }
        return DownloadOutcome::Failed {
            reason: format!("重命名已校验安装包失败：{e}"),
            can_retry: true,
        };
    }

    DownloadOutcome::Success {
        installer_path: final_dest,
        expected_sha256: expected_hash,
        target_version: package.latest_version.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::client::UpdateAsset;
    use super::super::runtime::test_support::TestRuntime;
    use super::super::runtime::DownloadStream;
    use super::*;
    use std::io;
    use std::sync::{Arc, Mutex};

    fn sample_package(
        name: &str,
        size: u64,
        sha256: Option<String>,
        with_checksum: bool,
    ) -> ReleasePackage {
        ReleasePackage {
            current_version: "0.1.0".into(),
            latest_version: "0.2.0".into(),
            release_url: "http://mock/release".into(),
            release_notes: None,
            asset: UpdateAsset {
                name: name.into(),
                download_url: "http://mock/setup.exe".into(),
                size,
                sha256,
            },
            checksum_asset: with_checksum.then(|| UpdateAsset {
                name: "checksums.txt".into(),
                download_url: "http://mock/checksums.txt".into(),
                size: 100,
                sha256: None,
            }),
        }
    }

    struct ChunkedCancelReader {
        chunks: Vec<Vec<u8>>,
        index: usize,
        cancel_after_chunk: Option<usize>,
        cancel: Arc<AtomicBool>,
    }

    impl Read for ChunkedCancelReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.index >= self.chunks.len() {
                return Ok(0);
            }
            let chunk = &self.chunks[self.index];
            let n = chunk.len().min(buf.len());
            buf[..n].copy_from_slice(&chunk[..n]);
            self.index += 1;
            if self.cancel_after_chunk == Some(self.index) {
                self.cancel.store(true, Ordering::Relaxed);
            }
            Ok(n)
        }
    }

    #[test]
    fn parse_checksums_various_formats() {
        let text = r#"
# devtoys checksums
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  devtoys-x86_64-pc-windows-msvc-setup.exe
2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae *devtoys-mac.tar.gz
"#;
        let found = parse_checksums_txt(text, "devtoys-x86_64-pc-windows-msvc-setup.exe");
        assert_eq!(
            found,
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into())
        );

        let found2 = parse_checksums_txt(text, "DEVTOYS-X86_64-PC-WINDOWS-MSVC-SETUP.EXE");
        assert_eq!(
            found2,
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into())
        );

        assert_eq!(parse_checksums_txt(text, "other.exe"), None);
    }

    #[test]
    fn download_emits_progress_then_verifying_before_final_install_ready() {
        let payload = b"devtoys-installer-binary-data";
        let expected_hash = hex::encode(Sha256::digest(payload));
        let checksum_text = format!("{expected_hash}  devtoys-x86_64-pc-windows-msvc-setup.exe\n");

        let runtime = TestRuntime::new()
            .with_default_text(Ok(checksum_text))
            .with_download_bytes(payload.to_vec());
        let package = sample_package(
            "devtoys-x86_64-pc-windows-msvc-setup.exe",
            payload.len() as u64,
            None,
            true,
        );
        let final_dest = runtime.update_dir_path().join(&package.asset.name);

        let cancel = AtomicBool::new(false);
        let events = Mutex::new(Vec::new());
        let final_exists_at_verifying = AtomicBool::new(true);

        let outcome = download_and_verify(&runtime, &package, 1, &cancel, |event| {
            if matches!(event, DownloadEvent::Verifying) {
                final_exists_at_verifying.store(final_dest.exists(), Ordering::Relaxed);
            }
            events.lock().unwrap().push(event);
        });

        match outcome {
            DownloadOutcome::Success {
                installer_path,
                expected_sha256,
                target_version,
            } => {
                assert_eq!(installer_path, final_dest);
                assert!(installer_path.exists());
                assert_eq!(expected_sha256, expected_hash);
                assert_eq!(target_version, "0.2.0");
            }
            other => panic!("Expected Success, got {other:?}"),
        }

        let recorded = events.into_inner().unwrap();
        assert_eq!(
            recorded,
            vec![
                DownloadEvent::Progress {
                    downloaded_bytes: payload.len() as u64,
                    total_bytes: Some(payload.len() as u64),
                },
                DownloadEvent::Verifying,
            ]
        );
        assert!(
            !final_exists_at_verifying.load(Ordering::Relaxed),
            "Verifying event must be emitted before final rename"
        );
    }

    #[test]
    fn download_corrupted_payload_fails_and_deletes_staging_preserving_other_final_dest() {
        let payload = b"task-1-corrupted-data";
        let bad_hash = "0000000000000000000000000000000000000000000000000000000000000000";

        let runtime = TestRuntime::new().with_download_bytes(payload.to_vec());
        let package = sample_package(
            "devtoys-setup.exe",
            payload.len() as u64,
            Some(bad_hash.into()),
            false,
        );
        fs::create_dir_all(runtime.update_dir_path()).unwrap();
        let final_dest = runtime.update_dir_path().join(&package.asset.name);
        fs::write(&final_dest, b"already-verified-installer-from-task-2").unwrap();

        let cancel = AtomicBool::new(false);
        let outcome = download_and_verify(&runtime, &package, 1, &cancel, |_| {});

        match outcome {
            DownloadOutcome::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("SHA-256 校验不匹配"));
            }
            other => panic!("Expected Failed, got {other:?}"),
        }
        let task_1_staging = runtime
            .update_dir_path()
            .join("devtoys-setup.exe.task_1.tmp");
        assert!(!task_1_staging.exists());
        assert_eq!(
            fs::read(&final_dest).unwrap(),
            b"already-verified-installer-from-task-2"
        );
    }

    #[test]
    fn download_cancelled_mid_stream_cleans_up_part_and_preserves_other_final_dest() {
        let cancel = Arc::new(AtomicBool::new(false));
        let reader_cancel = cancel.clone();
        let runtime = TestRuntime::new().with_download_factory(move |_| {
            Ok(DownloadStream {
                reader: Box::new(ChunkedCancelReader {
                    chunks: vec![b"first-chunk".to_vec(), b"second-chunk".to_vec()],
                    index: 0,
                    cancel_after_chunk: Some(1),
                    cancel: reader_cancel.clone(),
                }),
                total_bytes: Some(23),
            })
        });
        let package = sample_package(
            "devtoys-setup.exe",
            23,
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into()),
            false,
        );
        fs::create_dir_all(runtime.update_dir_path()).unwrap();
        let final_dest = runtime.update_dir_path().join(&package.asset.name);
        fs::write(&final_dest, b"already-verified-installer-from-task-2").unwrap();

        let events = Mutex::new(Vec::new());
        let outcome = download_and_verify(&runtime, &package, 1, &cancel, |ev| {
            events.lock().unwrap().push(ev);
        });

        assert_eq!(outcome, DownloadOutcome::Cancelled);
        assert!(
            !events
                .into_inner()
                .unwrap()
                .contains(&DownloadEvent::Verifying),
            "Cancelled stream must not enter Verifying"
        );
        assert!(!runtime
            .update_dir_path()
            .join("devtoys-setup.exe.task_1.part")
            .exists());
        assert!(!runtime
            .update_dir_path()
            .join("devtoys-setup.exe.task_1.tmp")
            .exists());
        assert_eq!(
            fs::read(&final_dest).unwrap(),
            b"already-verified-installer-from-task-2"
        );
    }

    #[test]
    fn download_part_cleanup_failure_returns_structured_cleanup_failed() {
        let cancel = Arc::new(AtomicBool::new(false));
        let reader_cancel = cancel.clone();
        let runtime = TestRuntime::new().with_download_factory(move |_| {
            Ok(DownloadStream {
                reader: Box::new(ChunkedCancelReader {
                    chunks: vec![b"partial".to_vec(), b"more".to_vec()],
                    index: 0,
                    cancel_after_chunk: Some(1),
                    cancel: reader_cancel.clone(),
                }),
                total_bytes: Some(11),
            })
        });
        runtime.queue_remove_failure("文件正由另一进程使用");

        let package = sample_package(
            "devtoys-setup.exe",
            11,
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into()),
            false,
        );

        let outcome = download_and_verify(&runtime, &package, 7, &cancel, |_| {});

        let expected_part = runtime
            .update_dir_path()
            .join("devtoys-setup.exe.task_7.part");
        match outcome {
            DownloadOutcome::CleanupFailed {
                failed_path,
                reason,
            } => {
                assert_eq!(failed_path, expected_part);
                assert!(reason.contains("清理临时文件失败"));
                assert!(reason.contains("文件正由另一进程使用"));
                assert!(failed_path.exists());
            }
            other => panic!("Expected CleanupFailed, got {other:?}"),
        }
    }

    #[test]
    fn download_cancelled_during_verifying_cleans_up_staging() {
        let payload = b"valid-installer-payload";
        let expected_hash = hex::encode(Sha256::digest(payload));
        let runtime = TestRuntime::new().with_download_bytes(payload.to_vec());
        let package = sample_package(
            "devtoys-setup.exe",
            payload.len() as u64,
            Some(expected_hash),
            false,
        );
        let cancel = AtomicBool::new(false);

        let outcome = download_and_verify(&runtime, &package, 3, &cancel, |ev| {
            if matches!(ev, DownloadEvent::Verifying) {
                cancel.store(true, Ordering::Relaxed);
            }
        });

        assert_eq!(outcome, DownloadOutcome::Cancelled);
        assert!(!runtime
            .update_dir_path()
            .join("devtoys-setup.exe.task_3.tmp")
            .exists());
        assert!(!runtime.update_dir_path().join("devtoys-setup.exe").exists());
    }

    #[test]
    fn download_content_length_mismatch_fails_and_cleans_up_part() {
        let runtime = TestRuntime::new().with_download_factory(|_| {
            Ok(DownloadStream {
                reader: Box::new(io::Cursor::new(b"short".to_vec())),
                total_bytes: Some(999),
            })
        });
        let package = sample_package(
            "devtoys-setup.exe",
            999,
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into()),
            false,
        );
        let cancel = AtomicBool::new(false);

        let outcome = download_and_verify(&runtime, &package, 2, &cancel, |_| {});

        match outcome {
            DownloadOutcome::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("Content-Length 不符"));
            }
            other => panic!("Expected Failed, got {other:?}"),
        }
        assert!(!runtime
            .update_dir_path()
            .join("devtoys-setup.exe.task_2.part")
            .exists());
    }

    #[test]
    fn download_missing_checksums_fails() {
        let runtime = TestRuntime::new().with_download_bytes(vec![]);
        let package = sample_package("devtoys-x86_64-pc-windows-msvc-setup.exe", 100, None, false);
        let cancel = AtomicBool::new(false);

        let outcome = download_and_verify(&runtime, &package, 1, &cancel, |_| {});

        match outcome {
            DownloadOutcome::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("未提供 SHA-256"));
            }
            other => panic!("Expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn download_uses_direct_sha256_digest_without_checksums_txt() {
        let payload = b"devtoys-installer-binary-data";
        let expected_hash = hex::encode(Sha256::digest(payload));
        let runtime = TestRuntime::new()
            .with_default_text(Err("Should not be fetched".into()))
            .with_download_bytes(payload.to_vec());
        let package = sample_package(
            "devtoys-x86_64-pc-windows-msvc-setup.exe",
            payload.len() as u64,
            Some(expected_hash.clone()),
            false,
        );
        let cancel = AtomicBool::new(false);

        let outcome = download_and_verify(&runtime, &package, 1, &cancel, |_| {});

        match outcome {
            DownloadOutcome::Success {
                installer_path,
                expected_sha256,
                target_version,
            } => {
                assert!(installer_path.exists());
                assert_eq!(expected_sha256, expected_hash);
                assert_eq!(target_version, "0.2.0");
            }
            other => panic!("Expected Success, got {other:?}"),
        }
    }
}
