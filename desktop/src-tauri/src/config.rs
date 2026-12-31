use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(windows)]
pub const DEFAULT_PRINTER_NAME: &str = "Brother DCP-7195DW (远程)";

#[cfg(not(windows))]
pub const DEFAULT_PRINTER_NAME: &str = "Brother_DCP7195DW_Remote";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Local Linux relay host IP/hostname.
    pub relay_host: String,
    /// Local Linux relay TCP port.
    pub relay_port: u16,
    /// Pre-shared secret token matching Linux relay-server (stored locally, no login screen).
    pub token: String,
    /// Local loopback TCP port listened for local printer port.
    pub local_print_port: u16,
    /// Local loopback HTTP proxy port to open Brother printer admin page in browser.
    pub local_http_port: u16,
    /// Local loopback IPP/AirPrint proxy port (forwarded to printer port 631 for native macOS duplex).
    pub local_ipp_port: u16,
    /// Associated local printer name (Windows display name / macOS CUPS queue name).
    pub printer_name: String,
    /// Status polling interval in seconds when window is visible.
    pub poll_interval_secs: u64,
    /// Closing main window minimizes to system tray instead of quitting.
    pub minimize_to_tray: bool,
    /// Auto-pause local printer queue when physical printer is busy (scanning/printing by others),
    /// and auto-resume once idle.
    pub auto_pause_when_busy: bool,
    /// Optional GitHub download proxy prefix (e.g. `https://gh-proxy.com/`) for faster downloads.
    pub github_proxy: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            relay_host: "192.168.1.168".to_string(),
            relay_port: 19199,
            token: String::new(),
            local_print_port: 19100,
            local_http_port: 18080,
            local_ipp_port: 19631,
            printer_name: DEFAULT_PRINTER_NAME.to_string(),
            poll_interval_secs: 5,
            minimize_to_tray: true,
            auto_pause_when_busy: false,
            github_proxy: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalHistoryItem {
    pub id: String,
    pub document_name: String,
    pub printer_name: String,
    pub bytes_sent: u64,
    pub duration_ms: u64,
    /// "completed" | "aborted" | "failed"
    pub status: String,
    pub error_message: Option<String>,
    pub finished_at: String,
}

pub fn app_data_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    let dir = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join("Library/Application Support/printer-relay"))
        .unwrap_or_else(|| PathBuf::from("./printer-relay"));

    #[cfg(windows)]
    let dir = std::env::var_os("APPDATA")
        .map(|a| PathBuf::from(a).join("printer-relay"))
        .unwrap_or_else(|| PathBuf::from("./printer-relay"));

    #[cfg(all(not(windows), not(target_os = "macos")))]
    let dir = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".config/printer-relay"))
        .unwrap_or_else(|| PathBuf::from("./printer-relay"));

    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn config_path() -> PathBuf {
    app_data_dir().join("config.toml")
}

pub fn history_path() -> PathBuf {
    app_data_dir().join("history.json")
}

/// Resolve bundled `resources/` directory across Windows/macOS installed bundles and dev mode.
pub fn resolve_resources_dir(tauri_resource_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = tauri_resource_dir {
        candidates.push(dir.join("resources"));
        candidates.push(dir.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("resources"));
            candidates.push(parent.to_path_buf());
            // macOS .app bundle: Contents/MacOS/exe -> Contents/Resources/resources
            if let Some(contents) = parent.parent() {
                candidates.push(contents.join("Resources/resources"));
                candidates.push(contents.join("Resources"));
            }
            // Dev mode fallback: desktop/src-tauri/target/debug -> desktop/src-tauri/resources
            if let Some(p2) = parent.parent().and_then(|p| p.parent()) {
                candidates.push(p2.join("resources"));
            }
        }
    }
    for cand in candidates {
        if cand.join("defaults.toml").is_file() || cand.join("setup-printer.ps1").is_file() {
            return Some(cand);
        }
    }
    None
}

fn sanitize_printer_name_for_platform(name: String) -> String {
    #[cfg(not(windows))]
    {
        // CUPS queue identifiers on macOS/Linux must be ASCII without spaces/parentheses
        let trimmed = name.trim();
        let valid_cups = !trimmed.is_empty()
            && trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid_cups {
            return DEFAULT_PRINTER_NAME.to_string();
        }
        return trimmed.to_string();
    }
    #[cfg(windows)]
    {
        if name.trim().is_empty() {
            DEFAULT_PRINTER_NAME.to_string()
        } else {
            name.trim().to_string()
        }
    }
}

fn load_bundled_defaults(resources_dir: Option<&Path>) -> AppConfig {
    if let Some(dir) = resources_dir {
        let defaults_file = dir.join("defaults.toml");
        if let Ok(raw) = fs::read_to_string(&defaults_file) {
            if let Ok(mut cfg) = toml::from_str::<AppConfig>(&raw) {
                cfg.printer_name = sanitize_printer_name_for_platform(cfg.printer_name);
                return cfg;
            }
        }
    }
    AppConfig::default()
}

/// Load user config, seeding automatically from bundled `resources/defaults.toml` on first launch.
pub fn load_config_with_resources(resources_dir: Option<&Path>) -> AppConfig {
    let path = config_path();
    let bundled = load_bundled_defaults(resources_dir);

    match fs::read_to_string(&path) {
        Ok(raw) => {
            let mut cfg: AppConfig = toml::from_str(&raw).unwrap_or_else(|_| bundled.clone());
            let mut dirty = false;
            if cfg.token.trim().is_empty() && !bundled.token.trim().is_empty() {
                cfg.token = bundled.token.clone();
                dirty = true;
            }
            let normalized_name = sanitize_printer_name_for_platform(cfg.printer_name.clone());
            if normalized_name != cfg.printer_name {
                cfg.printer_name = normalized_name;
                dirty = true;
            }
            if dirty {
                let _ = save_config(&cfg);
            }
            cfg
        }
        Err(_) => {
            let _ = save_config(&bundled);
            bundled
        }
    }
}

pub fn save_config(cfg: &AppConfig) -> Result<(), String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
    }
    let content = toml::to_string_pretty(cfg).map_err(|e| format!("序列化配置失败: {e}"))?;
    fs::write(&path, content).map_err(|e| format!("写入配置文件失败: {e}"))
}

pub fn load_history() -> Vec<LocalHistoryItem> {
    let path = history_path();
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_history(items: &[LocalHistoryItem]) -> Result<(), String> {
    let path = history_path();
    let trimmed: Vec<&LocalHistoryItem> = items.iter().take(120).collect();
    let raw = serde_json::to_string_pretty(&trimmed).map_err(|e| e.to_string())?;
    fs::write(path, raw).map_err(|e| format!("写入历史记录失败: {e}"))
}
