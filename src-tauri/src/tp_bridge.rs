use rand::RngCore;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

const SNAPSHOT_TTL_MS: i64 = 60 * 60 * 1000;
const REMOVAL_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const PLAYLIST_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TpSnapshotTab {
    pub tab_id: u32,
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub active: bool,
    pub index: usize,
    pub saveable: bool,
}

#[derive(Debug, Clone)]
pub struct TpSnapshot {
    pub snapshot_id: String,
    pub window_id: u32,
    pub purpose: String,
    pub tabs: Vec<TpSnapshotTab>,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct TrackedWebTab {
    pub workflow_id: String,
    pub bookmark_id: String,
    pub url: String,
    pub origin: String,
    pub account: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRemoval {
    pub qid: String,
    pub workflow_id: String,
    pub bookmark_id: String,
    pub url: String,
    pub account: Value,
    pub origin: String,
    pub closed_at: i64,
    pub window_closing: bool,
}

#[derive(Debug, Clone)]
pub struct YoutubePlaylistState {
    pub title: String,
    pub ids: Vec<String>,
    pub shorts: Vec<bool>,
    pub index: usize,
    pub at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct FeedState {
    pub title: String,
    pub keys: Vec<String>,
    pub index: usize,
    pub at_ms: i64,
}

pub struct TpBridgeState {
    server_id_cache: Mutex<HashMap<String, String>>,
    snapshots: Mutex<HashMap<String, TpSnapshot>>,
    tracked_tabs: Mutex<HashMap<String, TrackedWebTab>>,
    pending_removals: Mutex<Vec<PendingRemoval>>,
    issued_receipts: Mutex<HashMap<String, Vec<String>>>,
    youtube_playlists: Mutex<HashMap<String, YoutubePlaylistState>>,
    feeds: Mutex<HashMap<String, FeedState>>,
    http: reqwest::Client,
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn origin_of(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = parsed.host_str()?;
    let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{scheme}://{host}{port_part}"))
}

pub fn same_origin(a: &str, b: &str) -> bool {
    match (origin_of(a), origin_of(b)) {
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(&y),
        _ => false,
    }
}

pub fn same_page(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(mut x), Ok(mut y)) => {
            x.set_fragment(None);
            y.set_fragment(None);
            x.as_str() == y.as_str()
        }
        _ => false,
    }
}

pub fn url_allowed(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 8192 || raw.chars().any(|c| c.is_control() || c == '\\') {
        return false;
    }
    let Ok(u) = url::Url::parse(raw) else {
        return false;
    };
    if !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    if u.host_str() == Some("tauri.localhost") {
        return false;
    }
    matches!(u.scheme(), "http" | "https")
}

fn yt_id_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{6,20}$").unwrap())
}

pub fn extract_youtube_video_id(raw: &str) -> Option<String> {
    let u = url::Url::parse(raw).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    let candidate = if host == "youtu.be" {
        u.path_segments()?.next()?.to_string()
    } else if host == "youtube.com" || host.ends_with(".youtube.com") {
        let path = u.path();
        if path == "/watch" {
            u.query_pairs()
                .find(|(k, _)| k == "v")
                .map(|(_, v)| v.to_string())?
        } else {
            let mut segs = path.trim_start_matches('/').split('/');
            let first = segs.next()?;
            let second = segs.next()?;
            if matches!(first, "shorts" | "live" | "embed") {
                second.to_string()
            } else {
                return None;
            }
        }
    } else {
        return None;
    };
    if yt_id_regex().is_match(&candidate) {
        Some(candidate)
    } else {
        None
    }
}

pub fn youtube_watch_url(ids: &[String], shorts: &[bool], idx: usize) -> String {
    let id = &ids[idx];
    let is_short = shorts.get(idx).copied().unwrap_or(true);
    if is_short {
        format!("https://www.youtube.com/shorts/{id}")
    } else {
        format!("https://www.youtube.com/watch?v={id}")
    }
}

fn x_status_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"/status(?:es)?/(\d{1,25})").unwrap())
}

fn ig_post_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/(?:[^/]+/)?(p|reels?|tv)/([A-Za-z0-9_-]{5,40})").unwrap())
}

pub fn extract_feed_post_key(raw: &str) -> Option<String> {
    let u = url::Url::parse(raw).ok()?;
    let host = u
        .host_str()?
        .to_ascii_lowercase()
        .trim_start_matches("www.")
        .trim_start_matches("mobile.")
        .to_string();
    if host == "x.com" || host == "twitter.com" {
        let caps = x_status_regex().captures(u.path())?;
        return Some(format!("x:{}", &caps[1]));
    }
    if host == "instagram.com" {
        let caps = ig_post_regex().captures(u.path())?;
        let kind = caps[1].replace("reels", "reel");
        return Some(format!("ig:{}:{}", kind, &caps[2]));
    }
    None
}

pub fn same_feed_key(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let norm = |s: &str| {
        if let Some(rest) = s.strip_prefix("ig:") {
            if let Some((_, code)) = rest.split_once(':') {
                return format!("ig:{code}");
            }
        }
        s.to_string()
    };
    norm(a) == norm(b)
}

pub fn feed_url_for(key: &str) -> String {
    let mut parts = key.split(':');
    let site = parts.next().unwrap_or("");
    let a = parts.next().unwrap_or("");
    let b = parts.next().unwrap_or("");
    if site == "x" {
        format!("https://x.com/i/status/{a}")
    } else {
        format!("https://www.instagram.com/{a}/{b}/")
    }
}

fn same_account(a: &Value, b: &Value) -> bool {
    let ua = a.get("url").and_then(|v| v.as_str());
    let ub = b.get("url").and_then(|v| v.as_str());
    let sa = a.get("serverId").and_then(|v| v.as_str());
    let sb = b.get("serverId").and_then(|v| v.as_str());
    let ida = a.get("userId").and_then(|v| {
        v.as_str()
            .map(|s| s.to_string())
            .or_else(|| v.as_i64().map(|n| n.to_string()))
    });
    let idb = b.get("userId").and_then(|v| {
        v.as_str()
            .map(|s| s.to_string())
            .or_else(|| v.as_i64().map(|n| n.to_string()))
    });
    ua.is_some() && ua == ub && sa.is_some() && sa == sb && ida.is_some() && ida == idb
}

impl TpBridgeState {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            server_id_cache: Mutex::new(HashMap::new()),
            snapshots: Mutex::new(HashMap::new()),
            tracked_tabs: Mutex::new(HashMap::new()),
            pending_removals: Mutex::new(Vec::new()),
            issued_receipts: Mutex::new(HashMap::new()),
            youtube_playlists: Mutex::new(HashMap::new()),
            feeds: Mutex::new(HashMap::new()),
            http,
        }
    }

    pub async fn fetch_or_cached_server_id(&self, origin: &str) -> String {
        let key = origin.trim_end_matches('/').to_ascii_lowercase();
        if let Ok(guard) = self.server_id_cache.lock() {
            if let Some(id) = guard.get(&key) {
                if !id.is_empty() {
                    return id.clone();
                }
            }
        }

        let mut nonce_bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce: String = nonce_bytes.iter().map(|b| format!("{b:02x}")).collect();
        let base = origin.trim_end_matches('/');
        for url in [
            format!("{base}/api/identity?nonce={nonce}"),
            format!("{base}/api/health"),
        ] {
            if let Ok(resp) = self.http.get(&url).send().await {
                if resp.status().is_success() {
                    if let Ok(body) = resp.json::<Value>().await {
                        if let Some(sid) = body.get("serverId").and_then(|v| v.as_str()) {
                            if !sid.is_empty() {
                                if let Ok(mut guard) = self.server_id_cache.lock() {
                                    guard.insert(key, sid.to_string());
                                }
                                return sid.to_string();
                            }
                        }
                    }
                }
            }
        }
        "vesper-local".to_string()
    }

    pub fn store_snapshot(&self, purpose: String, tabs: Vec<TpSnapshotTab>) -> TpSnapshot {
        let now = now_ms();
        let snapshot_id = uuid::Uuid::new_v4().to_string();
        let snap = TpSnapshot {
            snapshot_id: snapshot_id.clone(),
            window_id: 1,
            purpose,
            tabs,
            expires_at_ms: now + SNAPSHOT_TTL_MS,
        };
        if let Ok(mut guard) = self.snapshots.lock() {
            guard.retain(|_, v| v.expires_at_ms > now);
            guard.insert(snapshot_id, snap.clone());
        }
        snap
    }

    pub fn take_snapshot_if_valid(&self, snapshot_id: &str) -> Result<TpSnapshot, String> {
        let now = now_ms();
        let guard = self.snapshots.lock().unwrap_or_else(|e| e.into_inner());
        let snap = guard
            .get(snapshot_id)
            .cloned()
            .ok_or_else(|| "This snapshot expired or does not exist. Take a fresh snapshot.".to_string())?;
        if snap.expires_at_ms < now {
            return Err("This snapshot expired. Take a fresh snapshot.".to_string());
        }
        Ok(snap)
    }

    pub fn remove_snapshot(&self, snapshot_id: &str) {
        let mut guard = self.snapshots.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(snapshot_id);
    }

    pub fn track_workflow_tabs(&self, entries: Vec<(String, TrackedWebTab)>) {
        let mut guard = self.tracked_tabs.lock().unwrap_or_else(|e| e.into_inner());
        for (tab_id, entry) in entries {
            guard.insert(tab_id, entry);
        }
    }

    pub fn untrack_workflow(&self, origin: &str, workflow_id: &str, account: &Value) -> usize {
        let mut guard = self.tracked_tabs.lock().unwrap_or_else(|e| e.into_inner());
        let before = guard.len();
        guard.retain(|_, e| {
            !(same_origin(&e.origin, origin)
                && e.workflow_id == workflow_id
                && same_account(&e.account, account))
        });
        before.saturating_sub(guard.len())
    }

    pub fn discard_tab_tracking(&self, tab_id: &str, wv_label: &str) {
        self.youtube_playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(wv_label);
        self.feeds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(wv_label);
        self.tracked_tabs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(tab_id);
    }

    pub fn record_closed_tab(&self, tab_id: &str, wv_label: &str) -> Option<String> {
        self.youtube_playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(wv_label);
        self.feeds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(wv_label);

        let entry = self
            .tracked_tabs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(tab_id)?;

        let now = now_ms();
        let origin = entry.origin.clone();
        let removal = PendingRemoval {
            qid: uuid::Uuid::new_v4().to_string(),
            workflow_id: entry.workflow_id,
            bookmark_id: entry.bookmark_id,
            url: entry.url,
            account: entry.account,
            origin: entry.origin,
            closed_at: now,
            window_closing: false,
        };
        let mut queue = self
            .pending_removals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        queue.retain(|r| r.closed_at > now - REMOVAL_TTL_MS);
        queue.push(removal);
        if queue.len() > 10_000 {
            let drain_n = queue.len() - 10_000;
            queue.drain(0..drain_n);
        }
        Some(origin)
    }

    pub fn pending_removals_count(&self, origin: &str) -> usize {
        let now = now_ms();
        self.pending_removals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|r| r.closed_at > now - REMOVAL_TTL_MS && same_origin(&r.origin, origin))
            .count()
    }

    pub fn take_removals(&self, origin: &str, account: &Value) -> Vec<PendingRemoval> {
        let now = now_ms();
        let mut queue = self
            .pending_removals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        queue.retain(|r| r.closed_at > now - REMOVAL_TTL_MS);
        let result: Vec<PendingRemoval> = queue
            .iter()
            .filter(|r| same_origin(&r.origin, origin) && same_account(&r.account, account))
            .cloned()
            .collect();
        let qids: Vec<String> = result.iter().map(|r| r.qid.clone()).collect();
        drop(queue);

        self.issued_receipts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(origin.to_string(), qids);
        result
    }

    pub fn ack_removals(&self, origin: &str, qids: &[String]) -> usize {
        let set: HashSet<&str> = qids.iter().map(|s| s.as_str()).collect();
        let mut queue = self
            .pending_removals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let before = queue.len();
        queue.retain(|r| !(same_origin(&r.origin, origin) && set.contains(r.qid.as_str())));
        before.saturating_sub(queue.len())
    }

    pub fn set_youtube_playlist(&self, wv_label: String, title: String, ids: Vec<String>, shorts: Vec<bool>) {
        let now = now_ms();
        let mut guard = self
            .youtube_playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, pl| now - pl.at_ms < PLAYLIST_TTL_MS);
        guard.insert(
            wv_label,
            YoutubePlaylistState {
                title,
                ids,
                shorts,
                index: 0,
                at_ms: now,
            },
        );
    }

    pub fn youtube_playlist_msg(
        &self,
        wv_label: &str,
        op: &str,
        url: &str,
        dir: Option<i32>,
        to: Option<usize>,
    ) -> serde_json::Value {
        let mut guard = self
            .youtube_playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(pl) = guard.get_mut(wv_label) else {
            return serde_json::json!({ "ok": true, "playlist": Value::Null });
        };
        let vid = extract_youtube_video_id(url);
        let at = vid.as_deref().and_then(|id| pl.ids.iter().position(|x| x == id));
        if op == "get" {
            let Some(idx) = at else {
                return serde_json::json!({ "ok": true, "playlist": Value::Null });
            };
            pl.index = idx;
            pl.at_ms = now_ms();
            return serde_json::json!({
                "ok": true,
                "playlist": {
                    "title": pl.title,
                    "index": idx,
                    "count": pl.ids.len()
                }
            });
        }
        if op == "go" {
            let base_idx = at.unwrap_or(pl.index) as isize;
            let next_signed = if let Some(target) = to {
                target as isize
            } else {
                let step = if dir == Some(-1) { -1 } else { 1 };
                base_idx + step
            };
            if next_signed < 0 || next_signed >= pl.ids.len() as isize {
                return serde_json::json!({ "ok": true, "end": true });
            }
            let next = next_signed as usize;
            pl.index = next;
            pl.at_ms = now_ms();
            return serde_json::json!({
                "ok": true,
                "url": youtube_watch_url(&pl.ids, &pl.shorts, next)
            });
        }
        serde_json::json!({ "ok": true })
    }

    pub fn set_feed(&self, wv_label: String, title: String, keys: Vec<String>) {
        let now = now_ms();
        let mut guard = self.feeds.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, f| now - f.at_ms < PLAYLIST_TTL_MS);
        guard.insert(
            wv_label,
            FeedState {
                title,
                keys,
                index: 0,
                at_ms: now,
            },
        );
    }

    pub fn feed_msg(
        &self,
        wv_label: &str,
        op: &str,
        url: &str,
        dir: Option<i32>,
        to: Option<usize>,
    ) -> serde_json::Value {
        let mut guard = self.feeds.lock().unwrap_or_else(|e| e.into_inner());
        let Some(feed) = guard.get_mut(wv_label) else {
            return serde_json::json!({ "ok": true, "feed": Value::Null });
        };
        let key = extract_feed_post_key(url);
        let at = key
            .as_deref()
            .and_then(|k| feed.keys.iter().position(|x| same_feed_key(x, k)));
        if op == "get" {
            let Some(idx) = at else {
                return serde_json::json!({ "ok": true, "feed": Value::Null });
            };
            feed.index = idx;
            feed.at_ms = now_ms();
            return serde_json::json!({
                "ok": true,
                "feed": {
                    "title": feed.title,
                    "index": idx,
                    "count": feed.keys.len()
                }
            });
        }
        if op == "go" {
            let base_idx = at.unwrap_or(feed.index) as isize;
            let next_signed = if let Some(target) = to {
                target as isize
            } else {
                let step = if dir == Some(-1) { -1 } else { 1 };
                base_idx + step
            };
            if next_signed < 0 || next_signed >= feed.keys.len() as isize {
                return serde_json::json!({ "ok": true, "end": true });
            }
            let next = next_signed as usize;
            feed.index = next;
            feed.at_ms = now_ms();
            return serde_json::json!({
                "ok": true,
                "url": feed_url_for(&feed.keys[next])
            });
        }
        serde_json::json!({ "ok": true })
    }
}
