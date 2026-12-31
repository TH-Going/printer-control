use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;

pub const GITHUB_REPO: &str = "TH-Going/printer-control";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub has_update: bool,
    pub current_version: String,
    pub latest_version: String,
    pub release_name: String,
    pub release_notes: String,
    pub published_at: String,
    pub html_url: String,
    pub asset_name: Option<String>,
    pub asset_size: Option<u64>,
    pub download_url: Option<String>,
    pub repo_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateDownloadProgress {
    pub downloaded: u64,
    pub total: u64,
    pub percent: u8,
    pub stage: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    html_url: String,
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

/// Parse semantic version strings like `"v0.2.1"`, `"0.2.1"`, `"1.0.0-beta.1"` into `(major, minor, patch)`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let cleaned = raw.trim().trim_start_matches(['v', 'V']);
    let core = cleaned.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

/// Return true if `latest` is strictly newer than `current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

/// Select the best installer asset for the target OS/architecture.
fn pick_asset_for_platform<'a>(
    assets: &'a [GithubAsset],
    os: &str,
    arch: &str,
) -> Option<&'a GithubAsset> {
    if os == "windows" {
        // Prefer x64 NSIS setup.exe, then any .exe, then .msi
        assets
            .iter()
            .find(|a| {
                let n = a.name.to_lowercase();
                n.ends_with(".exe") && n.contains("setup")
            })
            .or_else(|| {
                assets
                    .iter()
                    .find(|a| a.name.to_lowercase().ends_with(".exe"))
            })
            .or_else(|| {
                assets
                    .iter()
                    .find(|a| a.name.to_lowercase().ends_with(".msi"))
            })
    } else if os == "macos" {
        let arch_keywords: &[&str] = if arch == "aarch64" {
            &["aarch64", "arm64", "apple-silicon"]
        } else {
            &["x64", "x86_64", "intel"]
        };
        assets
            .iter()
            .find(|a| {
                let n = a.name.to_lowercase();
                n.ends_with(".dmg") && arch_keywords.iter().any(|kw| n.contains(kw))
            })
            .or_else(|| {
                assets
                    .iter()
                    .find(|a| a.name.to_lowercase().ends_with(".dmg"))
            })
    } else {
        assets
            .iter()
            .find(|a| {
                let n = a.name.to_lowercase();
                n.ends_with(".appimage") || n.ends_with(".deb")
            })
    }
}

/// Optionally prepend a user-configured GitHub download acceleration prefix (e.g. `https://gh-proxy.com/`).
pub fn apply_github_proxy(url: &str, proxy_prefix: &str) -> String {
    let prefix = proxy_prefix.trim();
    if prefix.is_empty() {
        return url.to_string();
    }
    if prefix.ends_with('/') {
        format!("{prefix}{url}")
    } else {
        format!("{prefix}/{url}")
    }
}

fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(format!("PrinterRelay/{CURRENT_VERSION}"))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))
}

/// Extract tag name from GitHub `/releases/latest` 302 `Location` header (e.g. `.../releases/tag/v0.2.0`).
fn parse_tag_from_redirect_location(location: &str) -> Option<String> {
    let idx = location.find("/releases/tag/")?;
    let tail = &location[idx + "/releases/tag/".len()..];
    let tag = tail.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    }
}

/// Expected standard Tauri release asset filename for fallback when GitHub REST API is rate-limited.
fn expected_asset_name_for_platform(version_clean: &str, os: &str, arch: &str) -> Option<String> {
    if os == "windows" {
        Some(format!("PrinterRelay_{version_clean}_x64-setup.exe"))
    } else if os == "macos" {
        if arch == "aarch64" {
            Some(format!("PrinterRelay_{version_clean}_aarch64.dmg"))
        } else {
            Some(format!("PrinterRelay_{version_clean}_x64.dmg"))
        }
    } else {
        None
    }
}

/// Rate-limit-free fallback: follow single 302 redirect on `github.com/<repo>/releases/latest`.
async fn check_github_release_via_redirect(repo_url: &str) -> Result<UpdateCheckResult, String> {
    let no_redir = reqwest::Client::builder()
        .user_agent(format!("PrinterRelay/{CURRENT_VERSION}"))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))?;

    let latest_url = format!("https://github.com/{GITHUB_REPO}/releases/latest");
    let resp = no_redir
        .get(&latest_url)
        .send()
        .await
        .map_err(|e| format!("无法连接 GitHub 检查更新：{e}"))?;

    let loc = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let Some(tag_name) = parse_tag_from_redirect_location(loc) else {
        return Ok(UpdateCheckResult {
            has_update: false,
            current_version: CURRENT_VERSION.to_string(),
            latest_version: CURRENT_VERSION.to_string(),
            release_name: "尚无已发布的 Release".to_string(),
            release_notes: String::new(),
            published_at: String::new(),
            html_url: repo_url.to_string(),
            asset_name: None,
            asset_size: None,
            download_url: None,
            repo_url: repo_url.to_string(),
        });
    };

    let latest_clean = tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    let has_update = is_newer_version(CURRENT_VERSION, &tag_name);
    let asset_name =
        expected_asset_name_for_platform(&latest_clean, std::env::consts::OS, std::env::consts::ARCH);
    let download_url = asset_name.as_ref().map(|name| {
        format!("https://github.com/{GITHUB_REPO}/releases/download/{tag_name}/{name}")
    });
    let html_url = format!("https://github.com/{GITHUB_REPO}/releases/tag/{tag_name}");

    Ok(UpdateCheckResult {
        has_update,
        current_version: CURRENT_VERSION.to_string(),
        latest_version: latest_clean,
        release_name: tag_name,
        release_notes: String::new(),
        published_at: String::new(),
        html_url,
        asset_name,
        asset_size: None,
        download_url,
        repo_url: repo_url.to_string(),
    })
}

/// Query GitHub Releases `/latest` for `TH-Going/printer-control`.
/// Automatically falls back to the rate-limit-free web redirect endpoint if GitHub API returns 403/429.
pub async fn check_github_release() -> Result<UpdateCheckResult, String> {
    let client = build_http_client()?;
    let api_url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    let repo_url = format!("https://github.com/{GITHUB_REPO}/releases");

    let api_resp = client
        .get(&api_url)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(12))
        .send()
        .await;

    let resp = match api_resp {
        Ok(r) => r,
        Err(api_err) => {
            return check_github_release_via_redirect(&repo_url)
                .await
                .map_err(|_| format!("无法连接 GitHub 检查更新：{api_err}"));
        }
    };

    if resp.status().as_u16() == 404 {
        return Ok(UpdateCheckResult {
            has_update: false,
            current_version: CURRENT_VERSION.to_string(),
            latest_version: CURRENT_VERSION.to_string(),
            release_name: "尚无已发布的 Release".to_string(),
            release_notes: String::new(),
            published_at: String::new(),
            html_url: repo_url.clone(),
            asset_name: None,
            asset_size: None,
            download_url: None,
            repo_url,
        });
    }

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        if let Ok(fallback) = check_github_release_via_redirect(&repo_url).await {
            return Ok(fallback);
        }
        return Err(format!("GitHub API 返回异常状态码：HTTP {code}"));
    }

    let rel: GithubRelease = resp
        .json()
        .await
        .map_err(|e| format!("解析 GitHub Release 响应失败: {e}"))?;

    let latest_clean = rel.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    let has_update = is_newer_version(CURRENT_VERSION, &rel.tag_name);
    let asset = pick_asset_for_platform(&rel.assets, std::env::consts::OS, std::env::consts::ARCH);

    Ok(UpdateCheckResult {
        has_update,
        current_version: CURRENT_VERSION.to_string(),
        latest_version: latest_clean,
        release_name: rel.name.unwrap_or_else(|| rel.tag_name.clone()),
        release_notes: rel.body.unwrap_or_default().trim().to_string(),
        published_at: rel.published_at.unwrap_or_default(),
        html_url: rel.html_url,
        asset_name: asset.map(|a| a.name.clone()),
        asset_size: asset.map(|a| a.size),
        download_url: asset.map(|a| a.browser_download_url.clone()),
        repo_url,
    })
}

/// Download the matched installer asset with streaming progress events, then launch it.
pub async fn download_and_launch_update(
    app: &AppHandle,
    download_url: &str,
    asset_name: &str,
    proxy_prefix: &str,
) -> Result<String, String> {
    let effective_url = apply_github_proxy(download_url, proxy_prefix);
    let client = build_http_client()?;

    let _ = app.emit(
        "update-download-progress",
        UpdateDownloadProgress {
            downloaded: 0,
            total: 0,
            percent: 0,
            stage: "connecting".to_string(),
        },
    );

    let resp = client
        .get(&effective_url)
        .send()
        .await
        .map_err(|e| format!("下载更新包失败（可在高级设置配置 GitHub 加速前缀）：{e}"))?;

    if !resp.status().is_success() {
        return Err(format!("下载失败：HTTP {}", resp.status().as_u16()));
    }

    let total = resp.content_length().unwrap_or(0);
    let safe_name: String = asset_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let out_path: PathBuf = std::env::temp_dir().join(format!("PrinterRelay-update-{safe_name}"));
    let _ = tokio::fs::remove_file(&out_path).await;

    let mut file = tokio::fs::File::create(&out_path)
        .await
        .map_err(|e| format!("创建临时安装文件失败: {e}"))?;

    let mut downloaded: u64 = 0;
    let mut last_percent: u8 = 255;
    let mut stream = resp.bytes_stream();

    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| format!("下载中断：{e}"))?;
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
        downloaded += chunk.len() as u64;

        let percent = if total > 0 {
            ((downloaded.saturating_mul(100)) / total).min(100) as u8
        } else {
            0
        };
        if percent != last_percent || downloaded == total {
            last_percent = percent;
            let _ = app.emit(
                "update-download-progress",
                UpdateDownloadProgress {
                    downloaded,
                    total,
                    percent,
                    stage: "downloading".to_string(),
                },
            );
        }
    }

    file.flush()
        .await
        .map_err(|e| format!("保存安装文件失败: {e}"))?;
    drop(file);

    let _ = app.emit(
        "update-download-progress",
        UpdateDownloadProgress {
            downloaded,
            total: if total > 0 { total } else { downloaded },
            percent: 100,
            stage: "launching".to_string(),
        },
    );

    launch_downloaded_installer(&out_path)?;

    // On Windows NSIS installs over the running exe, so exit current app shortly after launching setup
    #[cfg(windows)]
    {
        let app_handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(900)).await;
            app_handle.exit(0);
        });
    }

    Ok(out_path.display().to_string())
}

fn launch_downloaded_installer(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        std::process::Command::new(path)
            .spawn()
            .map_err(|e| format!("启动新版本安装包失败: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(path)
            .spawn()
            .map_err(|e| format!("打开新版 DMG 失败: {e}"))?;
        Ok(())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map_err(|e| format!("打开更新文件失败: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_correctly() {
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.1.9", "v0.1.10"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
    }

    #[test]
    fn picks_platform_installer_asset() {
        let assets = vec![
            GithubAsset {
                name: "PrinterRelay_0.2.0_x64-setup.exe".into(),
                size: 32_000_000,
                browser_download_url: "https://example.com/win.exe".into(),
            },
            GithubAsset {
                name: "PrinterRelay_0.2.0_aarch64.dmg".into(),
                size: 5_000_000,
                browser_download_url: "https://example.com/arm.dmg".into(),
            },
            GithubAsset {
                name: "PrinterRelay_0.2.0_x64.dmg".into(),
                size: 5_200_000,
                browser_download_url: "https://example.com/intel.dmg".into(),
            },
        ];

        assert_eq!(
            pick_asset_for_platform(&assets, "windows", "x86_64")
                .unwrap()
                .name,
            "PrinterRelay_0.2.0_x64-setup.exe"
        );
        assert_eq!(
            pick_asset_for_platform(&assets, "macos", "aarch64")
                .unwrap()
                .name,
            "PrinterRelay_0.2.0_aarch64.dmg"
        );
        assert_eq!(
            pick_asset_for_platform(&assets, "macos", "x86_64")
                .unwrap()
                .name,
            "PrinterRelay_0.2.0_x64.dmg"
        );
    }

    #[test]
    fn applies_optional_github_proxy() {
        assert_eq!(
            apply_github_proxy("https://github.com/a/b.exe", ""),
            "https://github.com/a/b.exe"
        );
        assert_eq!(
            apply_github_proxy("https://github.com/a/b.exe", "https://gh-proxy.com"),
            "https://gh-proxy.com/https://github.com/a/b.exe"
        );
        assert_eq!(
            apply_github_proxy("https://github.com/a/b.exe", "https://gh-proxy.com/"),
            "https://gh-proxy.com/https://github.com/a/b.exe"
        );
    }

    #[test]
    fn parses_redirect_tag_and_builds_fallback_asset_name() {
        assert_eq!(
            parse_tag_from_redirect_location(
                "https://github.com/TH-Going/printer-control/releases/tag/v0.2.0"
            )
            .as_deref(),
            Some("v0.2.0")
        );
        assert_eq!(
            parse_tag_from_redirect_location(
                "https://github.com/TH-Going/printer-control/releases"
            ),
            None
        );
        assert_eq!(
            expected_asset_name_for_platform("0.2.0", "windows", "x86_64").as_deref(),
            Some("PrinterRelay_0.2.0_x64-setup.exe")
        );
        assert_eq!(
            expected_asset_name_for_platform("0.2.0", "macos", "aarch64").as_deref(),
            Some("PrinterRelay_0.2.0_aarch64.dmg")
        );
        assert_eq!(
            expected_asset_name_for_platform("0.2.0", "macos", "x86_64").as_deref(),
            Some("PrinterRelay_0.2.0_x64.dmg")
        );
    }
}
