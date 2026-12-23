use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// A split-view arrangement kept for reuse: the tree with free spaces.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedLayout {
    pub name: String,
    pub view: crate::tabs::SplitNode,
}

/// The edition for everyone, which is what this source builds as it is: no
/// Home, no TabPaladin server. The author's own edition is the Cargo feature
/// "personal", which needs src/personal.rs (kept out of the repository).
pub const PUBLIC: bool = !cfg!(feature = "personal");
pub const DEFAULT_BITWARDEN_URL: &str = "https://vault.bitwarden.com";
pub const DEFAULT_SEARCH_ENGINE: &str = "https://duckduckgo.com/?q=%s";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeAppEntry {
    pub id: String,
    pub name: String,
    pub port: u16,
    #[serde(default)]
    pub local_url: Option<String>,
    #[serde(default)]
    pub public_url: Option<String>,
    #[serde(default)]
    pub lan_only: bool,
    #[serde(default)]
    pub blur: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserConfig {
    #[serde(default)]
    pub home_logged_in: bool,
    #[serde(default)]
    pub home_username: String,
    #[serde(default)]
    pub home_session_token: String,
    pub home_local_url: String,
    pub home_https_url: String,
    pub mode: String, // "local" | "https"
    pub tabpaladin_local_url: String,
    pub tabpaladin_https_url: String,
    #[serde(default)]
    pub tabpaladin_token: String,
    #[serde(default)]
    pub tabpaladin_auto_sync_closes: bool,
    /// TabPaladin kept on this computer by Vesper itself (tp_local.rs)
    /// instead of on a server. The server's addresses and key above are left
    /// as they are, for switching back.
    #[serde(default)]
    pub tabpaladin_builtin: bool,
    /// The port it last listened on, and its key.
    #[serde(default)]
    pub tabpaladin_builtin_port: u16,
    #[serde(default)]
    pub tabpaladin_builtin_token: String,
    pub bitwarden_server_url: String,
    #[serde(default)]
    pub bitwarden_email: String,
    #[serde(default = "default_bw_lock")]
    pub bitwarden_auto_lock_minutes: u32,
    #[serde(default = "default_true")]
    pub adblock_enabled: bool,
    #[serde(default)]
    pub adblock_allowlist: Vec<String>,
    #[serde(default = "default_true")]
    pub popup_blocker_enabled: bool,
    #[serde(default)]
    pub popup_allowlist: Vec<String>,
    /// Do the steps of Linkvertise and Lootlabs link pages and open the link.
    #[serde(default = "default_true")]
    pub skip_link_lockers: bool,
    /// Keep rentry.co pages from opening ad tabs.
    #[serde(default = "default_true")]
    pub rentry_no_new_tabs: bool,
    #[serde(default = "default_idle_unload")]
    pub idle_unload_minutes: u32,
    /// Pause and mute tabs that are not the one in view.
    #[serde(default = "default_true")]
    pub auto_pause_background: bool,
    /// Split view: draw the borders between panes as hairlines.
    #[serde(default)]
    pub split_thin_borders: bool,
    /// Split-view arrangements saved by name, with every pane empty.
    #[serde(default)]
    pub saved_layouts: Vec<SavedLayout>,
    /// Pause the tab in view after this long without input on the PC (0 = off).
    #[serde(default = "default_idle_pause")]
    pub idle_pause_minutes: u32,
    pub download_dir: String,
    #[serde(default)]
    pub ytdlp_path: String,
    #[serde(default = "default_search_engine")]
    pub search_engine: String,
    #[serde(default = "default_apps")]
    pub apps: Vec<HomeAppEntry>,
}

fn default_true() -> bool {
    true
}

fn default_bw_lock() -> u32 {
    15
}

fn default_idle_unload() -> u32 {
    10
}

fn default_idle_pause() -> u32 {
    30
}

fn default_search_engine() -> String {
    DEFAULT_SEARCH_ENGINE.to_string()
}

pub fn default_download_dir() -> String {
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("."))
        .to_string_lossy()
        .to_string()
}

/// The public edition has no Home, so no apps of it.
#[cfg(not(feature = "personal"))]
pub fn default_apps() -> Vec<HomeAppEntry> {
    Vec::new()
}

#[cfg(feature = "personal")]
pub use crate::personal::default_apps;

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            home_logged_in: false,
            home_username: String::new(),
            home_session_token: String::new(),
            home_local_url: String::new(),
            home_https_url: String::new(),
            mode: "local".to_string(),
            tabpaladin_local_url: String::new(),
            tabpaladin_https_url: String::new(),
            tabpaladin_token: String::new(),
            tabpaladin_auto_sync_closes: false,
            tabpaladin_builtin: PUBLIC,
            tabpaladin_builtin_port: 0,
            tabpaladin_builtin_token: String::new(),
            bitwarden_server_url: DEFAULT_BITWARDEN_URL.to_string(),
            bitwarden_email: String::new(),
            bitwarden_auto_lock_minutes: 15,
            adblock_enabled: true,
            adblock_allowlist: Vec::new(),
            popup_blocker_enabled: true,
            popup_allowlist: Vec::new(),
            skip_link_lockers: true,
            rentry_no_new_tabs: true,
            idle_unload_minutes: 10,
            auto_pause_background: true,
            split_thin_borders: false,
            saved_layouts: Vec::new(),
            idle_pause_minutes: 30,
            download_dir: default_download_dir(),
            ytdlp_path: String::new(),
            search_engine: DEFAULT_SEARCH_ENGINE.to_string(),
            apps: Vec::new(),
        }
    }
}

/// Compatibility payload matching Home Desktop's get_server_config shape so Hikari/Darkroom work identically.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfigCompat {
    pub local_url: String,
    pub https_url: String,
    pub mode: String,
    pub configured: bool,
}

impl BrowserConfig {
    /// The public edition has no Home and no TabPaladin server: whatever a
    /// config file says about them is dropped.
    pub fn for_public(&mut self) {
        self.home_logged_in = false;
        self.home_username.clear();
        self.home_session_token.clear();
        self.home_local_url.clear();
        self.home_https_url.clear();
        self.tabpaladin_local_url.clear();
        self.tabpaladin_https_url.clear();
        self.tabpaladin_token.clear();
        self.tabpaladin_builtin = true;
        self.apps.clear();
        self.mode = "local".to_string();
    }

    pub fn is_home_connected(&self) -> bool {
        self.home_logged_in
            && (!self.home_local_url.trim().is_empty() || !self.home_https_url.trim().is_empty())
    }

    pub fn is_tabpaladin_connected(&self) -> bool {
        if self.tabpaladin_builtin {
            return crate::tp_local::running().is_some() && !self.tabpaladin_builtin_token.is_empty();
        }
        !self.tabpaladin_token.trim().is_empty()
            && (!self.tabpaladin_local_url.trim().is_empty()
                || !self.tabpaladin_https_url.trim().is_empty())
    }

    pub fn compat_server_config(&self) -> ServerConfigCompat {
        ServerConfigCompat {
            local_url: self.home_local_url.clone(),
            https_url: self.home_https_url.clone(),
            mode: self.mode.clone(),
            configured: self.is_home_connected(),
        }
    }

    pub fn active_home_url(&self) -> String {
        if self.mode == "https" {
            if !self.home_https_url.trim().is_empty() {
                self.home_https_url.clone()
            } else {
                self.home_local_url.clone()
            }
        } else if !self.home_local_url.trim().is_empty() {
            self.home_local_url.clone()
        } else {
            self.home_https_url.clone()
        }
    }

    /// The key that goes with active_tabpaladin_url().
    pub fn active_tabpaladin_token(&self) -> String {
        if self.tabpaladin_builtin {
            self.tabpaladin_builtin_token.clone()
        } else {
            self.tabpaladin_token.clone()
        }
    }

    pub fn active_tabpaladin_url(&self) -> String {
        if self.tabpaladin_builtin {
            return crate::tp_local::running().map(|s| s.origin).unwrap_or_default();
        }
        if self.mode == "https" {
            if !self.tabpaladin_https_url.trim().is_empty() {
                self.tabpaladin_https_url.clone()
            } else {
                self.tabpaladin_local_url.clone()
            }
        } else if !self.tabpaladin_local_url.trim().is_empty() {
            self.tabpaladin_local_url.clone()
        } else {
            self.tabpaladin_https_url.clone()
        }
    }
}

pub fn normalize_http_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/').to_string();
    let parsed = url::Url::parse(&trimmed).map_err(|e| format!("Invalid URL '{trimmed}': {e}"))?;
    match parsed.scheme() {
        "http" | "https" => Ok(trimmed),
        other => Err(format!("Unsupported URL scheme '{other}': use http:// or https://")),
    }
}

pub fn normalize_optional_http_url(raw: &str) -> Result<String, String> {
    if raw.trim().is_empty() {
        return Ok(String::new());
    }
    normalize_http_url(raw)
}

pub fn load_config(path: &Path) -> BrowserConfig {
    match fs::read_to_string(path) {
        Ok(raw) => {
            let mut cfg = serde_json::from_str::<BrowserConfig>(&raw).unwrap_or_default();
            if !cfg.home_logged_in {
                cfg.apps.clear();
            } else if cfg.apps.is_empty() {
                cfg.apps = default_apps();
            }
            if cfg.download_dir.trim().is_empty() {
                cfg.download_dir = default_download_dir();
            }
            if cfg.search_engine.trim().is_empty() {
                cfg.search_engine = DEFAULT_SEARCH_ENGINE.to_string();
            }
            if PUBLIC {
                cfg.for_public();
            }
            cfg
        }
        Err(_) => BrowserConfig::default(),
    }
}

pub fn save_config(path: &Path, cfg: &BrowserConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;
    }
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Failed to serialize browser config: {e}"))?;
    fs::write(path, json).map_err(|e| format!("Failed to write browser config: {e}"))
}

pub fn switch_destination_if_home_app(
    current: Option<&str>,
    cfg: &BrowserConfig,
    next_mode: &str,
) -> Option<String> {
    if !cfg.is_home_connected() {
        return None;
    }
    let base_raw = if next_mode == "https" {
        if cfg.home_https_url.trim().is_empty() {
            return None;
        }
        &cfg.home_https_url
    } else {
        if cfg.home_local_url.trim().is_empty() {
            return None;
        }
        &cfg.home_local_url
    };
    let cur_str = current?;
    let cur = url::Url::parse(cur_str).ok()?;
    let local_base = url::Url::parse(&cfg.home_local_url).ok();
    let https_base = url::Url::parse(&cfg.home_https_url).ok();

    let cur_host = cur.host_str().unwrap_or("");
    let local_host = local_base
        .as_ref()
        .and_then(|u| u.host_str())
        .unwrap_or("");
    let https_host = https_base
        .as_ref()
        .and_then(|u| u.host_str())
        .unwrap_or("");

    let suffix = |u: &url::Url| -> String {
        let mut s = u.path().to_string();
        if s.starts_with("/auth/go") || s.starts_with("/auth/session") {
            return "/".to_string();
        }
        if let Some(q) = u.query() {
            s.push('?');
            s.push_str(q);
        }
        if let Some(f) = u.fragment() {
            s.push('#');
            s.push_str(f);
        }
        s
    };

    let matches_local = local_base
        .as_ref()
        .map(|lb| cur_host == local_host && cur.port_or_known_default() == lb.port_or_known_default())
        .unwrap_or(false);
    let matches_https = !https_host.is_empty() && cur_host == https_host;
    if matches_local || matches_https {
        return Some(format!("{}{}", base_raw.trim_end_matches('/'), suffix(&cur)));
    }

    for app in &cfg.apps {
        let cur_is_local = (!local_host.is_empty() && cur_host == local_host && cur.port() == Some(app.port))
            || app
                .local_url
                .as_ref()
                .and_then(|l| url::Url::parse(l).ok())
                .map(|u| u.host_str() == Some(cur_host) && u.port_or_known_default() == cur.port_or_known_default())
                .unwrap_or(false);
        let cur_is_public = app
            .public_url
            .as_ref()
            .and_then(|p| url::Url::parse(p).ok())
            .and_then(|u| u.host_str().map(|h| h == cur_host))
            .unwrap_or(false);
        if next_mode == "https" && cur_is_local {
            if let Some(pub_url) = &app.public_url {
                return Some(format!("{}{}", pub_url.trim_end_matches('/'), suffix(&cur)));
            }
        } else if next_mode == "local" && cur_is_public {
            if let Some(local_url) = &app.local_url {
                return Some(format!("{}{}", local_url.trim_end_matches('/'), suffix(&cur)));
            }
            if !local_host.is_empty() {
                return Some(format!("http://{}:{}{}", local_host, app.port, suffix(&cur)));
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_starts_disconnected() {
        let cfg = BrowserConfig::default();
        assert!(!cfg.is_home_connected());
        assert!(!cfg.is_tabpaladin_connected());
        assert!(!cfg.compat_server_config().configured);
        assert!(cfg.apps.is_empty());
        assert!(cfg.home_local_url.is_empty());
        assert!(cfg.tabpaladin_token.is_empty());
        assert_eq!(
            switch_destination_if_home_app(Some("https://example.com"), &cfg, "https"),
            None
        );
    }

    #[test]
    fn connected_states_require_credentials_and_urls() {
        let mut cfg = BrowserConfig::default();
        // a TabPaladin server, as in the author's edition (the public one has it built in)
        cfg.tabpaladin_builtin = false;
        cfg.home_local_url = "http://192.168.1.50:4800".into();
        assert!(!cfg.is_home_connected());
        cfg.home_logged_in = true;
        assert!(cfg.is_home_connected());
        assert_eq!(cfg.active_home_url(), "http://192.168.1.50:4800");

        cfg.tabpaladin_https_url = "https://tp.example.com".into();
        assert!(!cfg.is_tabpaladin_connected());
        cfg.tabpaladin_token = "tok123".into();
        assert!(cfg.is_tabpaladin_connected());
        assert_eq!(cfg.active_tabpaladin_url(), "https://tp.example.com");

        assert_eq!(
            switch_destination_if_home_app(Some("http://192.168.1.50:4800/"), &cfg, "https"),
            None
        );
        cfg.home_https_url = "https://home.example.com".into();
        assert_eq!(
            switch_destination_if_home_app(Some("http://192.168.1.50:4800/app"), &cfg, "https"),
            Some("https://home.example.com/app".to_string())
        );
    }
}
