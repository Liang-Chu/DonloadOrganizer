use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// Get the app data directory: %APPDATA%/folder-organizer/
///
/// Honors the `FOLDER_ORGANIZER_DATA_DIR` environment variable when set, which
/// is handy for portable installs, support, and isolated testing. When unset
/// (the default) it uses the per-user roaming app data directory.
pub fn app_data_dir() -> PathBuf {
    let dir = match std::env::var_os("FOLDER_ORGANIZER_DATA_DIR") {
        Some(custom) if !custom.is_empty() => PathBuf::from(custom),
        _ => dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("folder-organizer"),
    };
    fs::create_dir_all(&dir).ok();
    dir
}

fn config_path() -> PathBuf {
    app_data_dir().join("config.json")
}

// ── Data types ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub folders: Vec<WatchedFolder>,
    pub settings: AppSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    /// Minutes between periodic scans
    pub scan_interval_minutes: u32,
    /// Start app with Windows
    pub start_with_os: bool,
    /// Minimize to tray on close
    pub minimize_to_tray: bool,
    /// Show toast notifications on actions
    /// Days to keep activity log entries
    pub log_retention_days: u32,
    /// Maximum database size in MB (0 = unlimited)
    #[serde(default = "default_max_storage_mb")]
    pub max_storage_mb: u32,
    /// Default root directory for sorted files (Move destinations are relative to this)
    #[serde(default = "default_sort_root")]
    pub default_sort_root: PathBuf,
    /// Update mode: "off" = frozen, "notify" = check & notify, "auto" = silent update
    #[serde(default = "default_update_mode")]
    pub update_mode: String,
    /// Dashboard grouping preference: "none", "date", "rule", "folder"
    #[serde(default = "default_dashboard_group_by")]
    pub dashboard_group_by: String,
    /// Show "Watch with Folder Organizer" in the Explorer right-click menu
    #[serde(default = "default_true")]
    pub context_menu_enabled: bool,
    /// Whether the user has answered the one-time context menu prompt.
    /// Defaults to false so users updating from older versions get asked too.
    #[serde(default)]
    pub context_menu_prompted: bool,
}

fn default_true() -> bool {
    true
}

fn default_sort_root() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Sorted")
}

fn default_max_storage_mb() -> u32 {
    2048
}

fn default_update_mode() -> String {
    "notify".to_string()
}

fn default_dashboard_group_by() -> String {
    "date".to_string()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            scan_interval_minutes: 5,
            start_with_os: true,
            minimize_to_tray: true,
            // ...existing code...
            log_retention_days: 30,
            max_storage_mb: default_max_storage_mb(),
            default_sort_root: default_sort_root(),
            update_mode: default_update_mode(),
            dashboard_group_by: default_dashboard_group_by(),
            context_menu_enabled: true,
            context_menu_prompted: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchedFolder {
    pub id: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub rules: Vec<Rule>,
    /// Glob patterns for files that should never be processed in this folder
    #[serde(default)]
    pub whitelist: Vec<String>,
    /// Whether to watch subdirectories recursively (default: false = top-level only)
    #[serde(default)]
    pub watch_subdirectories: bool,
}

// ── Composable Rule System ──────────────────────────────────

/// A rule combines a condition tree with an action.
/// Conditions are composable with AND/OR/NOT.
/// The `condition_text` field stores the human-readable wildcard syntax.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub enabled: bool,
    pub condition: Condition,
    /// Human-readable text form: `*.pdf AND *invoice*`
    /// Kept in sync with `condition` — either can be the source of truth.
    #[serde(default)]
    pub condition_text: String,
    pub action: Action,
    /// Glob patterns for files that this rule should skip.
    /// For Move rules, the destination folder is auto-whitelisted.
    #[serde(default)]
    pub whitelist: Vec<String>,
    /// When true, condition patterns match against the relative path from the watched folder
    /// (e.g. `subdir/*.pdf`) instead of just the filename. Default: false (filename only).
    #[serde(default)]
    pub match_subdirectories: bool,
}

impl Rule {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
}

/// Condition tree — composable file matchers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Condition {
    /// Glob/wildcard pattern: `*.pdf`, `invoice*`, `*report*`
    /// Uses `*` (any chars) and `?` (single char). Case-insensitive.
    Glob { pattern: String },
    /// Regex pattern for power users: `^IMG_\d+\.jpg$`
    Regex { pattern: String },
    /// All sub-conditions must match
    And { conditions: Vec<Condition> },
    /// Any sub-condition must match
    Or { conditions: Vec<Condition> },
    /// Negates the inner condition
    Not { condition: Box<Condition> },
    /// Always matches (used as default / catch-all)
    Always,
}

/// What to do when the condition matches.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Action {
    /// Move file to destination folder (optionally after a delay)
    Move {
        destination: PathBuf,
        /// Delay in minutes before the move executes. 0 = immediate (default).
        #[serde(default)]
        delay_minutes: u32,
        /// When true, keep the source file after copying (copy mode).
        /// When false (default), remove the source after moving (cut mode).
        #[serde(default)]
        keep_source: bool,
    },
    /// Schedule file for deletion after a delay (0 = immediate on next scan)
    Delete {
        /// DEPRECATED — kept for backward-compat deserialization.
        /// Converted to delay_minutes on config load via migrate_config().
        #[serde(default, skip_serializing)]
        after_days: u32,
        /// Delay in minutes before deletion. Default 1440 (1 day).
        #[serde(default)]
        delay_minutes: u32,
    },
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            folders: Vec::new(),
            settings: AppSettings::default(),
        }
    }
}

// ── Load / Save ─────────────────────────────────────────────

/// Read a file to string, handling BOM (UTF-8 BOM and UTF-16 LE/BE).
pub fn read_file_strip_bom(path: &std::path::Path) -> Result<String, String> {
    let raw = fs::read(path).map_err(|e| format!("Failed to read file: {}", e))?;

    // UTF-16 LE BOM: FF FE
    if raw.len() >= 2 && raw[0] == 0xFF && raw[1] == 0xFE {
        let u16_iter = raw[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
        return String::from_utf16(&u16_iter.collect::<Vec<u16>>())
            .map_err(|e| format!("Invalid UTF-16 LE: {}", e));
    }

    // UTF-16 BE BOM: FE FF
    if raw.len() >= 2 && raw[0] == 0xFE && raw[1] == 0xFF {
        let u16_iter = raw[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]));
        return String::from_utf16(&u16_iter.collect::<Vec<u16>>())
            .map_err(|e| format!("Invalid UTF-16 BE: {}", e));
    }

    // UTF-8 BOM: EF BB BF
    let text = String::from_utf8(raw).map_err(|e| format!("Invalid UTF-8: {}", e))?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text).to_string();
    Ok(text)
}

pub fn load_config() -> AppConfig {
    let path = config_path();
    if path.exists() {
        let data = read_file_strip_bom(&path).unwrap_or_default();
        let mut config: AppConfig = serde_json::from_str(&data).unwrap_or_default();
        if migrate_config(&mut config) {
            save_config(&config).ok();
        }
        config
    } else {
        let config = AppConfig::default();
        save_config(&config).ok();
        config
    }
}

/// Migrate legacy config fields. Returns true if any migration was applied.
fn migrate_config(config: &mut AppConfig) -> bool {
    let mut changed = false;
    for folder in &mut config.folders {
        for rule in &mut folder.rules {
            if let Action::Delete { after_days, delay_minutes } = &mut rule.action {
                // If we deserialized an old config with after_days but no delay_minutes,
                // convert days → minutes.
                if *after_days > 0 && *delay_minutes == 0 {
                    *delay_minutes = *after_days * 24 * 60;
                    *after_days = 0;
                    changed = true;
                }
            }
        }
    }
    changed
}

pub fn save_config(config: &AppConfig) -> Result<(), String> {
    let path = config_path();
    let json = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
    fs::write(&path, json).map_err(|e| e.to_string())?;
    Ok(())
}
