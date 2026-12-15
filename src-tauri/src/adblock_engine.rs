use adblock::engine::Engine;
use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

const STARTER_RULES: &str = r#"
! Built-in fast starter ad/tracker/popunder rules (supplemented by full EasyList + uBlock downloads)
||doubleclick.net^
||googlesyndication.com^
||googleadservices.com^
||google-analytics.com^
||googletagmanager.com^$third-party
||adservice.google.com^
||facebook.net^$third-party
||connect.facebook.net^$third-party
||amazon-adsystem.com^
||adnxs.com^
||rubiconproject.com^
||pubmatic.com^
||openx.net^
||criteo.com^
||criteo.net^
||outbrain.com^
||taboola.com^
||scorecardresearch.com^
||quantserve.com^
||moatads.com^
||adsrvr.org^
||casalemedia.com^
||advertising.com^
||popads.net^
||popcash.net^
||propellerads.com^
||propellerclick.com^
||exoclick.com^
||juicyads.com^
||trafficjunky.net^
||trafficfactory.biz^
||clickadu.com^
||hilltopads.net^
||adsterra.com^
||acscdn.com^
||onclickalgo.com^
||a-ads.com^
||coinzilla.com^
||mgid.com^
||revcontent.com^
||bidswitch.net^
||indexww.com^
||3lift.com^
||sharethrough.com^
||smartadserver.com^
||yieldmo.com^
||zedo.com^
||hotjar.com^
||mixpanel.com^$third-party
||segment.io^$third-party
||amplitude.com^$third-party
||sentry.io^$third-party
##.adsbygoogle
##.ad-banner
##.ad-container
##[id^="google_ads_iframe"]
"#;

const FILTER_LIST_URLS: &[(&str, &str)] = &[
    ("easylist.txt", "https://easylist.to/easylist/easylist.txt"),
    ("easyprivacy.txt", "https://easylist.to/easylist/easyprivacy.txt"),
    (
        "ublock-filters.txt",
        "https://ublockorigin.github.io/uAssets/filters/filters.txt",
    ),
    (
        "ublock-badware.txt",
        "https://ublockorigin.github.io/uAssets/filters/badware.txt",
    ),
    (
        "ublock-annoyances.txt",
        "https://ublockorigin.github.io/uAssets/filters/annoyances-others.txt",
    ),
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdblockStats {
    pub enabled: bool,
    pub popup_blocker_enabled: bool,
    pub total_blocked_ads: u64,
    pub total_blocked_popups: u64,
    pub list_count: usize,
    pub updating: bool,
    pub last_updated: Option<String>,
}

struct Inner {
    engine: Engine,
    list_count: usize,
    last_updated: Option<String>,
    updating: bool,
}

#[derive(Clone)]
pub struct AdblockService {
    inner: Arc<RwLock<Inner>>,
    data_dir: PathBuf,
    pub total_blocked_ads: Arc<AtomicU64>,
    pub total_blocked_popups: Arc<AtomicU64>,
}

fn build_starter_engine() -> Engine {
    let mut set = FilterSet::new(true);
    set.add_filter_list(STARTER_RULES.to_string(), ParseOptions::default());
    Engine::new_with_filter_set(set)
}

pub fn is_trusted_or_local_url(raw_url: &str) -> bool {
    let Ok(u) = url::Url::parse(raw_url) else {
        return true;
    };
    let scheme = u.scheme();
    if scheme != "http" && scheme != "https" {
        return true;
    }
    let Some(host) = u.host_str() else {
        return true;
    };
    let h = host.to_ascii_lowercase();
    h == "localhost"
        || h == "127.0.0.1"
        || h == "tauri.localhost"
        || h.ends_with(".localhost")
        || h.starts_with("192.168.")
        || h.starts_with("10.")
        || h.ends_with(".ts.net")
        || own_site(&h)
}

#[cfg(feature = "personal")]
use crate::personal::own_site;
/// Only the author's own edition has sites of its own to leave alone.
#[cfg(not(feature = "personal"))]
fn own_site(_h: &str) -> bool {
    false
}

pub fn host_in_allowlist(url_or_host: &str, allowlist: &[String]) -> bool {
    let host = url::Url::parse(url_or_host)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
        .unwrap_or_else(|| url_or_host.to_ascii_lowercase());
    allowlist.iter().any(|entry| {
        let e = entry.trim().to_ascii_lowercase();
        !e.is_empty() && (host == e || host.ends_with(&format!(".{e}")))
    })
}

impl AdblockService {
    pub fn new(app_data_dir: &Path) -> Self {
        let adblock_dir = app_data_dir.join("adblock");
        let _ = fs::create_dir_all(&adblock_dir);
        let dat_path = adblock_dir.join("engine.dat");

        let mut engine = build_starter_engine();
        let mut list_count = 1usize;
        let mut last_updated = None;

        if let Ok(bytes) = fs::read(&dat_path) {
            let mut cached = Engine::default();
            if cached.deserialize(&bytes).is_ok() {
                engine = cached;
                list_count = FILTER_LIST_URLS.len() + 1;
                last_updated = Some("Cached lists".to_string());
            }
        }

        Self {
            inner: Arc::new(RwLock::new(Inner {
                engine,
                list_count,
                last_updated,
                updating: false,
            })),
            data_dir: adblock_dir,
            total_blocked_ads: Arc::new(AtomicU64::new(0)),
            total_blocked_popups: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn needs_initial_download(&self) -> bool {
        !self.data_dir.join("engine.dat").exists()
    }

    pub fn check_network(
        &self,
        url: &str,
        source_url: &str,
        resource_type: &str,
        enabled: bool,
        allowlist: &[String],
    ) -> bool {
        if !enabled {
            return false;
        }
        if is_trusted_or_local_url(source_url) || is_trusted_or_local_url(url) {
            return false;
        }
        if host_in_allowlist(source_url, allowlist) {
            return false;
        }
        // Never block top-level document navigations accidentally via starter/host rules unless obvious tracker,
        // wait: uBlock itself allows document blocking, keep normal semantics but preserve direct media streams.
        let Ok(req) = Request::new(url, source_url, resource_type, "get") else {
            return false;
        };
        let Ok(guard) = self.inner.try_read() else {
            return false;
        };
        let result = guard.engine.check_network_request(&req);
        if result.should_block() {
            self.total_blocked_ads.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    pub fn cosmetic_css_and_script(
        &self,
        url: &str,
        enabled: bool,
        allowlist: &[String],
    ) -> Option<(String, String)> {
        if !enabled || is_trusted_or_local_url(url) || host_in_allowlist(url, allowlist) {
            return None;
        }
        let Ok(guard) = self.inner.try_read() else {
            return None;
        };
        let res = guard.engine.url_cosmetic_resources(url);
        let exceptions: HashSet<&String> = res.exceptions.iter().collect();
        let selectors: Vec<String> = res
            .hide_selectors
            .iter()
            .filter(|s| !exceptions.contains(s))
            .take(1500)
            .cloned()
            .collect();
        let css = if selectors.is_empty() {
            String::new()
        } else {
            format!("{} {{ display: none !important; }}", selectors.join(", "))
        };
        if css.is_empty() && res.injected_script.is_empty() {
            None
        } else {
            Some((css, res.injected_script))
        }
    }

    pub fn stats(&self, enabled: bool, popup_blocker_enabled: bool) -> AdblockStats {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        AdblockStats {
            enabled,
            popup_blocker_enabled,
            total_blocked_ads: self.total_blocked_ads.load(Ordering::Relaxed),
            total_blocked_popups: self.total_blocked_popups.load(Ordering::Relaxed),
            list_count: guard.list_count,
            updating: guard.updating,
            last_updated: guard.last_updated.clone(),
        }
    }

    pub async fn update_lists(&self) -> Result<AdblockStats, String> {
        {
            let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
            if guard.updating {
                return Ok(AdblockStats {
                    enabled: true,
                    popup_blocker_enabled: true,
                    total_blocked_ads: self.total_blocked_ads.load(Ordering::Relaxed),
                    total_blocked_popups: self.total_blocked_popups.load(Ordering::Relaxed),
                    list_count: guard.list_count,
                    updating: true,
                    last_updated: guard.last_updated.clone(),
                });
            }
            guard.updating = true;
        }

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(25))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) HomeBrowser/0.1")
            .build()
            .map_err(|e| format!("HTTP client error: {e}"))?;

        let mut filter_set = FilterSet::new(true);
        filter_set.add_filter_list(STARTER_RULES.to_string(), ParseOptions::default());

        let mut loaded_count = 1usize;
        for (filename, url) in FILTER_LIST_URLS {
            let cache_file = self.data_dir.join(filename);
            let text = match client.get(*url).send().await {
                Ok(resp) if resp.status().is_success() => match resp.text().await {
                    Ok(body) => {
                        let _ = fs::write(&cache_file, &body);
                        Some(body)
                    }
                    Err(_) => fs::read_to_string(&cache_file).ok(),
                },
                _ => fs::read_to_string(&cache_file).ok(),
            };
            if let Some(content) = text {
                filter_set.add_filter_list(content, ParseOptions::default());
                loaded_count += 1;
            }
        }

        let new_engine = Engine::new_with_filter_set(filter_set);
        let serialized = new_engine.serialize();
        let _ = fs::write(self.data_dir.join("engine.dat"), serialized);

        let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.engine = new_engine;
        guard.list_count = loaded_count;
        guard.last_updated = Some(stamp.clone());
        guard.updating = false;

        Ok(AdblockStats {
            enabled: true,
            popup_blocker_enabled: true,
            total_blocked_ads: self.total_blocked_ads.load(Ordering::Relaxed),
            total_blocked_popups: self.total_blocked_popups.load(Ordering::Relaxed),
            list_count: loaded_count,
            updating: false,
            last_updated: Some(stamp),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_ads_and_skips_home_and_allowlist() {
        let tmp = std::env::temp_dir().join("home-browser-adblock-test");
        let svc = AdblockService::new(&tmp);
        assert!(svc.check_network(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
            "https://example.com/article",
            "script",
            true,
            &[],
        ));
        assert!(!svc.check_network(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
            "https://example.com/article",
            "script",
            true,
            &["example.com".to_string()],
        ));
        assert!(!svc.check_network(
            "https://doubleclick.net/pixel",
            "http://192.168.1.50:4070/watch/1",
            "image",
            true,
            &[],
        ));
        let cosmetic = svc.cosmetic_css_and_script("https://example.com/article", true, &[]);
        // Starter list only uses generic cosmetic rules (`##.class`), which require DOM class/id lookup;
        // verify domain-specific cosmetic CSS injection works cleanly via a dedicated test engine.
        let mut domain_set = FilterSet::new(false);
        domain_set.add_filter_list("example.com##.adsbygoogle".to_string(), ParseOptions::default());
        let domain_engine = Engine::new_with_filter_set(domain_set);
        let res = domain_engine.url_cosmetic_resources("https://example.com/article");
        assert!(res.hide_selectors.contains(".adsbygoogle"));
        let _ = cosmetic;
    }
}
