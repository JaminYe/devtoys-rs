//! GitHub release checking and version comparison.

use serde::{Deserialize, Serialize};

use super::runtime::UpdaterRuntime;
use crate::version::SemVer;

pub const DEFAULT_RELEASES_URL: &str = "https://api.github.com/repos/JaminYe/devtoys-rs/releases";
pub const RELEASES_PAGE_URL: &str = "https://github.com/JaminYe/devtoys-rs/releases";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GitHubAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub digest: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    pub name: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    pub html_url: String,
    pub body: Option<String>,
    #[serde(default)]
    pub assets: Vec<GitHubAsset>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReleasePackage {
    pub current_version: String,
    pub latest_version: String,
    pub release_url: String,
    pub release_notes: Option<String>,
    pub asset: UpdateAsset,
    pub checksum_asset: Option<UpdateAsset>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CheckOutcome {
    Latest { current_version: String },
    UpdateAvailable(Box<ReleasePackage>),
    NoRelease,
    Failed { reason: String, can_retry: bool },
}

/// Evaluates a list of GitHub releases against the given current version.
pub fn evaluate_releases(
    releases: &[GitHubRelease],
    current_version: &SemVer,
    include_prerelease: bool,
) -> CheckOutcome {
    // 1. Filter out draft and (optionally) prerelease releases
    let mut candidate_releases: Vec<(&GitHubRelease, SemVer)> = Vec::new();
    for rel in releases {
        if rel.draft {
            continue;
        }
        if !include_prerelease && rel.prerelease {
            continue;
        }
        if let Ok(ver) = SemVer::parse(&rel.tag_name) {
            // Ignore pre-releases even if tag had prerelease identifier unless allowed
            if !include_prerelease && ver.is_prerelease() {
                continue;
            }
            candidate_releases.push((rel, ver));
        }
    }

    if candidate_releases.is_empty() {
        return CheckOutcome::NoRelease;
    }

    // 2. Sort by SemVer descending to find the highest candidate release
    candidate_releases.sort_by(|a, b| b.1.cmp(&a.1));

    let (latest_rel, latest_ver) = &candidate_releases[0];

    // 3. Prohibit downgrade: if latest <= current, we are up-to-date
    if !latest_ver.is_newer_than(current_version) {
        return CheckOutcome::Latest {
            current_version: current_version.to_string(),
        };
    }

    // 4. Look for matching Windows x64 setup executable asset
    let mut setup_asset = None;
    let mut checksum_asset = None;

    for asset in &latest_rel.assets {
        let name_lower = asset.name.to_lowercase();
        if is_windows_installer_asset(&name_lower) {
            let sha256 = asset
                .digest
                .as_deref()
                .and_then(|d| {
                    d.strip_prefix("sha256:")
                        .or(Some(d))
                        .map(|s| s.to_lowercase())
                })
                .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()));

            setup_asset = Some(UpdateAsset {
                name: asset.name.clone(),
                download_url: asset.browser_download_url.clone(),
                size: asset.size,
                sha256,
            });
        } else if is_checksum_asset(&name_lower) {
            checksum_asset = Some(UpdateAsset {
                name: asset.name.clone(),
                download_url: asset.browser_download_url.clone(),
                size: asset.size,
                sha256: None,
            });
        }
    }

    match setup_asset {
        Some(asset) => CheckOutcome::UpdateAvailable(Box::new(ReleasePackage {
            current_version: current_version.to_string(),
            latest_version: latest_ver.to_string(),
            release_url: latest_rel.html_url.clone(),
            release_notes: latest_rel.body.clone(),
            asset,
            checksum_asset,
        })),
        None => CheckOutcome::Failed {
            reason: format!(
                "最新版本 v{} 未包含适用于 Windows x64 的安装包资产",
                latest_ver
            ),
            can_retry: true,
        },
    }
}

pub(super) fn check_updates(
    runtime: &dyn UpdaterRuntime,
    url: &str,
    current_version: &SemVer,
    include_prerelease: bool,
) -> CheckOutcome {
    match runtime.get_releases(url) {
        Ok((200, body)) => match serde_json::from_str::<Vec<GitHubRelease>>(&body) {
            Ok(releases) => evaluate_releases(&releases, current_version, include_prerelease),
            Err(e) => CheckOutcome::Failed {
                reason: format!("解析 GitHub 发布数据失败：{e}"),
                can_retry: true,
            },
        },
        Ok((404, _)) => CheckOutcome::NoRelease,
        Ok((code, _)) => CheckOutcome::Failed {
            reason: format!("GitHub API 响应异常（状态码 {code}）"),
            can_retry: true,
        },
        Err(e) => CheckOutcome::Failed {
            reason: e,
            can_retry: true,
        },
    }
}

fn is_windows_installer_asset(name_lower: &str) -> bool {
    name_lower.ends_with(".exe")
        && (name_lower.contains("setup") || name_lower.contains("installer"))
        && (name_lower.contains("x86_64") || name_lower.contains("x64"))
}

fn is_checksum_asset(name_lower: &str) -> bool {
    name_lower == "checksums.txt" || name_lower.ends_with("checksums.txt")
}

#[cfg(test)]
mod tests {
    use super::super::runtime::test_support::TestRuntime;
    use super::*;

    fn sample_release(
        tag: &str,
        draft: bool,
        prerelease: bool,
        asset_names: &[&str],
    ) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.to_string(),
            name: Some(format!("Release {tag}")),
            draft,
            prerelease,
            html_url: format!("https://github.com/JaminYe/devtoys-rs/releases/tag/{tag}"),
            body: Some("Release notes".to_string()),
            assets: asset_names
                .iter()
                .map(|name| GitHubAsset {
                    name: (*name).to_string(),
                    browser_download_url: format!("https://github.com/download/{name}"),
                    size: 1024,
                    content_type: Some("application/octet-stream".into()),
                    digest: None,
                })
                .collect(),
        }
    }

    #[test]
    fn check_newer_version_available() {
        let releases = vec![sample_release(
            "v0.2.0",
            false,
            false,
            &["devtoys-x86_64-pc-windows-msvc-setup.exe", "checksums.txt"],
        )];
        let json = serde_json::to_string(&releases).unwrap();
        let runtime = TestRuntime::new().with_releases(Ok((200, json)));

        let current = SemVer::parse("0.1.0").unwrap();
        let outcome = check_updates(&runtime, "http://mock", &current, false);
        match outcome {
            CheckOutcome::UpdateAvailable(pkg) => {
                assert_eq!(pkg.latest_version, "0.2.0");
                assert_eq!(pkg.asset.name, "devtoys-x86_64-pc-windows-msvc-setup.exe");
                assert_eq!(pkg.checksum_asset.unwrap().name, "checksums.txt");
            }
            other => panic!("Expected UpdateAvailable, got {other:?}"),
        }
    }

    #[test]
    fn check_equal_version_is_latest() {
        let releases = vec![sample_release(
            "v0.1.0",
            false,
            false,
            &["devtoys-x86_64-pc-windows-msvc-setup.exe"],
        )];
        let json = serde_json::to_string(&releases).unwrap();
        let runtime = TestRuntime::new().with_releases(Ok((200, json)));

        let current = SemVer::parse("0.1.0").unwrap();
        let outcome = check_updates(&runtime, "http://mock", &current, false);
        assert_eq!(
            outcome,
            CheckOutcome::Latest {
                current_version: "0.1.0".into()
            }
        );
    }

    #[test]
    fn check_lower_version_prohibits_downgrade() {
        let releases = vec![sample_release(
            "v0.0.9",
            false,
            false,
            &["devtoys-x86_64-pc-windows-msvc-setup.exe"],
        )];
        let json = serde_json::to_string(&releases).unwrap();
        let runtime = TestRuntime::new().with_releases(Ok((200, json)));

        let current = SemVer::parse("0.1.0").unwrap();
        let outcome = check_updates(&runtime, "http://mock", &current, false);
        assert_eq!(
            outcome,
            CheckOutcome::Latest {
                current_version: "0.1.0".into()
            }
        );
    }

    #[test]
    fn check_filters_draft_and_prerelease() {
        let releases = vec![
            sample_release(
                "v0.3.0",
                true,
                false,
                &["devtoys-x86_64-pc-windows-msvc-setup.exe"],
            ),
            sample_release(
                "v0.2.5",
                false,
                true,
                &["devtoys-x86_64-pc-windows-msvc-setup.exe"],
            ),
            sample_release(
                "v0.1.0",
                false,
                false,
                &["devtoys-x86_64-pc-windows-msvc-setup.exe"],
            ),
        ];
        let json = serde_json::to_string(&releases).unwrap();
        let runtime = TestRuntime::new().with_releases(Ok((200, json)));

        let current = SemVer::parse("0.1.0").unwrap();
        let outcome = check_updates(&runtime, "http://mock", &current, false);
        assert_eq!(
            outcome,
            CheckOutcome::Latest {
                current_version: "0.1.0".into()
            }
        );
    }

    #[test]
    fn check_missing_windows_installer_asset() {
        let releases = vec![sample_release(
            "v0.2.0",
            false,
            false,
            &["devtoys-mac.tar.gz"],
        )];
        let json = serde_json::to_string(&releases).unwrap();
        let runtime = TestRuntime::new().with_releases(Ok((200, json)));

        let current = SemVer::parse("0.1.0").unwrap();
        let outcome = check_updates(&runtime, "http://mock", &current, false);
        match outcome {
            CheckOutcome::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("未包含适用于 Windows x64 的安装包资产"));
            }
            other => panic!("Expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn check_empty_releases_returns_no_release() {
        let runtime = TestRuntime::new().with_releases(Ok((200, "[]".into())));
        let current = SemVer::parse("0.1.0").unwrap();
        let outcome = check_updates(&runtime, "http://mock", &current, false);
        assert_eq!(outcome, CheckOutcome::NoRelease);
    }

    #[test]
    fn check_404_returns_no_release() {
        let runtime = TestRuntime::new().with_releases(Ok((404, "Not Found".into())));
        let current = SemVer::parse("0.1.0").unwrap();
        let outcome = check_updates(&runtime, "http://mock", &current, false);
        assert_eq!(outcome, CheckOutcome::NoRelease);
    }

    #[test]
    fn check_rate_limit_error() {
        let runtime = TestRuntime::new().with_releases(Err(
            "GitHub API 请求过于频繁（触发速率限制），请稍后重试".into(),
        ));
        let current = SemVer::parse("0.1.0").unwrap();
        let outcome = check_updates(&runtime, "http://mock", &current, false);
        match outcome {
            CheckOutcome::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("速率限制"));
            }
            other => panic!("Expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn check_network_error() {
        let runtime = TestRuntime::new().with_releases(Err(
            "网络连接超时或失败，请检查网络设置后重试：timeout".into(),
        ));
        let current = SemVer::parse("0.1.0").unwrap();
        let outcome = check_updates(&runtime, "http://mock", &current, false);
        match outcome {
            CheckOutcome::Failed { reason, can_retry } => {
                assert!(can_retry);
                assert!(reason.contains("网络连接超时"));
            }
            other => panic!("Expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn check_finds_prerelease_when_allowed() {
        let releases = vec![
            sample_release(
                "v0.2.3",
                false,
                true,
                &["devtoys-x86_64-pc-windows-msvc-setup.exe", "checksums.txt"],
            ),
            sample_release(
                "v0.1.0",
                false,
                false,
                &["devtoys-x86_64-pc-windows-msvc-setup.exe"],
            ),
        ];
        let json = serde_json::to_string(&releases).unwrap();
        let runtime = TestRuntime::new().with_releases(Ok((200, json)));

        let current = SemVer::parse("0.1.0").unwrap();
        let outcome = check_updates(&runtime, "http://mock", &current, true);
        match outcome {
            CheckOutcome::UpdateAvailable(pkg) => {
                assert_eq!(pkg.latest_version, "0.2.3");
            }
            other => panic!("Expected UpdateAvailable v0.2.3, got {other:?}"),
        }
    }
}
