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

    #[cfg(target_os = "macos")]
    {
        let _ = app.emit(
            "update-download-progress",
            UpdateDownloadProgress {
                downloaded,
                total: if total > 0 { total } else { downloaded },
                percent: 100,
                stage: "installing".to_string(),
            },
        );
        let dmg_for_task = out_path.clone();
        let app_for_emit = app.clone();
        let target_installed = tokio::task::spawn_blocking(move || {
            install_macos_dmg_and_schedule_relaunch(&dmg_for_task, &app_for_emit, downloaded, total)
        })
        .await
        .map_err(|e| format!("安装线程异常: {e}"))??;

        let app_handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(350)).await;
            app_handle.exit(0);
        });
        return Ok(target_installed);
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = app.emit(
            "update-download-progress",
            UpdateDownloadProgress {
                downloaded,
                total: if total > 0 { total } else { downloaded },
                percent: 100,
                stage: "launching".to_string(),
            },
        );

        let path_for_launch = out_path.clone();
        tokio::task::spawn_blocking(move || launch_downloaded_installer(&path_for_launch))
            .await
            .map_err(|e| format!("拉起安装程序失败: {e}"))??;

        // Exit current app shortly after spawning detached updater script so NSIS /S can cleanly overwrite the exe
        #[cfg(windows)]
        {
            let app_handle = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(350)).await;
                app_handle.exit(0);
            });
        }

        Ok(out_path.display().to_string())
    }
}

/// Build a detached PowerShell silent-upgrade script for Windows NSIS installers (`/S`).
/// Waits for current process exit, runs NSIS silently without uninstall/wizard prompts,
/// cleans up the temp installer, and auto-relaunches the updated app.
pub fn build_windows_silent_upgrade_script(
    old_pid: u32,
    installer_path: &std::path::Path,
    relaunch_exe: &std::path::Path,
) -> String {
    let inst = installer_path.to_string_lossy().replace('\'', "''");
    let exe = relaunch_exe.to_string_lossy().replace('\'', "''");
    format!(
        "$ErrorActionPreference='SilentlyContinue'; \
         for ($i=0; $i -lt 40; $i++) {{ if (-not (Get-Process -Id {old_pid} -ErrorAction SilentlyContinue)) {{ break }}; Start-Sleep -Milliseconds 200 }}; \
         $p = Start-Process -FilePath '{inst}' -ArgumentList '/S' -Wait -PassThru; \
         Remove-Item -Path '{inst}' -Force -ErrorAction SilentlyContinue; \
         Start-Sleep -Milliseconds 500; \
         $target = '{exe}'; \
         if (-not (Test-Path $target)) {{ $target = Join-Path $env:ProgramFiles 'PrinterRelay\\printer-relay-desktop.exe' }}; \
         if (Test-Path $target) {{ \
           $alreadyRunning = Get-Process -Name 'printer-relay-desktop' -ErrorAction SilentlyContinue; \
           if (-not $alreadyRunning) {{ Start-Process -FilePath $target }} \
         }}"
    )
}

#[cfg(windows)]
fn encode_ps_utf16le_base64(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for u in script.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i] as u32;
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] as u32 } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < bytes.len() {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

/// Shell single-quote helper for safe macOS shell invocation.
pub fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Resolve the macOS `.app` bundle path from an executable path.
/// Falls back to `/Applications/PrinterRelay.app` when running in dev mode or from a read-only `/Volumes/` mount.
pub fn resolve_macos_app_bundle_path(exe_path: &std::path::Path) -> PathBuf {
    let default_target = PathBuf::from("/Applications/PrinterRelay.app");
    let exe_str = exe_path.to_string_lossy();
    if exe_str.starts_with("/Volumes/") {
        return default_target;
    }
    for anc in exe_path.ancestors() {
        if anc
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("app"))
            .unwrap_or(false)
        {
            return anc.to_path_buf();
        }
    }
    default_target
}

/// Build an atomic macOS `.app` replacement script with automatic rollback on failure and quarantine cleanup.
pub fn build_macos_replace_shell_script(
    wait_pid: Option<u32>,
    staged_app: &std::path::Path,
    target_app: &std::path::Path,
    cleanup_dir: &std::path::Path,
    relaunch: bool,
) -> String {
    let staged_q = shell_single_quote(&staged_app.to_string_lossy());
    let target_q = shell_single_quote(&target_app.to_string_lossy());
    let backup_q = shell_single_quote(&format!("{}.old", target_app.to_string_lossy()));
    let cleanup_q = shell_single_quote(&cleanup_dir.to_string_lossy());

    let mut script = String::from("set -e\n");
    if let Some(pid) = wait_pid {
        script.push_str(&format!(
            "for _ in $(seq 1 30); do kill -0 {pid} 2>/dev/null || break; sleep 0.2; done\n"
        ));
    }
    script.push_str(&format!(
        "STAGED={staged_q}\n\
         TARGET={target_q}\n\
         BACKUP={backup_q}\n\
         CLEANUP={cleanup_q}\n\
         rm -rf \"$BACKUP\"\n\
         if [ -d \"$TARGET\" ]; then mv \"$TARGET\" \"$BACKUP\"; fi\n\
         if ! (mv \"$STAGED\" \"$TARGET\" 2>/dev/null || ditto \"$STAGED\" \"$TARGET\"); then\n\
           rm -rf \"$TARGET\"\n\
           if [ -d \"$BACKUP\" ]; then mv \"$BACKUP\" \"$TARGET\"; fi\n\
           exit 1\n\
         fi\n\
         xattr -cr \"$TARGET\" 2>/dev/null || true\n\
         rm -rf \"$BACKUP\" \"$CLEANUP\"\n"
    ));
    if relaunch {
        script.push_str("open -n \"$TARGET\"\n");
    }
    script
}

#[cfg(target_os = "macos")]
fn install_macos_dmg_and_schedule_relaunch(
    dmg_path: &std::path::Path,
    app: &AppHandle,
    downloaded: u64,
    total: u64,
) -> Result<String, String> {
    use std::process::{Command, Stdio};

    let pid = std::process::id();
    let mount_dir = std::env::temp_dir().join(format!("printer-relay-mnt-{pid}"));
    let stage_root = std::env::temp_dir().join(format!("printer-relay-stage-{pid}"));
    let _ = std::fs::remove_dir_all(&mount_dir);
    let _ = std::fs::remove_dir_all(&stage_root);
    std::fs::create_dir_all(&mount_dir).map_err(|e| format!("创建临时挂载目录失败: {e}"))?;
    std::fs::create_dir_all(&stage_root).map_err(|e| format!("创建临时解压目录失败: {e}"))?;

    // Clear quarantine flag on downloaded DMG before attaching to avoid slow Gatekeeper modal
    let _ = Command::new("xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(dmg_path)
        .output();

    let attach = Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mount_dir)
        .arg(dmg_path)
        .output()
        .map_err(|e| format!("挂载新版 DMG 失败: {e}"))?;

    if !attach.status.success() {
        let _ = std::fs::remove_dir_all(&mount_dir);
        let _ = std::fs::remove_dir_all(&stage_root);
        let err = String::from_utf8_lossy(&attach.stderr).trim().to_string();
        return Err(format!("挂载新版 DMG 失败：{err}"));
    }

    // Locate *.app inside mounted DMG
    let src_app = std::fs::read_dir(&mount_dir)
        .ok()
        .and_then(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| {
                    p.is_dir()
                        && p.extension()
                            .and_then(|s| s.to_str())
                            .map(|s| s.eq_ignore_ascii_case("app"))
                            .unwrap_or(false)
                })
        });

    let Some(src_app) = src_app else {
        let _ = Command::new("hdiutil")
            .args(["detach", "-force"])
            .arg(&mount_dir)
            .output();
        let _ = std::fs::remove_dir_all(&mount_dir);
        let _ = std::fs::remove_dir_all(&stage_root);
        return Err("新版 DMG 内未找到 .app 程序包".to_string());
    };

    let app_name = src_app
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("PrinterRelay.app"));
    let staged_app = stage_root.join(&app_name);

    let copy_out = Command::new("ditto")
        .arg(&src_app)
        .arg(&staged_app)
        .output()
        .map_err(|e| format!("解压新版程序包失败: {e}"))?;

    // Always detach DMG and delete downloaded .dmg immediately after staging
    let _ = Command::new("hdiutil")
        .args(["detach", "-force"])
        .arg(&mount_dir)
        .output();
    let _ = std::fs::remove_dir_all(&mount_dir);
    let _ = std::fs::remove_file(dmg_path);

    if !copy_out.status.success() || !staged_app.join("Contents/MacOS").is_dir() {
        let _ = std::fs::remove_dir_all(&stage_root);
        let err = String::from_utf8_lossy(&copy_out.stderr).trim().to_string();
        return Err(format!("复制新版程序失败：{err}"));
    }

    let _ = Command::new("xattr").args(["-cr"]).arg(&staged_app).output();

    let target_app = std::env::current_exe()
        .map(|p| resolve_macos_app_bundle_path(&p))
        .unwrap_or_else(|_| PathBuf::from("/Applications/PrinterRelay.app"));

    // Probe real write permission on target parent directory (and existing target if present)
    let parent_dir = target_app
        .parent()
        .unwrap_or_else(|| std::path::Path::new("/Applications"));
    let probe_file = parent_dir.join(format!(".printer-relay-write-probe-{pid}"));
    let can_write_directly = std::fs::write(&probe_file, b"ok")
        .map(|_| {
            let _ = std::fs::remove_file(&probe_file);
            true
        })
        .unwrap_or(false)
        && (!target_app.exists() || {
            let target_probe = target_app.join(format!(".printer-relay-probe-{pid}"));
            std::fs::write(&target_probe, b"ok")
                .map(|_| {
                    let _ = std::fs::remove_file(&target_probe);
                    true
                })
                .unwrap_or(false)
        });

    if can_write_directly {
        let _ = app.emit(
            "update-download-progress",
            UpdateDownloadProgress {
                downloaded,
                total: if total > 0 { total } else { downloaded },
                percent: 100,
                stage: "launching".to_string(),
            },
        );
        let bg_script =
            build_macos_replace_shell_script(Some(pid), &staged_app, &target_app, &stage_root, true);
        Command::new("sh")
            .args(["-c", &bg_script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("启动后台更新脚本失败: {e}"))?;
        Ok(target_app.display().to_string())
    } else {
        // Need administrator privileges to replace /Applications/PrinterRelay.app
        let admin_script =
            build_macos_replace_shell_script(None, &staged_app, &target_app, &stage_root, false);
        let script_file = stage_root.join("apply-update.sh");
        std::fs::write(&script_file, &admin_script)
            .map_err(|e| format!("写入临时更新脚本失败: {e}"))?;
        let run_cmd = format!("sh {}", shell_single_quote(&script_file.to_string_lossy()));
        let escaped = run_cmd.replace('\\', "\\\\").replace('"', "\\\"");
        let osa = format!("do shell script \"{escaped}\" with administrator privileges");
        let osa_out = Command::new("osascript")
            .args(["-e", &osa])
            .output()
            .map_err(|e| format!("拉起 macOS 管理员授权失败: {e}"))?;
        if !osa_out.status.success() {
            let _ = std::fs::remove_dir_all(&stage_root);
            let err = String::from_utf8_lossy(&osa_out.stderr).trim().to_string();
            return Err(if err.is_empty() {
                "已取消管理员授权，未能替换旧版应用".to_string()
            } else {
                format!("覆盖安装失败：{err}")
            });
        }

        let _ = app.emit(
            "update-download-progress",
            UpdateDownloadProgress {
                downloaded,
                total: if total > 0 { total } else { downloaded },
                percent: 100,
                stage: "launching".to_string(),
            },
        );
        let relaunch_cmd = format!(
            "sleep 0.6 && open -n {}",
            shell_single_quote(&target_app.to_string_lossy())
        );
        let _ = Command::new("sh")
            .args(["-c", &relaunch_cmd])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        Ok(target_app.display().to_string())
    }
}

#[cfg(not(target_os = "macos"))]
fn launch_downloaded_installer(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let pid = std::process::id();
        let current_exe = std::env::current_exe()
            .unwrap_or_else(|_| PathBuf::from(r"C:\Program Files\PrinterRelay\printer-relay-desktop.exe"));
        let script = build_windows_silent_upgrade_script(pid, path, &current_exe);
        let encoded = encode_ps_utf16le_base64(&script);

        // Elevate once (if needed) so silent NSIS `/S` installs cleanly into Program Files without wizard prompts.
        // Wait only for the UAC handoff (not for NSIS completion) so cancelling UAC aborts cleanly without exiting the app.
        let launcher = format!(
            "try {{ Start-Process powershell.exe -Verb RunAs -WindowStyle Hidden -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-EncodedCommand','{encoded}'); exit 0 }} catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 1223 }}"
        );
        let out = std::process::Command::new("powershell.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-NoProfile", "-Command", &launcher])
            .output()
            .map_err(|e| format!("启动静默更新程序失败: {e}"))?;
        if !out.status.success() {
            if out.status.code() == Some(1223) {
                return Err("已取消管理员授权，未执行覆盖更新".to_string());
            }
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if err.is_empty() {
                "启动静默更新程序失败".to_string()
            } else {
                format!("启动静默更新程序失败：{err}")
            });
        }
        Ok(())
    }
    #[cfg(not(windows))]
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

    #[test]
    fn resolves_macos_app_bundle_and_builds_safe_replace_script() {
        assert_eq!(
            resolve_macos_app_bundle_path(std::path::Path::new(
                "/Applications/PrinterRelay.app/Contents/MacOS/printer-relay-desktop"
            )),
            PathBuf::from("/Applications/PrinterRelay.app")
        );
        assert_eq!(
            resolve_macos_app_bundle_path(std::path::Path::new(
                "/Volumes/PrinterRelay/PrinterRelay.app/Contents/MacOS/printer-relay-desktop"
            )),
            PathBuf::from("/Applications/PrinterRelay.app")
        );
        let script = build_macos_replace_shell_script(
            Some(12345),
            std::path::Path::new("/tmp/stage/PrinterRelay.app"),
            std::path::Path::new("/Applications/PrinterRelay.app"),
            std::path::Path::new("/tmp/stage"),
            true,
        );
        assert!(script.contains("kill -0 12345"));
        assert!(script.contains("xattr -cr \"$TARGET\""));
        assert!(script.contains("open -n \"$TARGET\""));
        assert!(script.contains("mv \"$BACKUP\" \"$TARGET\""));

        let win_script = build_windows_silent_upgrade_script(
            9999,
            std::path::Path::new(r"C:\Temp\PrinterRelay_0.2.3_x64-setup.exe"),
            std::path::Path::new(r"C:\Program Files\PrinterRelay\printer-relay-desktop.exe"),
        );
        assert!(win_script.contains("Get-Process -Id 9999"));
        assert!(win_script.contains("-ArgumentList '/S'"));
        assert!(win_script.contains("Start-Process -FilePath $target"));
    }
}
