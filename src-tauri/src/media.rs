use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{watch, Mutex as AsyncMutex};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaToolsStatus {
    pub ytdlp_installed: bool,
    pub ytdlp_path: Option<String>,
    pub ffmpeg_installed: bool,
    pub ffmpeg_path: Option<String>,
}

fn find_in_path(exe_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(exe_name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// yt-dlp and ffmpeg that came with the installer (the edition for everyone
/// carries both, in its `tools` folder), set once at start.
static BUNDLED_TOOLS: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub fn set_bundled_tools_dir(dir: PathBuf) {
    // Without Windows' long-path prefix: these paths are handed to yt-dlp
    // and ffmpeg as arguments, and not every program takes it.
    let plain = dir.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    let _ = BUNDLED_TOOLS.set(PathBuf::from(plain));
}

fn bundled_tool(exe: &str) -> Option<PathBuf> {
    BUNDLED_TOOLS.get().map(|d| d.join(exe)).filter(|p| p.is_file())
}

pub fn resolve_ytdlp_bin(configured: Option<&str>, bin_dir: &Path) -> Option<PathBuf> {
    if let Some(raw) = configured.map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Some(p);
        }
        if let Some(found) = find_in_path(raw) {
            return Some(found);
        }
        #[cfg(windows)]
        if !raw.to_ascii_lowercase().ends_with(".exe") {
            if let Some(found) = find_in_path(&format!("{raw}.exe")) {
                return Some(found);
            }
        }
    }

    #[cfg(windows)]
    let exe = "yt-dlp.exe";
    #[cfg(not(windows))]
    let exe = "yt-dlp";

    // A copy fetched later with "Install yt-dlp" is newer than the one that
    // came with the installer, so it goes first.
    let managed = bin_dir.join(exe);
    if managed.is_file() {
        return Some(managed);
    }
    if let Some(found) = bundled_tool(exe) {
        return Some(found);
    }

    if let Some(found) = find_in_path(exe) {
        return Some(found);
    }

    #[cfg(windows)]
    {
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            let winget = PathBuf::from(&local_app)
                .join("Microsoft")
                .join("WinGet")
                .join("Links")
                .join("yt-dlp.exe");
            if winget.is_file() {
                return Some(winget);
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let scoop = PathBuf::from(&profile).join("scoop").join("shims").join("yt-dlp.exe");
            if scoop.is_file() {
                return Some(scoop);
            }
        }
        let tools = PathBuf::from(r"C:\tools\yt-dlp.exe");
        if tools.is_file() {
            return Some(tools);
        }
    }

    None
}

pub fn resolve_ffmpeg_bin(bin_dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let exe = "ffmpeg.exe";
    #[cfg(not(windows))]
    let exe = "ffmpeg";

    let managed = bin_dir.join(exe);
    if managed.is_file() {
        return Some(managed);
    }
    if let Some(found) = bundled_tool(exe) {
        return Some(found);
    }
    if let Some(found) = find_in_path(exe) {
        return Some(found);
    }
    #[cfg(windows)]
    {
        let coapp = PathBuf::from(r"C:\Program Files\DownloadHelper CoApp\ffmpeg.exe");
        if coapp.is_file() {
            return Some(coapp);
        }
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            let coapp_user = PathBuf::from(&local_app)
                .join("net.downloadhelper.coapp")
                .join("ffmpeg.exe");
            if coapp_user.is_file() {
                return Some(coapp_user);
            }
        }
    }
    None
}

pub fn media_tools_status(configured_ytdlp: Option<&str>, bin_dir: &Path) -> MediaToolsStatus {
    let ytdlp = resolve_ytdlp_bin(configured_ytdlp, bin_dir);
    let ffmpeg = resolve_ffmpeg_bin(bin_dir);
    MediaToolsStatus {
        ytdlp_installed: ytdlp.is_some(),
        ytdlp_path: ytdlp.map(|p| p.to_string_lossy().to_string()),
        ffmpeg_installed: ffmpeg.is_some(),
        ffmpeg_path: ffmpeg.map(|p| p.to_string_lossy().to_string()),
    }
}

pub async fn install_ytdlp_binary(bin_dir: &Path) -> Result<PathBuf, String> {
    tokio::fs::create_dir_all(bin_dir)
        .await
        .map_err(|e| format!("Failed to create bin folder: {e}"))?;

    #[cfg(windows)]
    let (url, exe) = (
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe",
        "yt-dlp.exe",
    );
    #[cfg(not(windows))]
    let (url, exe) = (
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp",
        "yt-dlp",
    );

    let dest = bin_dir.join(exe);
    let tmp = bin_dir.join(format!("{exe}.tmp"));

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Failed to download yt-dlp: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("yt-dlp download returned HTTP {}", resp.status()));
    }

    let mut file = tokio::fs::File::create(&tmp)
        .await
        .map_err(|e| format!("Failed to create temporary yt-dlp file: {e}"))?;
    let mut written = 0u64;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Download interrupted: {e}"))?
    {
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("Write failed: {e}"))?;
        written += chunk.len() as u64;
    }
    file.flush()
        .await
        .map_err(|e| format!("Flush failed: {e}"))?;
    drop(file);

    if written < 1_000_000 {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(format!(
            "Downloaded yt-dlp file was unexpectedly small ({written} bytes)."
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = tokio::fs::metadata(&tmp).await {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            let _ = tokio::fs::set_permissions(&tmp, perms).await;
        }
    }

    if dest.exists() {
        let _ = tokio::fs::remove_file(&dest).await;
    }
    tokio::fs::rename(&tmp, &dest)
        .await
        .map_err(|e| format!("Failed to move yt-dlp into place: {e}"))?;

    Ok(dest)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaVariant {
    pub label: String,
    pub url: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bandwidth: Option<u64>,
    #[serde(default)]
    pub audio_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedMedia {
    pub id: String,
    pub tab_id: String,
    pub url: String,
    pub title: String,
    pub host_label: String,
    pub media_kind: String, // "hls" | "dash" | "video" | "audio"
    pub content_type: String,
    pub size_bytes: Option<u64>,
    pub headers: HashMap<String, String>,
    pub variants: Vec<MediaVariant>,
    pub is_master: bool,
    pub is_live: bool,
    pub resolution_hint: Option<String>,
    /// Length of the video, when its playlist says.
    #[serde(default)]
    pub duration_secs: Option<f64>,
    pub detected_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeFormat {
    pub label: String,
    pub format_selector: String,
    pub ext: String,
    pub height: Option<u32>,
    pub approx_size_bytes: Option<u64>,
    pub audio_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageMediaProbe {
    pub url: String,
    pub title: String,
    pub uploader: Option<String>,
    pub duration_secs: Option<u64>,
    pub is_live: bool,
    pub formats: Vec<ProbeFormat>,
}

pub struct HlsProbeResult {
    pub variants: Vec<MediaVariant>,
    pub is_master: bool,
    pub is_live: bool,
    pub duration_secs: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JobSignal {
    Running,
    StopAndSave,
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadJob {
    pub id: String,
    pub tab_id: Option<String>,
    pub title: String,
    pub url: String,
    pub output_path: String,
    pub status: String, // "queued" | "downloading" | "muxing" | "waiting" | "paused" | "confirm" | "completed" | "failed" | "cancelled"
    pub progress_pct: Option<f64>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_text: String,
    pub error: Option<String>,
    #[serde(default)]
    pub is_live: bool,
    pub started_at_ms: i64,
    /// Files already saved for a live recording (one per uninterrupted stretch of the stream).
    #[serde(default)]
    pub parts: Vec<String>,
    /// An ordinary file the page offered (file_downloads.rs), not a video.
    #[serde(default)]
    pub is_file: bool,
    /// Paused or broken off half-way, and the rest can still be fetched.
    #[serde(default)]
    pub can_resume: bool,
}

/// A job counts as active (keeps its tab awake, blocks "clear finished") in these states.
pub fn job_is_active(status: &str) -> bool {
    matches!(status, "queued" | "downloading" | "muxing" | "waiting" | "paused" | "confirm")
}

/// How long a dropped live recording keeps watching for the stream to come back.
const LIVE_RESUME_WINDOW: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// How often a waiting live recording re-checks the last known playlist URL.
const LIVE_RESUME_POLL: std::time::Duration = std::time::Duration::from_secs(15);
/// ffmpeg gets this long to produce its first bytes before the attempt counts as failed.
const LIVE_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// A recording whose file stops growing for this long is saved and treated as a dropped stream.
const LIVE_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

#[derive(Debug, Clone)]
struct ResumeHint {
    url: String,
    headers: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct MediaCandidate {
    pub tab_id: String,
    pub url: String,
    pub page_title: String,
    pub media_kind: String,
    pub content_type: String,
    pub size_bytes: Option<u64>,
    pub headers: HashMap<String, String>,
    pub manifest_body: Option<String>,
    /// The user pointed at it on the page: listed even where it would be folded into a playlist.
    pub by_hand: bool,
}

pub struct MediaService {
    detected_by_tab: Mutex<HashMap<String, Vec<DetectedMedia>>>,
    jobs: Mutex<Vec<DownloadJob>>,
    cancel_signals: Mutex<HashMap<String, watch::Sender<JobSignal>>>,
    /// Live jobs waiting for their stream to come back: job id -> (tab id, hint channel).
    resume_signals: Mutex<HashMap<String, (String, watch::Sender<Option<ResumeHint>>)>>,
    probe_cache: Mutex<HashMap<String, PageMediaProbe>>,
}

impl MediaService {
    pub fn new() -> Self {
        Self {
            detected_by_tab: Mutex::new(HashMap::new()),
            jobs: Mutex::new(Vec::new()),
            cancel_signals: Mutex::new(HashMap::new()),
            resume_signals: Mutex::new(HashMap::new()),
            probe_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn get_cached_probe(&self, url: &str) -> Option<PageMediaProbe> {
        let key = normalize_page_url(url);
        self.probe_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    }

    pub fn set_cached_probe(&self, probe: PageMediaProbe) {
        let key = normalize_page_url(&probe.url);
        let mut guard = self.probe_cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() > 64 {
            guard.clear();
        }
        guard.insert(key, probe);
    }

    pub fn clear_tab(&self, tab_id: &str) {
        let mut guard = self.detected_by_tab.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(tab_id);
    }

    /// Whether the tab's list already has this address, as a video or as one of its qualities.
    pub fn knows_url(&self, tab_id: &str, url: &str) -> bool {
        let norm = normalize_media_url(url);
        self.list_for_tab(tab_id).iter().any(|m| {
            normalize_media_url(&m.url) == norm || m.variants.iter().any(|v| normalize_media_url(&v.url) == norm)
        })
    }

    pub fn list_for_tab(&self, tab_id: &str) -> Vec<DetectedMedia> {
        let guard = self.detected_by_tab.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(tab_id).cloned().unwrap_or_default()
    }

    pub fn counts_by_tab(&self) -> HashMap<String, usize> {
        let guard = self.detected_by_tab.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().map(|(k, v)| (k.clone(), v.len())).collect()
    }

    pub fn find_media(&self, media_id: &str) -> Option<DetectedMedia> {
        let guard = self.detected_by_tab.lock().unwrap_or_else(|e| e.into_inner());
        for list in guard.values() {
            if let Some(m) = list.iter().find(|m| m.id == media_id) {
                return Some(m.clone());
            }
        }
        None
    }

    pub fn list_jobs(&self) -> Vec<DownloadJob> {
        let guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        guard.clone()
    }

    pub fn add_job(&self, job: DownloadJob) {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).insert(0, job);
    }

    /// Where the running downloads will end up: those files don't exist yet,
    /// but their names are taken.
    pub fn active_output_paths(&self) -> Vec<String> {
        let guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .filter(|j| job_is_active(&j.status))
            .map(|j| j.output_path.clone())
            .collect()
    }

    /// Is the page of this tab still bringing in a file? (Its view has to stay.)
    pub fn tab_has_file_download(&self, tab_id: &str) -> bool {
        let guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .any(|j| j.is_file && job_is_active(&j.status) && j.tab_id.as_deref() == Some(tab_id))
    }

    pub fn active_download_tab_ids(&self) -> Vec<String> {
        let guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .filter(|j| job_is_active(&j.status))
            .filter_map(|j| j.tab_id.clone())
            .collect()
    }

    /// The page found a (new) stream playlist: hand it to any live recording of that tab that is
    /// waiting for its stream to come back.
    pub fn offer_resume(&self, tab_id: &str, url: &str, media_kind: &str, headers: &HashMap<String, String>) {
        if media_kind != "hls" || is_segment_or_noise_url(url) {
            return;
        }
        let guard = self.resume_signals.lock().unwrap_or_else(|e| e.into_inner());
        for (tid, tx) in guard.values() {
            if tid == tab_id {
                let _ = tx.send(Some(ResumeHint {
                    url: url.to_string(),
                    headers: headers.clone(),
                }));
            }
        }
    }

    /// App is closing: ask every live recording to stop and finalise its file, and wait (up to
    /// `timeout`) for them to finish. Ordinary downloads are left alone.
    pub fn stop_all_live_and_wait(&self, timeout: std::time::Duration) {
        let live_ids: Vec<String> = {
            let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.iter()
                .filter(|j| j.is_live && job_is_active(&j.status))
                .map(|j| j.id.clone())
                .collect()
        };
        if live_ids.is_empty() {
            return;
        }
        for id in &live_ids {
            let _ = self.stop_and_save_job(id);
        }
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            let still = {
                let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
                jobs.iter().any(|j| live_ids.contains(&j.id) && job_is_active(&j.status))
            };
            if !still {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    pub fn update_job<G: FnOnce(&mut DownloadJob)>(&self, job_id: &str, f: G) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = jobs.iter_mut().find(|j| j.id == job_id) {
            f(j);
        }
    }

    pub fn record_candidate(&self, cand: MediaCandidate) -> Option<DetectedMedia> {
        if is_segment_or_noise_url(&cand.url) {
            return None;
        }
        let norm = normalize_media_url(&cand.url);
        let cand_host = host_of(&cand.url);
        let inline_probe = if cand.media_kind == "hls" {
            cand.manifest_body
                .as_deref()
                .map(|b| parse_hls_body_into_probe(&cand.url, b))
        } else {
            None
        };

        let mut guard = self.detected_by_tab.lock().unwrap_or_else(|e| e.into_inner());
        let list = guard.entry(cand.tab_id.clone()).or_default();

        if let Some(existing) = list.iter_mut().find(|m| normalize_media_url(&m.url) == norm) {
            if existing.size_bytes.is_none() && cand.size_bytes.is_some() {
                existing.size_bytes = cand.size_bytes;
            }
            for (k, v) in cand.headers {
                if !v.trim().is_empty() {
                    existing.headers.insert(k, v);
                }
            }
            if let Some(probe) = inline_probe {
                apply_probe_to_media(existing, probe);
                if existing.is_master && !cand_host.is_empty() {
                    let keep_id = existing.id.clone();
                    let any_live_pruned = list
                        .iter()
                        .any(|m| m.id != keep_id && !m.is_master && host_of(&m.url) == cand_host && m.is_live);
                    if any_live_pruned {
                        if let Some(m_keep) = list.iter_mut().find(|m| m.id == keep_id) {
                            m_keep.is_live = true;
                        }
                    }
                    list.retain(|m| m.id == keep_id || m.is_master || host_of(&m.url) != cand_host);
                }
                return Some(
                    list.iter()
                        .find(|m| m.id == existing_id_fallback(list, &norm))
                        .cloned()
                        .unwrap_or_else(|| list[0].clone()),
                );
            }
            return None;
        }

        let is_master_hint = looks_like_master_url(&cand.url)
            || inline_probe.as_ref().is_some_and(|p| p.is_master);

        // Collapse child chunklists & segment blobs once a master HLS/DASH playlist exists on the same host
        // or when this URL is listed as a video/audio variant inside a master playlist.
        let mut matched_master_idx: Option<usize> = None;
        for (idx, m) in list.iter().enumerate() {
            if (m.is_master && !cand_host.is_empty() && host_of(&m.url) == cand_host && (m.media_kind == "hls" || m.media_kind == "dash"))
                || m.variants.iter().any(|v| {
                    normalize_media_url(&v.url) == norm
                        || v.audio_url.as_deref().is_some_and(|au| normalize_media_url(au) == norm)
                })
            {
                matched_master_idx = Some(idx);
                break;
            }
        }
        if let Some(m_idx) = matched_master_idx {
            if !cand.by_hand && matches!(cand.media_kind.as_str(), "hls" | "video" | "audio") && !is_master_hint {
                if inline_probe.as_ref().is_some_and(|p| p.is_live) {
                    list[m_idx].is_live = true;
                }
                return None;
            }
        }

        // Also skip standalone audio chunklists when another HLS playlist is already present on same host
        let lower_u = cand.url.to_ascii_lowercase();
        if lower_u.contains("chunklist_")
            && lower_u.contains("_audio")
            && !cand_host.is_empty()
            && list.iter().any(|m| host_of(&m.url) == cand_host && m.media_kind == "hls")
        {
            return None;
        }

        if list.len() >= 40 {
            if let Some(evict_idx) = list.iter().position(|m| !m.is_master) {
                list.remove(evict_idx);
            } else {
                list.remove(0);
            }
        }

        let mut item = DetectedMedia {
            id: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(),
            tab_id: cand.tab_id,
            url: cand.url.clone(),
            title: infer_media_title(&cand.page_title, &cand.url),
            host_label: format_host_label(&cand.url),
            media_kind: cand.media_kind,
            content_type: cand.content_type,
            size_bytes: cand.size_bytes,
            headers: cand.headers,
            variants: Vec::new(),
            is_master: is_master_hint,
            is_live: false,
            resolution_hint: None,
            duration_secs: None,
            detected_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        if let Some(probe) = inline_probe {
            apply_probe_to_media(&mut item, probe);
        }
        let new_id = item.id.clone();
        let new_is_master = item.is_master;
        list.push(item);

        if new_is_master && !cand_host.is_empty() {
            let any_live_pruned = list
                .iter()
                .any(|m| m.id != new_id && !m.is_master && host_of(&m.url) == cand_host && m.is_live);
            if any_live_pruned {
                if let Some(m_keep) = list.iter_mut().find(|m| m.id == new_id) {
                    m_keep.is_live = true;
                }
            }
            list.retain(|m| m.id == new_id || m.is_master || host_of(&m.url) != cand_host);
        }

        list.iter().find(|m| m.id == new_id).cloned()
    }

    pub fn set_hls_probe(&self, media_id: &str, probe: HlsProbeResult) {
        let mut guard = self.detected_by_tab.lock().unwrap_or_else(|e| e.into_inner());
        let mut master_host_to_prune: Option<(String, String)> = None;
        for (tab_id, list) in guard.iter_mut() {
            if let Some(item) = list.iter_mut().find(|m| m.id == media_id) {
                let was_master = item.is_master;
                apply_probe_to_media(item, probe);
                if item.is_master && !was_master {
                    master_host_to_prune = Some((tab_id.clone(), host_of(&item.url)));
                } else if item.is_master {
                    master_host_to_prune = Some((tab_id.clone(), host_of(&item.url)));
                }
                break;
            }
        }
        if let Some((tab_id, mhost)) = master_host_to_prune {
            if !mhost.is_empty() {
                if let Some(list) = guard.get_mut(&tab_id) {
                    list.retain(|m| m.id == media_id || m.is_master || host_of(&m.url) != mhost);
                }
            }
        }
    }

    pub fn clear_finished_jobs(&self) {
        let mut guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|j| job_is_active(&j.status));
    }

    pub fn cancel_job(&self, job_id: &str) -> Result<(), String> {
        if let Some(tx) = self
            .cancel_signals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(job_id)
        {
            let _ = tx.send(JobSignal::Cancel);
        }
        let mut guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(job) = guard.iter_mut().find(|j| j.id == job_id) {
            if job_is_active(&job.status) {
                job.status = "cancelled".to_string();
                job.speed_text = "Cancelled".to_string();
            }
        }
        Ok(())
    }

    pub fn stop_and_save_job(&self, job_id: &str) -> Result<(), String> {
        if let Some(tx) = self
            .cancel_signals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(job_id)
        {
            let _ = tx.send(JobSignal::StopAndSave);
        } else {
            return Err("Live recording is not active anymore.".to_string());
        }
        let mut guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(job) = guard.iter_mut().find(|j| j.id == job_id) {
            if job.status == "downloading" || job.status == "waiting" {
                job.status = "muxing".to_string();
                job.speed_text = "Finishing & saving…".to_string();
            }
        }
        Ok(())
    }

    pub fn start_download<F>(
        self: &Arc<Self>,
        media_id: &str,
        variant_url: Option<String>,
        download_dir: &Path,
        bin_dir: &Path,
        relay: Arc<crate::stream_relay::MediaRelay>,
        custom_filename: Option<String>,
        on_update: F,
    ) -> Result<DownloadJob, String>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let media = self
            .find_media(media_id)
            .ok_or_else(|| "Detected media item no longer available".to_string())?;
        let chosen_variant = if let Some(ref vu) = variant_url {
            media
                .variants
                .iter()
                .find(|v| v.url == *vu)
                .cloned()
                .or_else(|| {
                    media
                        .variants
                        .iter()
                        .find(|v| normalize_media_url(&v.url) == normalize_media_url(vu))
                        .cloned()
                })
        } else {
            media.variants.first().cloned()
        };
        let preferred_height = chosen_variant.as_ref().and_then(|v| v.height);
        let (target_url, paired_audio_url) = match chosen_variant {
            Some(v) => (v.url, v.audio_url),
            None => (variant_url.unwrap_or_else(|| media.url.clone()), None),
        };
        // The playlist the page itself loaded (often the master): best URL to re-check for a comeback.
        let page_playlist_url = media.url.clone();
        let is_live_stream =
            media.is_live && (media.media_kind == "hls" || media.media_kind == "dash");
        let ext = if media.media_kind == "audio" {
            "m4a"
        } else if is_live_stream {
            "mkv"
        } else {
            guess_extension(&target_url, &media.media_kind)
        };
        let raw_name = custom_filename
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| media.title.clone());
        let output_path = unique_output_path(download_dir, &raw_name, ext);
        if let Some(parent) = output_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create download folder: {e}"))?;
        }

        let job_id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        let job = DownloadJob {
            id: job_id.clone(),
            tab_id: Some(media.tab_id.clone()),
            title: raw_name,
            url: target_url.clone(),
            output_path: output_path.to_string_lossy().to_string(),
            status: "downloading".to_string(),
            progress_pct: if is_live_stream { None } else { Some(0.0) },
            downloaded_bytes: 0,
            total_bytes: media.size_bytes,
            speed_text: if is_live_stream {
                "Connecting live stream…".to_string()
            } else {
                "Starting…".to_string()
            },
            error: None,
            is_live: is_live_stream,
            started_at_ms: chrono::Utc::now().timestamp_millis(),
            parts: Vec::new(),
            is_file: false,
            can_resume: false,
        };

        let (cancel_tx, cancel_rx) = watch::channel(JobSignal::Running);
        self.cancel_signals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(job_id.clone(), cancel_tx);
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(0, job.clone());

        let svc = Arc::clone(self);
        let headers = media.headers.clone();
        let kind = media.media_kind.clone();
        let out_str = job.output_path.clone();
        let id_clone = job_id.clone();
        let ffmpeg_bin = resolve_ffmpeg_bin(bin_dir).unwrap_or_else(|| PathBuf::from("ffmpeg"));

        let log_dir = bin_dir
            .parent()
            .map(|p| p.join("logs"))
            .unwrap_or_else(|| bin_dir.join("logs"));

        tauri::async_runtime::spawn(async move {
            on_update();
            let result = if is_live_stream {
                run_live_recording(
                    &svc,
                    &id_clone,
                    LiveSource {
                        url: target_url.clone(),
                        audio_url: paired_audio_url.clone(),
                        headers: headers.clone(),
                        page_playlist_url,
                        preferred_height,
                    },
                    &out_str,
                    &ffmpeg_bin,
                    &log_dir,
                    relay,
                    cancel_rx,
                    &on_update,
                )
                .await
            } else if kind == "hls" || kind == "dash" {
                let relay_token = relay.register_session(headers.clone());
                let proxied_video = relay.proxy_url(&relay_token, &target_url);
                let proxied_audio = paired_audio_url
                    .as_deref()
                    .map(|au| relay.proxy_url(&relay_token, au));
                let log_path = log_dir.join(format!("ffmpeg-{id_clone}.log"));
                let r = run_ffmpeg_download(
                    &svc,
                    &id_clone,
                    &proxied_video,
                    proxied_audio.as_deref(),
                    &out_str,
                    &ffmpeg_bin,
                    false,
                    Some(&log_path),
                    cancel_rx,
                    &on_update,
                )
                .await
                .map(|_| ());
                relay.unregister_session(&relay_token);
                r
            } else {
                run_http_download(&svc, &id_clone, &target_url, &headers, &out_str, cancel_rx, &on_update)
                    .await
            };

            {
                let mut jobs = svc.jobs.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(j) = jobs.iter_mut().find(|j| j.id == id_clone) {
                    if j.status != "cancelled" {
                        match result {
                            Ok(()) => {
                                j.status = "completed".to_string();
                                j.progress_pct = Some(100.0);
                                if j.parts.len() > 1 {
                                    j.speed_text = format!("Saved {} parts", j.parts.len());
                                } else {
                                    j.speed_text = "Done".to_string();
                                    if let Ok(meta) = std::fs::metadata(&j.output_path) {
                                        if meta.is_file() {
                                            let sz = meta.len();
                                            j.downloaded_bytes = sz;
                                            j.total_bytes = Some(sz);
                                        }
                                    }
                                }
                            }
                            Err(err) => {
                                j.status = "failed".to_string();
                                j.error = Some(err);
                                j.speed_text = "Failed".to_string();
                            }
                        }
                    }
                }
            }
            svc.cancel_signals
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id_clone);
            on_update();
        });

        Ok(job)
    }

    pub fn start_ytdlp_download<F>(
        self: &Arc<Self>,
        page_url: String,
        title: String,
        tab_id: Option<String>,
        ytdlp_bin: Option<String>,
        bin_dir: &Path,
        download_dir: &Path,
        format_selector: Option<String>,
        audio_only: bool,
        on_update: F,
    ) -> Result<DownloadJob, String>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let bin = resolve_ytdlp_bin(ytdlp_bin.as_deref(), bin_dir).ok_or_else(|| {
            "yt-dlp is not installed yet. Click \"Install yt-dlp\" in Media & Downloads.".to_string()
        })?;
        let ffmpeg_bin = resolve_ffmpeg_bin(bin_dir);
        let ffmpeg_dir = ffmpeg_bin.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf()));
        let has_ffmpeg = ffmpeg_bin.is_some();
        std::fs::create_dir_all(download_dir)
            .map_err(|e| format!("Failed to create download folder: {e}"))?;
        let job_id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        let template = download_dir.join("%(title).120B [%(id)s].%(ext)s");
        let job = DownloadJob {
            id: job_id.clone(),
            tab_id,
            title: title.clone(),
            url: page_url.clone(),
            output_path: download_dir.to_string_lossy().to_string(),
            status: "downloading".to_string(),
            progress_pct: Some(0.0),
            downloaded_bytes: 0,
            total_bytes: None,
            speed_text: "Starting yt-dlp…".to_string(),
            error: None,
            is_live: false,
            started_at_ms: chrono::Utc::now().timestamp_millis(),
            parts: Vec::new(),
            is_file: false,
            can_resume: false,
        };

        let (cancel_tx, mut cancel_rx) = watch::channel(JobSignal::Running);
        self.cancel_signals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(job_id.clone(), cancel_tx);
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(0, job.clone());

        let svc = Arc::clone(self);
        let id_clone = job_id.clone();

        tauri::async_runtime::spawn(async move {
            on_update();
            let mut cmd = Command::new(&bin);
            cmd.arg("--newline")
                .arg("--no-playlist");
            if let Some(ff_dir) = &ffmpeg_dir {
                cmd.arg("--ffmpeg-location")
                    .arg(ff_dir.to_string_lossy().to_string());
            }
            if audio_only {
                if has_ffmpeg {
                    cmd.args(["-f", "bestaudio/best", "-x", "--audio-format", "m4a"]);
                } else {
                    cmd.args(["-f", "bestaudio[ext=m4a]/bestaudio"]);
                }
            } else if let Some(sel) = format_selector
                .as_deref()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                cmd.arg("-f").arg(sel);
                if has_ffmpeg {
                    cmd.args(["--merge-output-format", "mp4"]);
                }
            } else if has_ffmpeg {
                cmd.args(["--merge-output-format", "mp4"]);
            }
            cmd.arg("-o")
                .arg(template.to_string_lossy().to_string())
                .arg(&page_url)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            cmd.creation_flags(0x0800_0000);

            let spawned = cmd.spawn();
            let res = match spawned {
                Err(e) => Err(format!(
                    "Could not start '{}': {e}. Install yt-dlp or set its path in Settings.",
                    bin.display()
                )),
                Ok(mut child) => {
                    let stderr_tail = Arc::new(AsyncMutex::new(Vec::<String>::new()));
                    let stderr_task = child.stderr.take().map(|err| {
                        let tail = Arc::clone(&stderr_tail);
                        tauri::async_runtime::spawn(async move {
                            let mut err_lines = BufReader::new(err).lines();
                            while let Ok(Some(l)) = err_lines.next_line().await {
                                let t = l.trim();
                                if !t.is_empty() {
                                    let mut guard = tail.lock().await;
                                    guard.push(t.to_string());
                                    if guard.len() > 6 {
                                        guard.remove(0);
                                    }
                                }
                            }
                        })
                    });

                    let stdout = child.stdout.take();
                    if let Some(out) = stdout {
                        let mut lines = BufReader::new(out).lines();
                        loop {
                            tokio::select! {
                                _ = cancel_rx.changed() => {
                                    if *cancel_rx.borrow() != JobSignal::Running {
                                        let _ = child.kill().await;
                                        break;
                                    }
                                }
                                line = lines.next_line() => {
                                    match line {
                                        Ok(Some(l)) => {
                                            if let Some(pct) = parse_ytdlp_percent(&l) {
                                                let speed_txt = parse_ytdlp_speed(&l)
                                                    .unwrap_or_else(|| format!("{pct:.1}%"));
                                                {
                                                    let mut jobs = svc.jobs.lock().unwrap_or_else(|e| e.into_inner());
                                                    if let Some(j) = jobs.iter_mut().find(|j| j.id == id_clone) {
                                                        j.progress_pct = Some(pct);
                                                        j.speed_text = speed_txt;
                                                        if let Some(total) = parse_ytdlp_total(&l) {
                                                            j.total_bytes = Some(total);
                                                            j.downloaded_bytes = (total as f64 * pct / 100.0) as u64;
                                                        }
                                                    }
                                                }
                                                on_update();
                                            }
                                            if let Some(clean) = parse_ytdlp_output_path(&l) {
                                                let mut jobs = svc.jobs.lock().unwrap_or_else(|e| e.into_inner());
                                                if let Some(j) = jobs.iter_mut().find(|j| j.id == id_clone) {
                                                    j.output_path = clean;
                                                }
                                            }
                                        }
                                        Ok(None) | Err(_) => break,
                                    }
                                }
                            }
                        }
                    }
                    let status = child.wait().await;
                    if let Some(t) = stderr_task {
                        let _ = t.await;
                    }
                    let err_msg = {
                        let guard = stderr_tail.lock().await;
                        guard.last().cloned()
                    };
                    match status {
                        Ok(s) if s.success() => Ok(()),
                        Ok(s) => Err(err_msg.unwrap_or_else(|| format!("yt-dlp exited with code {:?}", s.code()))),
                        Err(e) => Err(format!("yt-dlp wait failed: {e}")),
                    }
                }
            };

            {
                let mut jobs = svc.jobs.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(j) = jobs.iter_mut().find(|j| j.id == id_clone) {
                    if j.status != "cancelled" {
                        match res {
                            Ok(()) => {
                                j.status = "completed".to_string();
                                j.progress_pct = Some(100.0);
                                j.speed_text = "Done".to_string();
                                if let Ok(meta) = std::fs::metadata(&j.output_path) {
                                    if meta.is_file() {
                                        let sz = meta.len();
                                        j.downloaded_bytes = sz;
                                        j.total_bytes = Some(sz);
                                    }
                                }
                            }
                            Err(err) => {
                                j.status = "failed".to_string();
                                j.error = Some(err);
                                j.speed_text = "Failed".to_string();
                            }
                        }
                    }
                }
            }
            svc.cancel_signals
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id_clone);
            on_update();
        });

        Ok(job)
    }
}

pub fn classify_candidate_from_url(url: &str) -> Option<&'static str> {
    let lower = url.to_ascii_lowercase();
    let path_part = lower.split('?').next().unwrap_or(&lower);
    if path_part.ends_with(".m3u8") || lower.contains(".m3u8?") {
        return Some("hls");
    }
    if path_part.ends_with(".mpd") || lower.contains(".mpd?") {
        return Some("dash");
    }
    if path_part.ends_with(".mp4")
        || path_part.ends_with(".mkv")
        || path_part.ends_with(".webm")
        || path_part.ends_with(".mov")
    {
        return Some("video");
    }
    if path_part.ends_with(".m4a") || path_part.ends_with(".mp3") || path_part.ends_with(".flac") {
        return Some("audio");
    }
    None
}

pub fn classify_candidate_from_content_type(ct: &str) -> Option<&'static str> {
    let lower = ct.to_ascii_lowercase();
    if lower.contains("mpegurl") {
        return Some("hls");
    }
    if lower.contains("dash+xml") {
        return Some("dash");
    }
    if lower.starts_with("video/") {
        return Some("video");
    }
    if lower.starts_with("audio/") {
        return Some("audio");
    }
    None
}

pub fn resolve_media_stream_pair(
    media: &DetectedMedia,
    variant_url: Option<String>,
) -> (String, Option<String>) {
    let chosen_variant = if let Some(ref vu) = variant_url {
        media
            .variants
            .iter()
            .find(|v| v.url == *vu)
            .cloned()
            .or_else(|| {
                media
                    .variants
                    .iter()
                    .find(|v| normalize_media_url(&v.url) == normalize_media_url(vu))
                    .cloned()
            })
    } else {
        media.variants.first().cloned()
    };
    match chosen_variant {
        Some(v) => (v.url, v.audio_url),
        None => (variant_url.unwrap_or_else(|| media.url.clone()), None),
    }
}

fn existing_id_fallback(list: &[DetectedMedia], norm: &str) -> String {
    list.iter()
        .find(|m| normalize_media_url(&m.url) == norm)
        .map(|m| m.id.clone())
        .unwrap_or_default()
}

fn apply_probe_to_media(item: &mut DetectedMedia, probe: HlsProbeResult) {
    item.duration_secs = probe.duration_secs.or(item.duration_secs);
    item.is_master = item.is_master || probe.is_master;
    item.is_live = item.is_live || probe.is_live;
    if !probe.variants.is_empty() {
        if let Some(top) = probe.variants.first() {
            let top_res = top
                .height
                .map(|h| format!("{h}p"))
                .unwrap_or_else(|| "Multi".to_string());
            item.resolution_hint = Some(if probe.variants.len() > 1 {
                format!("{top_res} · {} qualities", probe.variants.len())
            } else {
                top_res
            });
        }
        item.variants = probe.variants;
    }
}

pub fn parse_hls_attributes(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in raw.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
            ',' if !in_quotes => {
                if !cur.trim().is_empty() {
                    parts.push(cur.trim().to_string());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_string());
    }
    for part in parts {
        if let Some((k, v)) = part.split_once('=') {
            let key = k.trim().to_ascii_uppercase();
            let val = v.trim().trim_matches('"').to_string();
            map.insert(key, val);
        }
    }
    map
}

pub fn parse_hls_master_playlist(base_url: &str, body: &str) -> Vec<MediaVariant> {
    let base = url::Url::parse(base_url).ok();
    let lines: Vec<&str> = body.lines().map(|l| l.trim()).collect();

    // Pass 1: collect audio groups declared via #EXT-X-MEDIA:TYPE=AUDIO,...,URI="..."
    let mut audio_groups: HashMap<String, (bool, String)> = HashMap::new();
    for line in &lines {
        if !line.starts_with("#EXT-X-MEDIA:") {
            continue;
        }
        let attrs = parse_hls_attributes(&line["#EXT-X-MEDIA:".len()..]);
        if attrs.get("TYPE").map(|s| s.as_str()) != Some("AUDIO") {
            continue;
        }
        let Some(group_id) = attrs.get("GROUP-ID").filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(raw_uri) = attrs.get("URI").filter(|s| !s.is_empty()) else {
            continue;
        };
        let resolved = match &base {
            Some(b) => b
                .join(raw_uri)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| raw_uri.to_string()),
            None => raw_uri.to_string(),
        };
        let is_default = attrs.get("DEFAULT").map(|s| s == "YES").unwrap_or(false);
        let replace = match audio_groups.get(group_id) {
            None => true,
            Some((existing_def, _)) => is_default && !existing_def,
        };
        if replace {
            audio_groups.insert(group_id.clone(), (is_default, resolved));
        }
    }

    // Pass 2: collect video stream variants paired with matching audio URI
    let mut variants = Vec::new();
    let mut seen_urls = std::collections::HashSet::new();

    for i in 0..lines.len() {
        let line = lines[i];
        if !line.starts_with("#EXT-X-STREAM-INF:") {
            continue;
        }
        let attrs = parse_hls_attributes(&line["#EXT-X-STREAM-INF:".len()..]);
        let next_uri = lines
            .iter()
            .skip(i + 1)
            .find(|l| !l.is_empty() && !l.starts_with('#'));
        let Some(raw_uri) = next_uri else {
            continue;
        };
        let resolved = match &base {
            Some(b) => b
                .join(raw_uri)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| raw_uri.to_string()),
            None => raw_uri.to_string(),
        };
        if !seen_urls.insert(normalize_media_url(&resolved)) {
            continue;
        }

        let bandwidth: Option<u64> = attrs
            .get("BANDWIDTH")
            .or_else(|| attrs.get("AVERAGE-BANDWIDTH"))
            .and_then(|v| v.parse().ok());
        let (width, height) = attrs
            .get("RESOLUTION")
            .map(|val| {
                let mut dims = val.split('x');
                (
                    dims.next().and_then(|w| w.parse::<u32>().ok()),
                    dims.next().and_then(|h| h.parse::<u32>().ok()),
                )
            })
            .unwrap_or((None, None));
        let fps: Option<u32> = attrs
            .get("FRAME-RATE")
            .and_then(|v| v.parse::<f64>().ok())
            .map(|f| f.round() as u32)
            .filter(|&f| f >= 48);

        let audio_url = attrs
            .get("AUDIO")
            .and_then(|gid| audio_groups.get(gid))
            .map(|(_, u)| u.clone());

        let res_label = match height {
            Some(h) => {
                if let Some(f) = fps {
                    format!("{h}p{f}")
                } else {
                    format!("{h}p")
                }
            }
            None => "Stream".to_string(),
        };
        let bw_label = bandwidth
            .map(|b| {
                if b >= 1_000_000 {
                    format!("{:.1} Mbps", b as f64 / 1_000_000.0)
                } else {
                    format!("{} kbps", b / 1000)
                }
            })
            .unwrap_or_default();
        let label = if bw_label.is_empty() {
            res_label
        } else {
            format!("{res_label} · {bw_label}")
        };
        variants.push(MediaVariant {
            label,
            url: resolved,
            width,
            height,
            bandwidth,
            audio_url,
        });
    }

    variants.sort_by(|a, b| {
        b.height
            .unwrap_or(0)
            .cmp(&a.height.unwrap_or(0))
            .then_with(|| b.bandwidth.unwrap_or(0).cmp(&a.bandwidth.unwrap_or(0)))
    });
    variants
}

pub fn parse_hls_body_into_probe(url: &str, body: &str) -> HlsProbeResult {
    let variants = parse_hls_master_playlist(url, body);
    let is_master = !variants.is_empty();
    let lower_u = url.to_ascii_lowercase();
    let is_live = if is_master {
        lower_u.contains("live-hls")
            || lower_u.contains("/live/")
            || lower_u.contains("sfm4s")
            || lower_u.contains("llhls")
            || lower_u.contains("live.mmcdn")
            || body.contains("#EXT-X-PART-INF")
            || body.contains("#EXT-X-SERVER-CONTROL")
    } else {
        body.contains("#EXTM3U") && !body.contains("#EXT-X-ENDLIST")
    };
    let duration_secs = if is_master || is_live { None } else { playlist_seconds(body) };
    HlsProbeResult {
        variants,
        is_master,
        is_live,
        duration_secs,
    }
}

/// The length of a finished media playlist: its segments added up.
fn playlist_seconds(body: &str) -> Option<f64> {
    if !body.contains("#EXT-X-ENDLIST") {
        return None;
    }
    let total: f64 = body
        .lines()
        .filter_map(|l| l.trim().strip_prefix("#EXTINF:"))
        .filter_map(|l| l.split(',').next()?.trim().parse::<f64>().ok())
        .sum();
    (total > 0.0).then_some(total)
}

pub async fn probe_hls_playlist(url: &str, headers: &HashMap<String, String>) -> HlsProbeResult {
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    else {
        return HlsProbeResult {
            variants: Vec::new(),
            is_master: false,
            is_live: false,
            duration_secs: None,
        };
    };
    let mut req = client.get(url);
    for (k, v) in headers {
        if matches!(
            k.to_ascii_lowercase().as_str(),
            "cookie" | "referer" | "origin" | "user-agent" | "authorization"
        ) {
            req = req.header(k.as_str(), v.as_str());
        }
    }
    let Ok(resp) = req.send().await else {
        return HlsProbeResult {
            variants: Vec::new(),
            is_master: false,
            is_live: false,
            duration_secs: None,
        };
    };
    if !resp.status().is_success() {
        return HlsProbeResult {
            variants: Vec::new(),
            is_master: false,
            is_live: false,
            duration_secs: None,
        };
    }
    let Ok(text) = resp.text().await else {
        return HlsProbeResult {
            variants: Vec::new(),
            is_master: false,
            is_live: false,
            duration_secs: None,
        };
    };
    let mut probe = parse_hls_body_into_probe(url, &text);
    if probe.is_master && !probe.is_live {
        if let Some(first_var) = probe.variants.first() {
            let mut vreq = client.get(&first_var.url);
            for (k, v) in headers {
                if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "cookie" | "referer" | "origin" | "user-agent" | "authorization"
                ) {
                    vreq = vreq.header(k.as_str(), v.as_str());
                }
            }
            if let Ok(Ok(vresp)) =
                tokio::time::timeout(std::time::Duration::from_secs(5), vreq.send()).await
            {
                if vresp.status().is_success() {
                    if let Ok(vtext) = vresp.text().await {
                        if vtext.contains("#EXTM3U") && !vtext.contains("#EXT-X-ENDLIST") {
                            probe.is_live = true;
                        }
                        probe.duration_secs = playlist_seconds(&vtext);
                    }
                }
            }
        }
    }
    probe
}

pub async fn probe_page_with_ytdlp(
    page_url: &str,
    ytdlp_bin: Option<&str>,
    bin_dir: &Path,
) -> Result<PageMediaProbe, String> {
    let bin = resolve_ytdlp_bin(ytdlp_bin, bin_dir).ok_or_else(|| {
        "yt-dlp is not installed yet. Click \"Install yt-dlp\" first.".to_string()
    })?;

    let mut cmd = Command::new(&bin);
    cmd.args(["--dump-single-json", "--no-playlist", "--no-warnings", page_url])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let out = tokio::time::timeout(std::time::Duration::from_secs(18), cmd.output())
        .await
        .map_err(|_| "yt-dlp format scan timed out.".to_string())?
        .map_err(|e| format!("Failed to run yt-dlp: {e}"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("yt-dlp exited with code {:?}", out.status.code())
        } else {
            err.lines().last().unwrap_or(&err).to_string()
        });
    }

    let json: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("Failed to parse yt-dlp metadata: {e}"))?;

    let title = json
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("Video")
        .to_string();
    let uploader = json
        .get("uploader")
        .or_else(|| json.get("channel"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let duration_secs = json.get("duration").and_then(|v| v.as_u64());
    let is_live = json.get("is_live").and_then(|v| v.as_bool()).unwrap_or(false);

    let mut best_audio_bytes: Option<u64> = None;
    let mut by_height: std::collections::BTreeMap<u32, (Option<u64>, Option<u32>, String)> =
        std::collections::BTreeMap::new();

    if let Some(arr) = json.get("formats").and_then(|v| v.as_array()) {
        for f in arr {
            let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
            let acodec = f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none");
            let sz = f
                .get("filesize")
                .or_else(|| f.get("filesize_approx"))
                .and_then(|v| v.as_u64());
            let ext = f.get("ext").and_then(|v| v.as_str()).unwrap_or("mp4");

            if vcodec == "none" && acodec != "none" {
                let better = best_audio_bytes.map(|b| sz.unwrap_or(0) > b).unwrap_or(true);
                if better && sz.is_some() {
                    best_audio_bytes = sz;
                }
                continue;
            }
            if vcodec != "none" {
                if let Some(h) = f.get("height").and_then(|v| v.as_u64()).map(|n| n as u32) {
                    if h == 0 {
                        continue;
                    }
                    let fps = f.get("fps").and_then(|v| v.as_u64()).map(|n| n as u32);
                    let entry = by_height.entry(h).or_insert((None, fps, ext.to_string()));
                    if entry.0.is_none() || (ext == "mp4" && sz.is_some()) {
                        *entry = (sz.or(entry.0), fps.or(entry.1), ext.to_string());
                    }
                }
            }
        }
    }

    let mut formats = Vec::new();
    formats.push(ProbeFormat {
        label: "Best Quality (Auto MP4)".to_string(),
        format_selector: "bestvideo+bestaudio/best".to_string(),
        ext: "mp4".to_string(),
        height: by_height.keys().next_back().copied(),
        approx_size_bytes: by_height
            .values()
            .next_back()
            .and_then(|(v, _, _)| *v)
            .map(|v| v + best_audio_bytes.unwrap_or(0)),
        audio_only: false,
    });

    for (&h, (v_sz, fps, _ext)) in by_height.iter().rev() {
        let total_sz = v_sz.map(|s| s + best_audio_bytes.unwrap_or(0));
        let fps_txt = fps.filter(|&r| r >= 48).map(|r| format!("{r}")).unwrap_or_default();
        let sz_txt = total_sz
            .map(|b| format!(" · ~{:.1} MB", b as f64 / 1_048_576.0))
            .unwrap_or_default();
        formats.push(ProbeFormat {
            label: format!("{h}p{fps_txt} MP4{sz_txt}"),
            format_selector: format!(
                "bestvideo[height<={h}]+bestaudio/best[height<={h}]/best"
            ),
            ext: "mp4".to_string(),
            height: Some(h),
            approx_size_bytes: total_sz,
            audio_only: false,
        });
    }

    let audio_sz = best_audio_bytes
        .map(|b| format!(" · ~{:.1} MB", b as f64 / 1_048_576.0))
        .unwrap_or_default();
    formats.push(ProbeFormat {
        label: format!("Audio Only (M4A){audio_sz}"),
        format_selector: "bestaudio/best".to_string(),
        ext: "m4a".to_string(),
        height: None,
        approx_size_bytes: best_audio_bytes,
        audio_only: true,
    });

    Ok(PageMediaProbe {
        url: page_url.to_string(),
        title,
        uploader,
        duration_secs,
        is_live,
        formats,
    })
}

struct LiveSource {
    url: String,
    audio_url: Option<String>,
    headers: HashMap<String, String>,
    /// The playlist the page loaded (master or media), re-checked while waiting for a comeback.
    page_playlist_url: String,
    preferred_height: Option<u32>,
}

fn file_len(path: &str) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// `base.mkv` -> `base (part 2).mkv`, never overwriting an existing file.
fn part_output_path(first: &str, part: u32) -> String {
    let p = Path::new(first);
    let dir = p.parent().unwrap_or_else(|| Path::new("."));
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("recording");
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("mkv");
    let mut n = part;
    loop {
        let cand = dir.join(format!("{stem} (part {n}).{ext}"));
        if !cand.exists() {
            return cand.to_string_lossy().to_string();
        }
        n += 1;
    }
}

/// Is this playlist live and serving right now? Returns the (video, audio) pair to record.
async fn resolve_live_stream(
    url: &str,
    headers: &HashMap<String, String>,
    preferred_height: Option<u32>,
) -> Option<(String, Option<String>)> {
    let probe = probe_hls_playlist(url, headers).await;
    if probe.is_master {
        if !probe.is_live {
            return None;
        }
        let pick = preferred_height
            .and_then(|h| probe.variants.iter().find(|v| v.height == Some(h)))
            .or_else(|| probe.variants.first())?;
        return Some((pick.url.clone(), pick.audio_url.clone()));
    }
    if probe.is_live {
        Some((url.to_string(), None))
    } else {
        None
    }
}

/// Removes a job's resume channel when the recording loop ends, whichever way it ends.
struct ResumeGuard<'a>(&'a MediaService, &'a str);
impl Drop for ResumeGuard<'_> {
    fn drop(&mut self) {
        self.0
            .resume_signals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(self.1);
    }
}

/// Records a live stream and keeps going when it drops: every uninterrupted stretch is saved as its
/// own file, and for `LIVE_RESUME_WINDOW` after a drop it watches for the stream to come back (the
/// last playlist URLs, or a new playlist the tab's page loads) and starts a new part.
async fn run_live_recording<F: Fn()>(
    svc: &MediaService,
    job_id: &str,
    source: LiveSource,
    first_output: &str,
    ffmpeg_bin: &Path,
    log_dir: &Path,
    relay: Arc<crate::stream_relay::MediaRelay>,
    cancel_rx: watch::Receiver<JobSignal>,
    on_update: &F,
) -> Result<(), String> {
    let tab_id = {
        let jobs = svc.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.iter().find(|j| j.id == job_id).and_then(|j| j.tab_id.clone())
    };
    let (resume_tx, mut resume_rx) = watch::channel::<Option<ResumeHint>>(None);
    if let Some(tid) = tab_id {
        svc.resume_signals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(job_id.to_string(), (tid, resume_tx));
    }
    let _guard = ResumeGuard(svc, job_id);

    let log_path = log_dir.join(format!("ffmpeg-{job_id}.log"));
    let mut url = source.url.clone();
    let mut audio = source.audio_url.clone();
    let mut headers = source.headers.clone();
    let mut recheck_urls: Vec<String> = vec![source.page_playlist_url.clone()];
    if source.url != source.page_playlist_url {
        recheck_urls.push(source.url.clone());
    }
    let mut output = first_output.to_string();
    let mut saved: Vec<String> = Vec::new();
    let mut saved_bytes: u64 = 0;
    let mut last_err: Option<String> = None;

    loop {
        {
            let out_c = output.clone();
            let n_saved = saved.len();
            svc.update_job(job_id, |j| {
                j.status = "downloading".to_string();
                j.output_path = out_c;
                j.downloaded_bytes = saved_bytes;
                j.speed_text = if n_saved == 0 {
                    "Connecting live stream…".to_string()
                } else {
                    format!("Reconnecting… ({n_saved} part(s) saved)")
                };
            });
        }
        on_update();

        let token = relay.register_session(headers.clone());
        let pv = relay.proxy_url(&token, &url);
        let pa = audio.as_deref().map(|a| relay.proxy_url(&token, a));
        let r = run_ffmpeg_download(
            svc,
            job_id,
            &pv,
            pa.as_deref(),
            &output,
            ffmpeg_bin,
            true,
            Some(&log_path),
            cancel_rx.clone(),
            on_update,
        )
        .await;
        relay.unregister_session(&token);

        let sig = *cancel_rx.borrow();
        if sig == JobSignal::Cancel {
            return Ok(());
        }
        let len = file_len(&output);
        if len > 0 {
            saved_bytes += len;
            saved.push(output.clone());
            let parts = saved.clone();
            svc.update_job(job_id, |j| {
                j.parts = parts;
                j.downloaded_bytes = saved_bytes;
            });
        } else {
            let _ = std::fs::remove_file(&output);
        }
        if let Err(e) = &r {
            last_err = Some(e.clone());
        }
        if sig == JobSignal::StopAndSave {
            break;
        }

        // The stream dropped, stalled or never started: wait for it to come back.
        let waiting_text = match (&last_err, saved.len()) {
            (Some(e), 0) => format!("Stream not available ({e}) — waiting for it to start"),
            (None, 0) => "Stream not available — waiting for it to start".to_string(),
            (_, n) => format!("Stream offline — {n} part(s) saved, waiting for it to come back"),
        };
        svc.update_job(job_id, |j| {
            j.status = "waiting".to_string();
            j.speed_text = waiting_text;
        });
        on_update();

        let deadline = tokio::time::Instant::now() + LIVE_RESUME_WINDOW;
        let mut cancel_wait = cancel_rx.clone();
        let next: Option<(String, Option<String>, HashMap<String, String>)> = loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => break None,
                changed = cancel_wait.changed() => {
                    let s = *cancel_wait.borrow();
                    if changed.is_err() || s != JobSignal::Running {
                        break None;
                    }
                }
                changed = resume_rx.changed() => {
                    if changed.is_err() {
                        // No sender any more: fall back to polling only.
                        tokio::time::sleep(LIVE_RESUME_POLL).await;
                        continue;
                    }
                    let hint = resume_rx.borrow_and_update().clone();
                    if let Some(h) = hint {
                        if let Some((v, a)) = resolve_live_stream(&h.url, &h.headers, source.preferred_height).await {
                            if !recheck_urls.contains(&h.url) {
                                recheck_urls.insert(0, h.url.clone());
                            }
                            break Some((v, a, h.headers));
                        }
                    }
                }
                _ = tokio::time::sleep(LIVE_RESUME_POLL) => {
                    let mut found = None;
                    for u in &recheck_urls {
                        if let Some((v, a)) = resolve_live_stream(u, &headers, source.preferred_height).await {
                            found = Some((v, a, headers.clone()));
                            break;
                        }
                    }
                    if found.is_some() {
                        break found;
                    }
                }
            }
        };
        if *cancel_rx.borrow() == JobSignal::Cancel {
            return Ok(());
        }
        match next {
            Some((v, a, h)) => {
                url = v;
                audio = a;
                headers = h;
                output = part_output_path(first_output, saved.len() as u32 + 1);
            }
            None => break,
        }
    }

    if saved.is_empty() {
        return Err(last_err.unwrap_or_else(|| "The live stream never delivered any video.".to_string()));
    }
    let first = saved[0].clone();
    svc.update_job(job_id, |j| {
        j.output_path = first;
        j.downloaded_bytes = saved_bytes;
        j.total_bytes = Some(saved_bytes);
    });
    Ok(())
}

async fn run_ffmpeg_download<F: Fn()>(
    svc: &MediaService,
    job_id: &str,
    proxied_video_url: &str,
    proxied_audio_url: Option<&str>,
    output_path: &str,
    ffmpeg_bin: &Path,
    is_live: bool,
    log_path: Option<&Path>,
    mut cancel_rx: watch::Receiver<JobSignal>,
    on_update: &F,
) -> Result<(), String> {
    let input_opts = [
        "-allowed_extensions",
        "ALL",
        "-protocol_whitelist",
        "file,http,https,tcp,tls,crypto",
        "-icy",
        "0",
        "-http_seekable",
        "0",
        "-http_persistent",
        "0",
        "-seg_max_retry",
        "5",
        "-max_reload",
        "10",
        "-rw_timeout",
        "20000000",
        "-analyzeduration",
        "10M",
        "-probesize",
        "10M",
    ];

    let mut cmd = Command::new(ffmpeg_bin);
    cmd.arg("-y");
    cmd.args(input_opts);
    cmd.arg("-i").arg(proxied_video_url);
    if let Some(audio_url) = proxied_audio_url {
        cmd.args(input_opts);
        cmd.arg("-i").arg(audio_url);
        cmd.args(["-map", "0:v:0", "-map", "1:a:0?"]);
    } else {
        cmd.args(["-map", "0:v:0?", "-map", "0:a:0?"]);
    }
    cmd.args(["-c", "copy", "-avoid_negative_ts", "make_zero"]);
    if !is_live && output_path.to_ascii_lowercase().ends_with(".mp4") {
        cmd.arg("-movflags").arg("+faststart");
    }
    if is_live {
        // Flush often so a recording cut off by a crash or power loss is still playable.
        cmd.args(["-flush_packets", "1"]);
    }
    cmd.arg("-progress")
        .arg("pipe:1")
        .arg("-nostats")
        .arg(output_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg: {e}"))?;
    let mut child_stdin = child.stdin.take();
    let stderr_tail = Arc::new(AsyncMutex::new(Vec::<String>::new()));
    let log_file = log_path.and_then(|lp| {
        if let Some(parent) = lp.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::OpenOptions::new().create(true).append(true).open(lp).ok()
    });
    let stderr_task = child.stderr.take().map(|err| {
        let tail = Arc::clone(&stderr_tail);
        let header = format!(
            "\n=== {} ffmpeg -> {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            output_path
        );
        tauri::async_runtime::spawn(async move {
            use std::io::Write as _;
            let mut log_file = log_file;
            if let Some(f) = log_file.as_mut() {
                let _ = f.write_all(header.as_bytes());
            }
            let mut err_lines = BufReader::new(err).lines();
            while let Ok(Some(l)) = err_lines.next_line().await {
                let t = l.trim();
                if !t.is_empty() {
                    if let Some(f) = log_file.as_mut() {
                        let _ = writeln!(f, "{t}");
                    }
                    let mut guard = tail.lock().await;
                    guard.push(t.to_string());
                    if guard.len() > 6 {
                        guard.remove(0);
                    }
                }
            }
        })
    });

    let mut stopped_to_save = false;
    let mut watchdog_err: Option<String> = None;
    let stdout = child.stdout.take();
    if let Some(out) = stdout {
        let mut lines = BufReader::new(out).lines();
        let mut last_emit = std::time::Instant::now();
        let mut rec_time = String::new();
        let mut rec_speed = String::new();
        let started = std::time::Instant::now();
        let mut last_size: u64 = 0;
        let mut last_growth = std::time::Instant::now();
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
        loop {
            tokio::select! {
                _ = cancel_rx.changed() => {
                    let sig = *cancel_rx.borrow();
                    if sig == JobSignal::Cancel {
                        drop(child_stdin.take());
                        let _ = child.kill().await;
                        let _ = std::fs::remove_file(output_path);
                        return Ok(());
                    } else if sig == JobSignal::StopAndSave && !stopped_to_save {
                        stopped_to_save = true;
                        if let Some(mut stdin) = child_stdin.take() {
                            let _ = stdin.write_all(b"q\n").await;
                            let _ = stdin.flush().await;
                        }
                        break;
                    }
                }
                _ = tick.tick(), if is_live => {
                    // Watchdogs: a live input that never starts, or one that silently stops
                    // delivering, would otherwise leave ffmpeg (and the job) hanging forever.
                    let size = file_len(output_path);
                    if size > last_size {
                        last_size = size;
                        last_growth = std::time::Instant::now();
                    }
                    let reason = if last_size == 0 && started.elapsed() >= LIVE_CONNECT_TIMEOUT {
                        Some(format!("no video after {} s", LIVE_CONNECT_TIMEOUT.as_secs()))
                    } else if last_size > 0 && last_growth.elapsed() >= LIVE_STALL_TIMEOUT {
                        Some(format!("stream stalled for {} s", LIVE_STALL_TIMEOUT.as_secs()))
                    } else {
                        None
                    };
                    if let Some(reason) = reason {
                        watchdog_err = Some(reason);
                        stopped_to_save = true;
                        if let Some(mut stdin) = child_stdin.take() {
                            let _ = stdin.write_all(b"q\n").await;
                            let _ = stdin.flush().await;
                        }
                        break;
                    }
                }
                line = lines.next_line() => {
                    match line {
                        Ok(Some(l)) => {
                            if let Some(bytes_str) = l.strip_prefix("total_size=") {
                                let parsed_bytes = bytes_str
                                    .trim()
                                    .parse::<u64>()
                                    .ok()
                                    .or_else(|| std::fs::metadata(output_path).ok().map(|m| m.len()));
                                if let Some(bytes) = parsed_bytes {
                                    let mut jobs = svc.jobs.lock().unwrap_or_else(|e| e.into_inner());
                                    if let Some(j) = jobs.iter_mut().find(|j| j.id == job_id) {
                                        let earlier: u64 = j.parts.iter().map(|p| file_len(p)).sum();
                                        j.downloaded_bytes = earlier + bytes;
                                    }
                                }
                            } else if let Some(t) = l.strip_prefix("out_time=") {
                                rec_time = t.split('.').next().unwrap_or(t).trim().to_string();
                            } else if let Some(speed) = l.strip_prefix("speed=") {
                                rec_speed = speed.trim().to_string();
                            }
                            if (!rec_time.is_empty() || !rec_speed.is_empty()) && l.starts_with("progress=") {
                                let mut jobs = svc.jobs.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(j) = jobs.iter_mut().find(|j| j.id == job_id) {
                                    if j.downloaded_bytes == 0 {
                                        if let Ok(meta) = std::fs::metadata(output_path) {
                                            j.downloaded_bytes = meta.len();
                                        }
                                    }
                                    let part_note = if j.parts.is_empty() {
                                        String::new()
                                    } else {
                                        format!(" · part {}", j.parts.len() + 1)
                                    };
                                    j.speed_text = if is_live {
                                        if rec_time.is_empty() {
                                            format!("Recording {rec_speed}{part_note}")
                                        } else if rec_speed.is_empty() {
                                            format!("Recording {rec_time}{part_note}")
                                        } else {
                                            format!("Recording {rec_time} · {rec_speed}{part_note}")
                                        }
                                    } else {
                                        format!("Remuxing {rec_speed}")
                                    };
                                }
                            }
                            if last_emit.elapsed().as_millis() >= 1000 {
                                last_emit = std::time::Instant::now();
                                on_update();
                            }
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
            }
        }
    }

    let status = if stopped_to_save {
        match tokio::time::timeout(std::time::Duration::from_secs(8), child.wait()).await {
            Ok(res) => res.map_err(|e| format!("ffmpeg wait failed: {e}"))?,
            Err(_) => {
                let _ = child.kill().await;
                child.wait().await.map_err(|e| format!("ffmpeg wait failed: {e}"))?
            }
        }
    } else {
        child
            .wait()
            .await
            .map_err(|e| format!("ffmpeg failed: {e}"))?
    };
    if let Some(t) = stderr_task {
        let _ = t.await;
    }
    if let Some(reason) = watchdog_err {
        return Err(reason);
    }
    if stopped_to_save {
        if let Ok(meta) = std::fs::metadata(output_path) {
            if meta.len() > 0 {
                return Ok(());
            }
        }
    }
    if !status.success() {
        let err_msg = stderr_tail.lock().await.last().cloned();
        return Err(err_msg.unwrap_or_else(|| format!("ffmpeg exited with status {:?}", status.code())));
    }
    Ok(())
}

async fn run_http_download<F: Fn()>(
    svc: &MediaService,
    job_id: &str,
    url: &str,
    headers: &HashMap<String, String>,
    output_path: &str,
    mut cancel_rx: watch::Receiver<JobSignal>,
    on_update: &F,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let mut req = client.get(url);
    for (k, v) in headers {
        if matches!(
            k.to_ascii_lowercase().as_str(),
            "cookie" | "referer" | "origin" | "user-agent" | "authorization"
        ) {
            req = req.header(k.as_str(), v.as_str());
        }
    }
    let mut resp = req.send().await.map_err(|e| format!("Request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let total = resp.content_length();
    {
        let mut jobs = svc.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = jobs.iter_mut().find(|j| j.id == job_id) {
            if total.is_some() {
                j.total_bytes = total;
            }
        }
    }

    let mut file = tokio::fs::File::create(output_path)
        .await
        .map_err(|e| format!("Create file failed: {e}"))?;
    let started = std::time::Instant::now();
    let mut downloaded = 0u64;
    let mut last_emit = std::time::Instant::now();

    loop {
        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() != JobSignal::Running {
                    drop(file);
                    let _ = tokio::fs::remove_file(output_path).await;
                    return Ok(());
                }
            }
            chunk = resp.chunk() => {
                match chunk.map_err(|e| format!("Stream read error: {e}"))? {
                    Some(bytes) => {
                        file.write_all(&bytes).await.map_err(|e| format!("Write failed: {e}"))?;
                        downloaded += bytes.len() as u64;
                        if last_emit.elapsed().as_millis() >= 250 {
                            last_emit = std::time::Instant::now();
                            let elapsed = started.elapsed().as_secs_f64().max(0.05);
                            let rate = downloaded as f64 / elapsed;
                            // Its own block: `on_update` reads the job list, and doing that
                            // while still holding it froze the download, then the window.
                            {
                                let mut jobs = svc.jobs.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(j) = jobs.iter_mut().find(|j| j.id == job_id) {
                                    j.downloaded_bytes = downloaded;
                                    j.progress_pct = j.total_bytes.filter(|t| *t > 0).map(|t| ((downloaded as f64 / t as f64) * 100.0).min(100.0));
                                    j.speed_text = format_speed(rate);
                                }
                            }
                            on_update();
                        }
                    }
                    None => break,
                }
            }
        }
    }
    file.flush().await.map_err(|e| format!("Flush failed: {e}"))?;
    Ok(())
}

fn format_speed(bytes_per_sec: f64) -> String {
    if bytes_per_sec >= 1_048_576.0 {
        format!("{:.1} MB/s", bytes_per_sec / 1_048_576.0)
    } else {
        format!("{:.0} KB/s", bytes_per_sec / 1024.0)
    }
}

pub fn is_segment_or_noise_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let path_part = lower.split('?').next().unwrap_or(&lower);
    let is_playlist = path_part.ends_with(".m3u8")
        || lower.contains(".m3u8?")
        || path_part.ends_with(".mpd")
        || lower.contains(".mpd?");

    if is_playlist {
        // Only filter LL-HLS blocking segment-reload queries, NOT the master/variant playlist itself
        return lower.contains("_hls_msn=")
            || lower.contains("_hls_part=")
            || lower.contains("msn=")
            || lower.contains("part=");
    }

    if path_part.ends_with(".ts")
        || path_part.ends_with(".m4s")
        || path_part.ends_with(".cmfv")
        || path_part.ends_with(".cmfa")
        || path_part.ends_with(".vtt")
        || path_part.ends_with(".srt")
        || path_part.ends_with(".key")
        || path_part.ends_with(".aac")
        || path_part.ends_with("init.mp4")
    {
        return true;
    }
    if lower.contains("googlevideo.com/videoplayback") {
        return true;
    }
    if lower.contains("canautoplay") || lower.contains("/sfx/") || lower.contains("/sounds/") {
        return true;
    }
    if path_part.ends_with(".mp3")
        || path_part.ends_with(".wav")
        || path_part.ends_with(".ogg")
    {
        if lower.contains("static.")
            || path_part.ends_with("/huge.mp3")
            || path_part.ends_with("/large.mp3")
            || path_part.ends_with("/medium.mp3")
            || path_part.ends_with("/small.mp3")
            || lower.contains("tip")
            || lower.contains("beep")
            || lower.contains("chime")
            || lower.contains("notify")
            || lower.contains("alert")
        {
            return true;
        }
    }
    if lower.contains("llhls")
        || lower.contains("_part")
        || lower.contains("part=")
        || lower.contains("msn=")
        || lower.contains("seg_")
        || lower.contains("segment")
        || lower.contains("/frag")
        || lower.contains("chunk_")
        || lower.contains("bytestart=")
        || lower.contains("range=")
        || lower.contains("sq=")
    {
        return true;
    }
    false
}

fn looks_like_master_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let path_part = lower.split('?').next().unwrap_or(&lower);
    let file_name = path_part.rsplit('/').next().unwrap_or(path_part);
    if file_name.contains("chunklist") {
        return false;
    }
    file_name == "playlist.m3u8"
        || file_name == "playlist_sfm4s.m3u8"
        || file_name == "llhls.m3u8"
        || file_name == "master.m3u8"
        || file_name == "manifest.mpd"
        || file_name == "index.m3u8"
        || file_name.starts_with("amlst:")
}

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn format_host_label(url: &str) -> String {
    let Ok(u) = url::Url::parse(url) else {
        return url.chars().take(60).collect();
    };
    let host = u.host_str().unwrap_or("");
    let file = u
        .path_segments()
        .and_then(|segs| segs.last())
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    if file.is_empty() {
        host.to_string()
    } else {
        format!("{host}/{file}")
    }
}

fn normalize_page_url(url: &str) -> String {
    url.split('#').next().unwrap_or(url).trim().to_string()
}

fn normalize_media_url(url: &str) -> String {
    let without_frag = url.split('#').next().unwrap_or(url);
    let Ok(mut u) = url::Url::parse(without_frag) else {
        return without_frag.to_string();
    };
    let filtered: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| {
            !matches!(
                k.as_ref(),
                "_" | "t" | "ts" | "rnd" | "cb" | "msn" | "part" | "skip"
            )
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if filtered.is_empty() {
        u.set_query(None);
    } else {
        u.query_pairs_mut().clear().extend_pairs(filtered);
    }
    u.to_string()
}

fn infer_media_title(page_title: &str, url: &str) -> String {
    let base = page_title.trim();
    if !base.is_empty() && !base.starts_with("http") {
        return base.chars().take(80).collect();
    }
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|segs| segs.last().map(|s| s.to_string()))
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Video Stream".to_string())
}

fn guess_extension<'a>(url: &str, kind: &str) -> &'a str {
    let lower = url.to_ascii_lowercase();
    let path_part = lower.split('?').next().unwrap_or(&lower);
    for ext in ["mkv", "webm", "mov", "m4a", "mp3", "flac", "mp4"] {
        if path_part.ends_with(&format!(".{ext}")) {
            return ext;
        }
    }
    match kind {
        "audio" => "m4a",
        _ => "mp4",
    }
}

fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "download".to_string()
    } else {
        trimmed.chars().take(90).collect()
    }
}

fn unique_output_path(dir: &Path, title: &str, ext: &str) -> PathBuf {
    let stem = sanitize_filename(title);
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    for n in 2..=999 {
        let candidate = dir.join(format!("{stem} ({n}).{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}_{}.{ext}", chrono::Utc::now().timestamp()))
}

/// This path, or "name (2).ext" and so on when the file exists or is being
/// downloaded right now.
pub fn free_output_path(path: &Path, taken: &[String]) -> PathBuf {
    let is_free = |p: &Path| {
        let s = p.to_string_lossy().to_lowercase();
        !p.exists() && !taken.iter().any(|t| t.to_lowercase() == s)
    };
    if is_free(path) {
        return path.to_path_buf();
    }
    let dir = path.parent().unwrap_or(Path::new(""));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Keep double endings together: "data (2).tar.gz".
    let cut = match name.to_ascii_lowercase().rfind(".tar.") {
        Some(i) if i > 0 => i,
        _ => name.rfind('.').filter(|i| *i > 0).unwrap_or(name.len()),
    };
    let (stem, ext) = name.split_at(cut);
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| is_free(p))
        .unwrap_or_else(|| path.to_path_buf())
}

/// The size in "[download]  12.3% of ~  50.00MiB at …", in bytes.
fn parse_ytdlp_total(line: &str) -> Option<u64> {
    let rest = line.strip_prefix("[download]")?;
    let size = rest.split_once("% of")?.1.trim_start_matches([' ', '~']).split_whitespace().next()?;
    let unit_at = size.find(|c: char| c.is_ascii_alphabetic())?;
    let value: f64 = size[..unit_at].parse().ok()?;
    let unit = match &size[unit_at..] {
        "B" => 1.0,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0f64.powi(4),
        _ => return None,
    };
    Some((value * unit) as u64)
}

fn parse_ytdlp_percent(line: &str) -> Option<f64> {
    let rest = line.strip_prefix("[download]")?.trim();
    let pct_idx = rest.find('%')?;
    rest[..pct_idx].trim().parse::<f64>().ok()
}

fn parse_ytdlp_speed(line: &str) -> Option<String> {
    let rest = line.strip_prefix("[download]")?.trim();
    let pct_idx = rest.find('%')?;
    let pct_str = rest[..pct_idx].trim();
    let after = rest.get(pct_idx + 1..)?;
    if let Some(at_idx) = after.find(" at ") {
        let speed_part = after[at_idx + 4..].split_whitespace().next().unwrap_or("");
        if !speed_part.is_empty() && !speed_part.starts_with("Unknown") {
            return Some(format!("{pct_str}% · {speed_part}"));
        }
    }
    Some(format!("{pct_str}%"))
}

fn parse_ytdlp_output_path(line: &str) -> Option<String> {
    if let Some(dest) = line
        .strip_prefix("[Merger] Merging formats into \"")
        .or_else(|| line.strip_prefix("[ExtractAudio] Destination: "))
        .or_else(|| line.strip_prefix("[download] Destination: "))
    {
        return Some(dest.trim_end_matches('"').trim().to_string());
    }
    if let Some(rest) = line.strip_prefix("[download] ") {
        if let Some(path) = rest.strip_suffix(" has already been downloaded") {
            return Some(path.trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_picked_by_hand_is_listed_beside_a_master_playlist() {
        let svc = MediaService::new();
        let cand = |url: &str, kind: &str, body: Option<&str>, by_hand: bool| MediaCandidate {
            tab_id: "t1".into(),
            url: url.into(),
            page_title: "Stream".into(),
            media_kind: kind.into(),
            content_type: String::new(),
            size_bytes: None,
            headers: HashMap::new(),
            manifest_body: body.map(str::to_string),
            by_hand,
        };
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=700000,RESOLUTION=640x360\nlow.m3u8\n";
        svc.record_candidate(cand("https://cdn.example.com/master.m3u8", "hls", Some(master), false));
        let preview = "https://cdn.example.com/preview.mp4";
        assert!(svc.record_candidate(cand(preview, "video", None, false)).is_none());
        assert!(svc.record_candidate(cand(preview, "video", None, true)).is_some());
        assert!(svc.knows_url("t1", preview));
    }

    #[test]
    fn finished_playlists_have_a_length() {
        let url = "https://cdn.example.com/v.m3u8";
        let body = "#EXTM3U\n#EXTINF:6.0,\na.ts\n#EXTINF:4.5,\nb.ts\n#EXT-X-ENDLIST\n";
        assert_eq!(parse_hls_body_into_probe(url, body).duration_secs, Some(10.5));
        let live = "#EXTM3U\n#EXTINF:6.0,\na.ts\n";
        assert_eq!(parse_hls_body_into_probe(url, live).duration_secs, None);
    }

    #[test]
    fn free_names_skip_files_on_disk_and_running_downloads() {
        let dir = std::env::temp_dir().join(format!("vesper-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.zip"), b"x").unwrap();
        let name = |n: &str, taken: &[String]| {
            free_output_path(&dir.join(n), taken).file_name().unwrap().to_string_lossy().into_owned()
        };
        assert_eq!(name("new.zip", &[]), "new.zip");
        assert_eq!(name("a.zip", &[]), "a (2).zip");
        let busy = vec![dir.join("A (2).zip").to_string_lossy().into_owned(), dir.join("b.tar.gz").to_string_lossy().into_owned()];
        assert_eq!(name("a.zip", &busy), "a (3).zip");
        assert_eq!(name("b.tar.gz", &busy), "b (2).tar.gz");
        std::fs::write(dir.join("LICENSE"), b"x").unwrap();
        assert_eq!(name("LICENSE", &[]), "LICENSE (2)");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_the_size_from_ytdlp_progress() {
        assert_eq!(parse_ytdlp_total("[download]  12.3% of   10.00MiB at    1.20MiB/s ETA 00:07"), Some(10 * 1024 * 1024));
        assert_eq!(parse_ytdlp_total("[download]   1.0% of ~  2.00GiB at  Unknown B/s ETA Unknown (frag 1/90)"), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_ytdlp_total("[download] Destination: x.mp4"), None);
    }

    #[test]
    fn filters_hls_segments_and_adaptive_chunks() {
        assert!(is_segment_or_noise_url("https://edge23-ams.live.mmcdn.com/v1/hls/seg_123.ts"));
        assert!(is_segment_or_noise_url("https://edge23-ams.live.mmcdn.com/v1/llhls_chunk.mp4?msn=45&part=2"));
        assert!(is_segment_or_noise_url("https://edge23-ams.live.mmcdn.com/live-hls/llhls/chunklist.m3u8?_hls_msn=12&_hls_part=2"));
        assert!(is_segment_or_noise_url("https://rr3---sn.googlevideo.com/videoplayback?itag=248&range=0-1000"));
        assert!(is_segment_or_noise_url("https://web2.static.mmcdn.com/canAutoplayInline.mp4"));
        assert!(is_segment_or_noise_url("https://web2.static.mmcdn.com/huge.mp3"));
        assert!(!is_segment_or_noise_url("https://edge23-ams.live.mmcdn.com/live-hls/amlst:room/playlist.m3u8"));
        assert!(!is_segment_or_noise_url("https://edge23-ams.live.mmcdn.com/live-hls/llhls/amlst:room/playlist_sfm4s.m3u8"));
        assert!(!is_segment_or_noise_url("https://cdn.example.com/videos/clip.mp4"));
    }

    #[test]
    fn collapses_duplicate_child_streams_once_master_present() {
        let svc = MediaService::new();
        let master = svc
            .record_candidate(MediaCandidate {
                tab_id: "t1".into(),
                url: "https://edge23.live.example.com/hls/room/playlist.m3u8".into(),
                page_title: "Live Room".into(),
                media_kind: "hls".into(),
                content_type: "application/vnd.apple.mpegurl".into(),
                size_bytes: None,
                headers: HashMap::new(),
                manifest_body: None,
                by_hand: false,
            })
            .expect("master added");

        svc.set_hls_probe(
            &master.id,
            HlsProbeResult {
                variants: vec![MediaVariant {
                    label: "1080p · 4.0 Mbps".into(),
                    url: "https://edge23.live.example.com/hls/room/1080p/chunklist.m3u8".into(),
                    width: Some(1920),
                    height: Some(1080),
                    bandwidth: Some(4_000_000),
                    audio_url: None,
                }],
                is_master: true,
                is_live: false,
                duration_secs: None,
            },
        );

        let dup = svc.record_candidate(MediaCandidate {
            tab_id: "t1".into(),
            url: "https://edge23.live.example.com/hls/room/1080p/chunklist.m3u8?t=99".into(),
            page_title: "Live Room".into(),
            media_kind: "hls".into(),
            content_type: "application/vnd.apple.mpegurl".into(),
            size_bytes: None,
            headers: HashMap::new(),
            manifest_body: None,
            by_hand: false,
        });
        assert!(dup.is_none());
        assert_eq!(svc.list_for_tab("t1").len(), 1);
    }

    #[test]
    fn parses_llhls_master_pairs_audio_and_collapses_chunklists() {
        let m3u8 = r#"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aac",NAME="Audio",DEFAULT=YES,AUTOSELECT=YES,URI="chunklist_5_audio.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=4800000,RESOLUTION=1920x1080,FRAME-RATE=60.000,CODECS="avc1.64002a,mp4a.40.2",AUDIO="aac"
chunklist_0_video.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2400000,RESOLUTION=1280x720,CODECS="avc1.4d401f,mp4a.40.2",AUDIO="aac"
chunklist_1_video.m3u8
"#;
        let svc = MediaService::new();
        let added = svc
            .record_candidate(MediaCandidate {
                tab_id: "t1".into(),
                url: "https://edge18-ams.live.mmcdn.com/live-hls/llhls/amlst:room/llhls.m3u8".into(),
                page_title: "Cam Room".into(),
                media_kind: "hls".into(),
                content_type: "application/vnd.apple.mpegurl".into(),
                size_bytes: None,
                headers: HashMap::new(),
                manifest_body: Some(m3u8.into()),
                by_hand: false,
            })
            .expect("master added");

        assert!(added.is_master);
        assert!(added.is_live);
        assert_eq!(added.variants.len(), 2);
        assert_eq!(
            added.variants[0].audio_url.as_deref(),
            Some("https://edge18-ams.live.mmcdn.com/live-hls/llhls/amlst:room/chunklist_5_audio.m3u8")
        );
        assert!(added.variants[0].label.starts_with("1080p60"));
        assert!(added.resolution_hint.as_deref() != Some("LIVE"));

        for child in [
            "https://edge18-ams.live.mmcdn.com/live-hls/llhls/amlst:room/chunklist_0_video.m3u8",
            "https://edge18-ams.live.mmcdn.com/live-hls/llhls/amlst:room/chunklist_5_audio.m3u8",
            "https://edge18-ams.live.mmcdn.com/live-hls/llhls/amlst:room/chunklist_6_audio.m3u8",
        ] {
            assert!(svc
                .record_candidate(MediaCandidate {
                    tab_id: "t1".into(),
                    url: child.into(),
                    page_title: "Cam Room".into(),
                    media_kind: "hls".into(),
                    content_type: "application/vnd.apple.mpegurl".into(),
                    size_bytes: None,
                    headers: HashMap::new(),
                    manifest_body: None,
                    by_hand: false,
                })
                .is_none());
        }
        assert_eq!(svc.list_for_tab("t1").len(), 1);
    }

    #[test]
    fn parses_hls_master_playlist_variants_and_sorts() {
        let m3u8 = r#"#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=1200000,RESOLUTION=854x480
low/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=5200000,RESOLUTION=1920x1080
https://cdn.example.com/high/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2600000,RESOLUTION=1280x720
mid/index.m3u8
"#;
        let variants = parse_hls_master_playlist("https://video.example.com/stream/master.m3u8", m3u8);
        assert_eq!(variants.len(), 3);
        assert_eq!(variants[0].height, Some(1080));
        assert_eq!(variants[0].url, "https://cdn.example.com/high/index.m3u8");
        assert_eq!(variants[1].height, Some(720));
        assert_eq!(variants[1].url, "https://video.example.com/stream/mid/index.m3u8");
        assert_eq!(variants[2].height, Some(480));
        assert_eq!(variants[2].url, "https://video.example.com/stream/low/index.m3u8");
    }
}

#[cfg(test)]
mod live_resume_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::AsyncReadExt;

    /// Serves a fake live HLS stream from pre-made 1 s `.ts` segments (dir in `HLS_SEG_DIR`):
    /// a sliding 4-segment window, and 404 for everything while `online` is false.
    async fn fake_live_server(seg_dir: PathBuf, online: Arc<AtomicBool>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let t0 = std::time::Instant::now();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { continue };
                let seg_dir = seg_dir.clone();
                let online = Arc::clone(&online);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let (code, ctype, body): (u16, &str, Vec<u8>) = if !online.load(Ordering::SeqCst) {
                        (404, "text/plain", b"offline".to_vec())
                    } else if path.starts_with("/live.m3u8") {
                        let seq = t0.elapsed().as_secs() % 100;
                        let mut pl = format!("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{seq}\n");
                        for i in seq..seq + 4 {
                            pl.push_str(&format!("#EXTINF:1.0,\ns{i:03}.ts\n"));
                        }
                        (200, "application/vnd.apple.mpegurl", pl.into_bytes())
                    } else {
                        let name = path.trim_start_matches('/');
                        match std::fs::read(seg_dir.join(name)) {
                            Ok(b) => (200, "video/mp2t", b),
                            Err(_) => (404, "text/plain", b"nope".to_vec()),
                        }
                    };
                    let head = format!(
                        "HTTP/1.1 {code} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });
        base
    }

    /// The stream goes offline mid-recording and comes back: the first stretch must be saved and
    /// a second part recorded after the comeback. Slow (~1-2 min) and needs ffmpeg + segments:
    /// `HLS_SEG_DIR=... FFMPEG=... cargo test --lib live_recording_survives_drop -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn live_recording_survives_drop() {
        let seg_dir = PathBuf::from(std::env::var("HLS_SEG_DIR").expect("HLS_SEG_DIR"));
        let ffmpeg = PathBuf::from(std::env::var("FFMPEG").unwrap_or_else(|_| "ffmpeg".into()));
        let online = Arc::new(AtomicBool::new(true));
        let base = fake_live_server(seg_dir, Arc::clone(&online)).await;
        let playlist = format!("{base}/live.m3u8");

        let out_dir = std::env::temp_dir().join("vesper-resume-test");
        let _ = std::fs::remove_dir_all(&out_dir);
        std::fs::create_dir_all(&out_dir).unwrap();
        let first = out_dir.join("rec.mkv").to_string_lossy().to_string();

        let svc = Arc::new(MediaService::new());
        svc.jobs.lock().unwrap().push(DownloadJob {
            id: "job1".into(),
            tab_id: Some("tab1".into()),
            title: "t".into(),
            url: playlist.clone(),
            output_path: first.clone(),
            status: "downloading".into(),
            progress_pct: None,
            downloaded_bytes: 0,
            total_bytes: None,
            speed_text: String::new(),
            error: None,
            is_live: true,
            started_at_ms: 0,
            parts: Vec::new(),
            is_file: false,
            can_resume: false,
        });
        let relay = crate::stream_relay::MediaRelay::start();
        let (cancel_tx, cancel_rx) = watch::channel(JobSignal::Running);

        // Script: record 10 s, drop for 20 s, back for 25 s, then the user presses Stop & Save.
        let svc_s = Arc::clone(&svc);
        let online_s = Arc::clone(&online);
        let script = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            online_s.store(false, Ordering::SeqCst);
            println!("[test] stream OFFLINE");
            tokio::time::sleep(std::time::Duration::from_secs(20)).await;
            let st = svc_s.list_jobs()[0].clone();
            println!("[test] while offline: status={} text={}", st.status, st.speed_text);
            online_s.store(true, Ordering::SeqCst);
            println!("[test] stream back ONLINE");
            // wait until a second part is recording, then let it run a bit
            for _ in 0..60 {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let j = svc_s.list_jobs()[0].clone();
                if j.status == "downloading" && j.parts.len() == 1 && j.speed_text.starts_with("Recording") {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(8)).await;
            println!("[test] Stop & Save");
            let _ = cancel_tx.send(JobSignal::StopAndSave);
            cancel_tx
        });

        let res = run_live_recording(
            &svc,
            "job1",
            LiveSource {
                url: playlist.clone(),
                audio_url: None,
                headers: HashMap::new(),
                page_playlist_url: playlist.clone(),
                preferred_height: None,
            },
            &first,
            &ffmpeg,
            &out_dir,
            relay,
            cancel_rx,
            &|| {},
        )
        .await;
        let _tx = script.await.unwrap();
        let job = svc.list_jobs()[0].clone();
        println!("[test] result={res:?} parts={:?} bytes={}", job.parts, job.downloaded_bytes);
        for p in &job.parts {
            println!("[test]   {} = {} bytes", p, file_len(p));
        }
        assert!(res.is_ok());
        assert_eq!(job.parts.len(), 2, "expected the recording to resume into a second part");
        assert!(job.parts.iter().all(|p| file_len(p) > 10_000));
    }
}
