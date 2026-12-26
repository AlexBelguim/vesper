//! The videos on a page (vesper_pick.js), for the download panel: which ones are on screen, and
//! the one the user points at.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

/// Known to Vesper's scripts and this module only.
fn key() -> &'static str {
    static KEY: OnceLock<String> = OnceLock::new();
    KEY.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

/// The script every tab and frame starts with.
pub fn init_script() -> String {
    include_str!("vesper_pick.js").replace("__VESPER_PICK_KEY__", key())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PageVideo {
    src: String,
    sources: Vec<String>,
    duration: Option<f64>,
    live: bool,
    width: u32,
    height: u32,
    area: f64,
    playing: bool,
    muted: bool,
    looped: bool,
    frame: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Picked {
    video: Option<PageVideo>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Read {
    videos: Vec<PageVideo>,
    picking: bool,
    picked: Option<Picked>,
}

/// Run one of the script's functions in the tab's top frame. Nothing when the page has no answer
/// within a second (still loading, or too busy).
async fn call(app: &AppHandle, tab_id: &str, function: &str) -> Option<String> {
    let webview = app.get_webview(&crate::webview_label(tab_id))?;
    let js = format!("window.__vesperPick?window.__vesperPick.{function}('{}'):null", key());
    let answer = crate::webview_hooks::eval_json(&webview, js);
    tokio::time::timeout(Duration::from_secs(1), answer).await.ok()?.ok()
}

async fn read(app: &AppHandle, tab_id: &str) -> Option<Read> {
    serde_json::from_str(&call(app, tab_id, "read").await?).ok()
}

/// A picked video the sniffer never listed (an odd content type, no extension) is listed by its
/// address. True when one was sent off to be listed.
fn list_by_address(app: &AppHandle, tab_id: &str, video: &PageVideo) -> bool {
    let state = app.state::<crate::AppState>();
    if !video.src.starts_with("http") || state.media.knows_url(tab_id, &video.src) {
        return false;
    }
    let (title, page_url) = {
        let tabs = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        tabs.find_tab(tab_id).map(|t| (t.title.clone(), t.url.clone())).unwrap_or_default()
    };
    let mut headers = std::collections::HashMap::new();
    // A player in a frame fetches with the frame as referrer.
    if video.frame.starts_with("http") && !page_url.starts_with(&video.frame) {
        headers.insert("Referer".to_string(), format!("{}/", video.frame));
    }
    crate::webview_hooks::enrich_browser_headers(&mut headers, &page_url);
    let kind = crate::media::classify_candidate_from_url(&video.src).unwrap_or("video");
    state
        .media_tx
        .send(crate::media::MediaCandidate {
            tab_id: tab_id.to_string(),
            url: video.src.clone(),
            page_title: title,
            media_kind: kind.to_string(),
            content_type: String::new(),
            size_bytes: None,
            headers,
            manifest_body: None,
            by_hand: true,
        })
        .is_ok()
}

/// The videos on the tab's page, frames included.
#[tauri::command]
pub async fn scan_page_videos(app: AppHandle, tab_id: String) -> Vec<PageVideo> {
    if call(&app, &tab_id, "scan").await.is_none() {
        return Vec::new();
    }
    // The frames answer by message.
    tokio::time::sleep(Duration::from_millis(250)).await;
    read(&app, &tab_id).await.map(|r| r.videos).unwrap_or_default()
}

/// Wait for the user to click a video on the page. Nothing when they press Esc or right-click,
/// leave the tab or the page, or take longer than two minutes.
#[tauri::command]
pub async fn pick_page_video(app: AppHandle, tab_id: String) -> Result<Option<PageVideo>, String> {
    if let Some(webview) = app.get_webview(&crate::webview_label(&tab_id)) {
        let _ = webview.set_focus(); // so that Esc reaches the page
    }
    if call(&app, &tab_id, "start").await.as_deref() != Some("true") {
        return Err("This page can't be picked from. Reload it and try again.".into());
    }
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(120) {
        tokio::time::sleep(Duration::from_millis(200)).await;
        // The panel steps aside while picking: back again, or another tab, means never mind.
        let still_wanted = {
            let state = app.state::<crate::AppState>();
            let tabs = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            tabs.active_tab_id.as_deref() == Some(tab_id.as_str()) && !tabs.sidebar_open
        };
        if !still_wanted {
            break;
        }
        let Some(now) = read(&app, &tab_id).await else {
            continue;
        };
        if let Some(picked) = now.picked {
            if let Some(video) = &picked.video {
                if list_by_address(&app, &tab_id, video) {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
            }
            return Ok(picked.video);
        }
        if !now.picking {
            break; // the page was left or reloaded
        }
    }
    let _ = call(&app, &tab_id, "stop").await;
    Ok(None)
}
