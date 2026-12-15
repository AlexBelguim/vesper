//! Browsing history: every page visited, newest last, kept in history.json
//! in the profile folder.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_ENTRIES: usize = 30_000;
/// Loading the same address again within this time counts as one visit.
const SAME_VISIT_MS: i64 = 30 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Visit {
    pub url: String,
    #[serde(default)]
    pub title: String,
    pub at_ms: i64,
}

#[derive(Default)]
struct Store {
    path: Option<PathBuf>,
    visits: Vec<Visit>,
    dirty: bool,
}

static STORE: Mutex<Store> = Mutex::new(Store { path: None, visits: Vec::new(), dirty: false });

fn store() -> std::sync::MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

fn recordable(url: &str) -> bool {
    match url::Url::parse(url) {
        Ok(u) => matches!(u.scheme(), "http" | "https") && u.host_str() != Some("tauri.localhost"),
        Err(_) => false,
    }
}

/// Read the file and start the background writer.
pub fn init(path: PathBuf) {
    let visits: Vec<Visit> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    {
        let mut st = store();
        st.visits = visits;
        st.path = Some(path);
        st.dirty = false;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(std::time::Duration::from_secs(8));
        flush();
    });
}

/// Write to disk when something changed.
pub fn flush() {
    let (path, body) = {
        let mut st = store();
        if !st.dirty {
            return;
        }
        st.dirty = false;
        let Some(path) = st.path.clone() else {
            return;
        };
        (path, serde_json::to_string(&st.visits).unwrap_or_else(|_| "[]".to_string()))
    };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

pub fn record(url: &str, title: &str, now_ms: i64) {
    if !recordable(url) {
        return;
    }
    let mut st = store();
    let from = st.visits.len().saturating_sub(40);
    let again = st.visits[from..]
        .iter()
        .rposition(|v| v.url == url && now_ms - v.at_ms < SAME_VISIT_MS)
        .map(|i| from + i);
    if let Some(i) = again {
        // The same visit: move it to the front of the list.
        let mut v = st.visits.remove(i);
        v.at_ms = now_ms;
        if !title.trim().is_empty() {
            v.title = title.to_string();
        }
        st.visits.push(v);
    } else {
        st.visits.push(Visit { url: url.to_string(), title: title.to_string(), at_ms: now_ms });
        let extra = st.visits.len().saturating_sub(MAX_ENTRIES);
        if extra > 0 {
            st.visits.drain(..extra);
        }
    }
    st.dirty = true;
}

/// A page told its title after it loaded: put it on its latest visit.
pub fn set_title(url: &str, title: &str) {
    if title.trim().is_empty() {
        return;
    }
    let mut st = store();
    let from = st.visits.len().saturating_sub(40);
    if let Some(v) = st.visits[from..].iter_mut().rev().find(|v| v.url == url) {
        if v.title != title {
            v.title = title.to_string();
            st.dirty = true;
        }
    }
}

/// Newest first; every word of `query` must be in the title or address.
pub fn query(query: &str, offset: usize, limit: usize) -> (Vec<Visit>, usize) {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
    let st = store();
    let hits: Vec<&Visit> = st
        .visits
        .iter()
        .rev()
        .filter(|v| {
            words.is_empty() || {
                let hay = format!("{} {}", v.title, v.url).to_lowercase();
                words.iter().all(|w| hay.contains(w))
            }
        })
        .collect();
    let total = hits.len();
    (hits.into_iter().skip(offset).take(limit).cloned().collect(), total)
}

pub fn delete(url: &str, at_ms: i64) {
    let mut st = store();
    let before = st.visits.len();
    st.visits.retain(|v| !(v.url == url && v.at_ms == at_ms));
    st.dirty |= st.visits.len() != before;
}

/// Remove everything newer than `since_ms` (0: everything).
pub fn clear(since_ms: i64) {
    let mut st = store();
    st.visits.retain(|v| v.at_ms < since_ms);
    st.dirty = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_merges_and_searches() {
        clear(0);
        record("http://tauri.localhost/newtab.html", "New Tab", 1_000);
        record("https://example.org/a", "", 1_000);
        set_title("https://example.org/a", "Alpha page");
        record("https://example.org/b", "Beta", 2_000);
        record("https://example.org/a", "Alpha page", 3_000); // same visit, moved up
        record("https://example.org/a", "Alpha later", 3_000 + SAME_VISIT_MS + 1);
        let (all, total) = query("", 0, 10);
        assert_eq!(total, 3);
        assert_eq!(all[0].title, "Alpha later");
        assert_eq!(all[1].at_ms, 3_000);
        assert_eq!(all[2].title, "Beta");
        assert_eq!(query("beta example", 0, 10).1, 1);
        delete("https://example.org/b", 2_000);
        assert_eq!(query("", 0, 10).1, 2);
        clear(3_001);
        assert_eq!(query("", 0, 10).1, 1);
        clear(0);
    }
}
