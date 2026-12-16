//! Ordinary file downloads (a zip, a PDF, an installer linked on a page).
//!
//! The web engine does the transfer, with the page's own cookies and login. This
//! takes over its popup: every download becomes a job in the Downloads list, is
//! saved in the folder from Settings, and can be paused, resumed and cancelled.
//!
//! The engine's download objects belong to the main thread, so they live in a
//! thread-local there and every command is sent to that thread.

/// "3.2 MB/s" / "45 KB/s"
pub fn speed_label(bytes_per_sec: f64) -> String {
    if bytes_per_sec >= 1024.0 * 1024.0 {
        format!("{:.1} MB/s", bytes_per_sec / (1024.0 * 1024.0))
    } else {
        format!("{:.0} KB/s", bytes_per_sec / 1024.0)
    }
}

/// "12 s left" / "4 min left" / "1 h 20 min left"
pub fn time_left_label(secs: f64) -> String {
    let s = secs.ceil().max(1.0) as u64;
    if s < 60 {
        format!("{s} s left")
    } else if s < 3600 {
        format!("{} min left", s.div_ceil(60))
    } else {
        format!("{} h {} min left", s / 3600, (s % 3600) / 60)
    }
}

/// Files that can't do anything by themselves. Everything else (programs,
/// scripts, unknown types) goes past the engine's security warning.
pub fn is_plain_type(name: &str) -> bool {
    const PLAIN: &[&str] = &[
        "zip", "7z", "rar", "gz", "xz", "bz2", "zst", "tar", "tgz", "pdf", "epub", "mobi", "cbz", "cbr", "txt", "md",
        "csv", "json", "xml", "log", "srt", "vtt", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp",
        "rtf", "jpg", "jpeg", "png", "gif", "webp", "avif", "bmp", "svg", "ico", "tif", "tiff", "psd", "heic", "mp3",
        "m4a", "flac", "wav", "ogg", "opus", "aac", "mp4", "mkv", "webm", "mov", "avi", "m4v", "ts", "stl", "3mf",
        "obj", "step", "stp", "gcode", "ttf", "otf", "woff", "woff2", "ics", "torrent", "bin", "safetensors", "gguf",
    ];
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| PLAIN.contains(&ext.to_ascii_lowercase().as_str()))
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{is_plain_type, speed_label, time_left_label};
    use crate::media::{free_output_path, DownloadJob};
    use crate::AppState;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use tauri::{AppHandle, Manager};
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    use webview2_com::{
        take_pwstr, BytesReceivedChangedEventHandler, DownloadStartingEventHandler,
        IsDefaultDownloadDialogOpenChangedEventHandler, StateChangedEventHandler,
    };
    use windows_core::{Interface, BOOL, HSTRING, PWSTR};

    const EMIT_EVERY: Duration = Duration::from_millis(300);

    struct Active {
        op: ICoreWebView2DownloadOperation,
        /// Counts up when the engine swaps the download object (see `starting`).
        /// The page view it came from: only that one can show the engine's warning.
        page: ICoreWebView2,
        /// The engine's popup knows about this one (see `is_plain_type`).
        in_popup: bool,
        gen: u32,
        /// Download objects this one took over from.
        before: Vec<ICoreWebView2DownloadOperation>,
        /// Start of the current speed measurement, and the bytes there were then.
        since: Instant,
        bytes_then: i64,
        speed: f64,
        last_emit: Instant,
    }

    /// Why the engine's own popup is about to open.
    #[derive(Clone, Copy)]
    enum Popup {
        /// The user asked for it (Ctrl+J).
        Unexpected,
        /// It announces a download that may need a warning: not yet.
        Announced,
        /// Vesper opens it, for its Keep/Delete question.
        Warning,
    }

    thread_local! {
        static POPUP: Cell<Popup> = const { Cell::new(Popup::Unexpected) };
        static OPS: RefCell<HashMap<String, Active>> = RefCell::new(HashMap::new());
    }


    /// The text behind an engine getter that hands out a string.
    unsafe fn text(get: impl FnOnce(*mut PWSTR) -> windows_core::Result<()>) -> String {
        let mut p = PWSTR::null();
        if get(&mut p).is_ok() && !p.is_null() {
            take_pwstr(p)
        } else {
            String::new()
        }
    }

    fn wanted_dir(app: &AppHandle) -> Option<PathBuf> {
        let state = app.state::<AppState>();
        let dir = PathBuf::from(&state.config.lock().unwrap_or_else(|e| e.into_inner()).download_dir);
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir)
    }

    unsafe fn profile_of(core: &ICoreWebView2) -> Option<ICoreWebView2Profile> {
        core.cast::<ICoreWebView2_13>().ok()?.Profile().ok()
    }

    fn same_dir(a: &Path, b: &Path) -> bool {
        let norm = |p: &Path| {
            p.to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase()
        };
        norm(a) == norm(b)
    }

    /// Take over the downloads of one page view.
    pub fn attach(app: &AppHandle, tab_id: &str, webview: &tauri::Webview) {
        let app = app.clone();
        let tab_id = tab_id.to_string();
        let _ = webview.with_webview(move |wv| unsafe {
            let Ok(core) = wv.controller().CoreWebView2() else {
                return;
            };
            if let (Some(dir), Some(profile)) = (wanted_dir(&app), profile_of(&core)) {
                let _ = profile.SetDefaultDownloadFolderPath(&HSTRING::from(dir.as_os_str()));
            }
            if let Ok(core4) = core.cast::<ICoreWebView2_4>() {
                let app_dl = app.clone();
                let handler = DownloadStartingEventHandler::create(Box::new(
                    move |sender: Option<ICoreWebView2>, args: Option<ICoreWebView2DownloadStartingEventArgs>| {
                        if let (Some(core), Some(args)) = (sender, args) {
                            starting(&app_dl, &tab_id, &core, &args)?;
                        }
                        Ok(())
                    },
                ));
                let mut token: i64 = 0;
                let _ = core4.add_DownloadStarting(&handler, &mut token);
            }
            // Ctrl+J opens the engine's own popup: show Vesper's list instead.
            if let Ok(core9) = core.cast::<ICoreWebView2_9>() {
                let handler = IsDefaultDownloadDialogOpenChangedEventHandler::create(Box::new(
                    move |sender: Option<ICoreWebView2>, _| {
                        let Some(core9) = sender.and_then(|c| c.cast::<ICoreWebView2_9>().ok()) else {
                            return Ok(());
                        };
                        let mut open = BOOL(0);
                        if core9.IsDefaultDownloadDialogOpen(&mut open).is_ok() && open.as_bool() {
                            match POPUP.with(|p| p.replace(Popup::Unexpected)) {
                                Popup::Warning => {}
                                Popup::Announced => {
                                    let _ = core9.CloseDefaultDownloadDialog();
                                }
                                Popup::Unexpected => {
                                    let _ = core9.CloseDefaultDownloadDialog();
                                    crate::show_downloads_panel(&app);
                                }
                            }
                        }
                        Ok(())
                    },
                ));
                let mut token: i64 = 0;
                let _ = core9.add_IsDefaultDownloadDialogOpenChanged(&handler, &mut token);
            }
        });
    }

    unsafe fn starting(
        app: &AppHandle,
        tab_id: &str,
        core: &ICoreWebView2,
        args: &ICoreWebView2DownloadStartingEventArgs,
    ) -> windows_core::Result<()> {
        let op = args.DownloadOperation()?;
        let state = app.state::<AppState>();
        let url = text(|p| op.Uri(p));

        // After a lost connection the engine tries again by itself, and that
        // comes in here as a new download that already has the first part. The
        // old object stays silent from then on: go on with the same job.
        let mut got: i64 = 0;
        let _ = op.BytesReceived(&mut got);
        let earlier = state.media.list_jobs().into_iter().find(|j| {
            j.is_file
                && j.url == url
                && j.tab_id.as_deref() == Some(tab_id)
                && (j.status == "downloading" || (j.status == "failed" && j.can_resume))
                && j.downloaded_bytes > 0
                && got as u64 >= j.downloaded_bytes
        });
        if let Some(job) = earlier {
            args.SetResultFilePath(&HSTRING::from(job.output_path.as_str()))?;
            let plain = is_plain_type(&job.title);
            if !plain {
                POPUP.with(|p| p.set(Popup::Announced));
            }
            args.SetHandled(plain)?;
            listen(app, &job.id, tab_id, core, !plain, &op)?;
            state_changed(app, &job.id, tab_id, &op);
            return Ok(());
        }

        // The engine proposes "<its folder>\<name>", already numbered when that
        // file exists. Anything outside its folder was picked by the user in a
        // Save As window and is left alone.
        let proposed = PathBuf::from(text(|p| args.ResultFilePath(p)));
        let name = proposed
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".to_string());
        let mut target = proposed.clone();
        let profile = profile_of(core);
        let engine_dir = profile
            .as_ref()
            .map(|p| PathBuf::from(text(|s| p.DefaultDownloadFolderPath(s))));
        let from_engine = match (&engine_dir, proposed.parent()) {
            (Some(e), Some(p)) => same_dir(e, p),
            _ => true,
        };
        if from_engine {
            if let Some(dir) = wanted_dir(app) {
                target = free_output_path(&dir.join(&name), &state.media.active_output_paths());
                if let (Some(p), false) = (&profile, engine_dir.as_deref().is_some_and(|e| same_dir(e, &dir))) {
                    let _ = p.SetDefaultDownloadFolderPath(&HSTRING::from(dir.as_os_str()));
                }
            }
        }
        if target != proposed {
            args.SetResultFilePath(&HSTRING::from(target.as_os_str()))?;
        }
        // Only the engine can let a program through its security check, and it
        // only asks about downloads its own popup knows.
        let plain = is_plain_type(&target.to_string_lossy());
        if !plain {
            POPUP.with(|p| p.set(Popup::Announced));
        }
        args.SetHandled(plain)?;

        let mut total: i64 = -1;
        let _ = op.TotalBytesToReceive(&mut total);
        let total_bytes = u64::try_from(total).ok().filter(|t| *t > 0);
        let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        state.media.add_job(DownloadJob {
            id: id.clone(),
            tab_id: Some(tab_id.to_string()),
            title: target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(name),
            url,
            output_path: target.to_string_lossy().into_owned(),
            status: "downloading".to_string(),
            progress_pct: total_bytes.map(|_| 0.0),
            downloaded_bytes: 0,
            total_bytes,
            speed_text: "Starting…".to_string(),
            error: None,
            is_live: false,
            started_at_ms: chrono::Utc::now().timestamp_millis(),
            parts: Vec::new(),
            is_file: true,
            can_resume: false,
        });

        listen(app, &id, tab_id, core, !plain, &op)?;
        // A small file can be in before anyone was listening.
        state_changed(app, &id, tab_id, &op);
        crate::emit_downloads(app);

        let page = text(|p| core.Source(p));
        let mut back = BOOL(0);
        let _ = core.CanGoBack(&mut back);
        crate::after_download_started(app, tab_id, &page, back.as_bool(), !plain);
        Ok(())
    }

    fn is_current(id: &str, gen: u32) -> bool {
        OPS.with(|ops| ops.borrow().get(id).is_some_and(|a| a.gen == gen))
    }

    /// Follow this download object for this job from now on.
    unsafe fn listen(
        app: &AppHandle,
        id: &str,
        tab_id: &str,
        page: &ICoreWebView2,
        in_popup: bool,
        op: &ICoreWebView2DownloadOperation,
    ) -> windows_core::Result<()> {
        let gen = OPS.with(|ops| ops.borrow().get(id).map_or(0, |a| a.gen + 1));
        let mut got: i64 = 0;
        let _ = op.BytesReceived(&mut got);
        let (app_b, id_b) = (app.clone(), id.to_string());
        let on_bytes = BytesReceivedChangedEventHandler::create(Box::new(
            move |op: Option<ICoreWebView2DownloadOperation>, _| {
                if let Some(op) = op.filter(|_| is_current(&id_b, gen)) {
                    progress(&app_b, &id_b, &op);
                }
                Ok(())
            },
        ));
        let (app_s, id_s, tab_s) = (app.clone(), id.to_string(), tab_id.to_string());
        let on_state = StateChangedEventHandler::create(Box::new(
            move |op: Option<ICoreWebView2DownloadOperation>, _| {
                if let Some(op) = op.filter(|_| is_current(&id_s, gen)) {
                    state_changed(&app_s, &id_s, &tab_s, &op);
                }
                Ok(())
            },
        ));
        let mut token: i64 = 0;
        op.add_BytesReceivedChanged(&on_bytes, &mut token)?;
        op.add_StateChanged(&on_state, &mut token)?;
        OPS.with(|ops| {
            let mut ops = ops.borrow_mut();
            let before = ops
                .remove(id)
                .map(|a| a.before.into_iter().chain(Some(a.op)).collect())
                .unwrap_or_default();
            ops.insert(
                id.to_string(),
                Active {
                    op: op.clone(),
                    page: page.clone(),
                    in_popup,
                    gen,
                    before,
                    since: Instant::now(),
                    bytes_then: got,
                    speed: 0.0,
                    last_emit: Instant::now(),
                },
            )
        });
        Ok(())
    }

    fn progress(app: &AppHandle, id: &str, op: &ICoreWebView2DownloadOperation) {
        let (mut got, mut total) = (0i64, -1i64);
        unsafe {
            let _ = op.BytesReceived(&mut got);
            let _ = op.TotalBytesToReceive(&mut total);
        }
        let Some((speed, due)) = OPS.with(|ops| {
            let mut ops = ops.borrow_mut();
            let a = ops.get_mut(id)?;
            let secs = a.since.elapsed().as_secs_f64();
            if secs >= 1.0 {
                let now = (got - a.bytes_then).max(0) as f64 / secs;
                a.speed = if a.speed > 0.0 { a.speed * 0.6 + now * 0.4 } else { now };
                a.since = Instant::now();
                a.bytes_then = got;
            }
            let due = a.last_emit.elapsed() >= EMIT_EVERY;
            if due {
                a.last_emit = Instant::now();
            }
            Some((a.speed, due))
        }) else {
            return;
        };
        app.state::<AppState>().media.update_job(id, |j| {
            if j.status != "downloading" {
                return;
            }
            j.downloaded_bytes = got.max(0) as u64;
            if total > 0 {
                j.total_bytes = Some(total as u64);
                j.progress_pct = Some((got as f64 / total as f64 * 100.0).clamp(0.0, 100.0));
            }
            if speed > 0.0 {
                j.speed_text = speed_label(speed);
                if total > got {
                    j.speed_text += &format!(" · {}", time_left_label((total - got) as f64 / speed));
                }
            }
        });
        if due {
            crate::emit_downloads(app);
        }
        if total > 0 && got >= total {
            ask_if_held(app, id);
        }
    }

    /// Everything is in, yet it isn't done: either Windows is still checking
    /// the file, or the engine wants a "Keep" first (an unknown program). Only
    /// its own popup can give that answer, so bring that up.
    fn ask_if_held(app: &AppHandle, id: &str) {
        let (app_c, id) = (app.clone(), id.to_string());
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(2000)).await;
            let app = app_c.clone();
            let _ = app_c.run_on_main_thread(move || {
                let held = OPS.with(|ops| {
                    let ops = ops.borrow();
                    let a = ops.get(&id)?;
                    let mut st = COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED;
                    unsafe { a.op.State(&mut st).ok()? };
                    (st == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS).then(|| (a.page.clone(), a.in_popup))
                });
                let Some((page, in_popup)) = held else {
                    return;
                };
                let mut first = false;
                let mut tab = None;
                app.state::<AppState>().media.update_job(&id, |j| {
                    if j.status != "downloading" {
                        return;
                    }
                    j.progress_pct = Some(100.0);
                    if let Some(t) = j.total_bytes {
                        j.downloaded_bytes = t;
                    }
                    if in_popup {
                        first = true;
                        tab = j.tab_id.clone();
                        j.status = "confirm".to_string();
                        j.speed_text = "Unknown file. To save it, point at it in the warning and choose ··· → Keep.".to_string();
                    } else {
                        j.speed_text = "Windows is checking the file…".to_string();
                    }
                });
                let tab = tab.unwrap_or_default();
                if first && crate::is_parked(&tab) {
                    // Its tab is closed, so there is nowhere to ask.
                    app.state::<AppState>().media.update_job(&id, |j| {
                        j.status = "failed".to_string();
                        j.speed_text = "Not saved".to_string();
                        j.error = Some("Windows wants your OK for this file. Download it again and keep its tab open.".to_string());
                    });
                    cancel(&app, &id);
                } else if first && crate::tab_is_shown(&app, &tab) {
                    show_warning(&page);
                }
                crate::emit_downloads(&app);
            });
        });
    }

    fn show_warning(page: &ICoreWebView2) {
        let Ok(core9) = page.cast::<ICoreWebView2_9>() else {
            return;
        };
        unsafe {
            let mut open = BOOL(0);
            let _ = core9.IsDefaultDownloadDialogOpen(&mut open);
            if !open.as_bool() {
                POPUP.with(|p| p.set(Popup::Warning));
                let _ = core9.OpenDefaultDownloadDialog();
            }
        }
    }

    /// Bring the engine's Keep/Delete warning up again.
    pub fn show_warning_for(app: &AppHandle, id: &str) {
        let id = id.to_string();
        let _ = app.run_on_main_thread(move || {
            if let Some(page) = OPS.with(|ops| ops.borrow().get(&id).map(|a| a.page.clone())) {
                show_warning(&page);
            }
        });
    }

    fn state_changed(app: &AppHandle, id: &str, tab_id: &str, op: &ICoreWebView2DownloadOperation) {
        let mut st = COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS;
        let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NONE;
        let mut can = BOOL(0);
        let mut got = 0i64;
        unsafe {
            let _ = op.State(&mut st);
            let _ = op.InterruptReason(&mut reason);
            let _ = op.CanResume(&mut can);
            let _ = op.BytesReceived(&mut got);
        }
        let got = got.max(0) as u64;
        let paused = st == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED
            && reason == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED;
        let resumable = st == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED && can.as_bool();
        app.state::<AppState>().media.update_job(id, |j| {
            j.can_resume = false;
            if st == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS {
                if j.status != "downloading" && j.status != "confirm" {
                    j.status = "downloading".to_string();
                    j.speed_text = "Resuming…".to_string();
                }
                j.error = None;
            } else if st == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED {
                let size = std::fs::metadata(&j.output_path).map(|m| m.len()).unwrap_or(got);
                j.status = "completed".to_string();
                j.progress_pct = Some(100.0);
                j.downloaded_bytes = size;
                j.total_bytes = Some(size);
                j.speed_text = "Done".to_string();
                j.error = None;
            } else if paused {
                j.status = "paused".to_string();
                j.downloaded_bytes = got;
                j.speed_text = "Paused".to_string();
                j.can_resume = true;
            } else if j.status == "failed" && j.error.is_some() && reason == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED {
                // Already explained.
            } else if reason == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED || j.status == "cancelled" {
                j.status = "cancelled".to_string();
                j.speed_text = "Cancelled".to_string();
            } else {
                j.status = "failed".to_string();
                j.downloaded_bytes = got;
                j.speed_text = "Stopped".to_string();
                j.error = Some(reason_text(reason).to_string());
                j.can_resume = resumable;
            }
        });
        OPS.with(|ops| {
            let mut ops = ops.borrow_mut();
            if st == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS {
                if let Some(a) = ops.get_mut(id) {
                    a.since = Instant::now();
                    a.bytes_then = got as i64;
                    a.speed = 0.0;
                }
            } else if !paused && !resumable {
                ops.remove(id);
            }
        });
        crate::emit_downloads(app);
        let mut total = -1i64;
        unsafe {
            let _ = op.TotalBytesToReceive(&mut total);
        }
        if st == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS && total > 0 && got as i64 >= total {
            ask_if_held(app, id);
        }
        if st != COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS && !paused {
            crate::after_download_ended(app, tab_id);
        }
    }

    fn reason_text(r: COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON) -> &'static str {
        match r {
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NO_SPACE => "The disk is full.",
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_ACCESS_DENIED => {
                "Vesper may not write in the download folder."
            }
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_NAME_TOO_LONG => "The file name is too long.",
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_TOO_LARGE => "The file is too large for this disk.",
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_MALICIOUS => "Blocked: the file was marked as dangerous.",
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_SECURITY_CHECK_FAILED => {
                "Blocked by the Windows security check."
            }
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_FAILED
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_TIMEOUT
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_DISCONNECTED
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_NETWORK_SERVER_DOWN => "The connection was lost.",
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_UNAUTHORIZED
            | COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_FORBIDDEN => "The site refused the download.",
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_BAD_CONTENT => "The site doesn't have this file.",
            COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_SERVER_CERTIFICATE_PROBLEM => {
                "The site's certificate is not valid."
            }
            _ => "The download was interrupted.",
        }
    }

    /// Run something on a download, on the thread it belongs to.
    fn with_op(app: &AppHandle, id: &str, f: impl FnOnce(&AppHandle, &str, &ICoreWebView2DownloadOperation) + Send + 'static) {
        let (app_c, id) = (app.clone(), id.to_string());
        let _ = app.run_on_main_thread(move || {
            // Taken out of the map first: the call below can fire the state event.
            let op = OPS.with(|ops| ops.borrow().get(&id).map(|a| a.op.clone()));
            if let Some(op) = op {
                f(&app_c, &id, &op);
            }
        });
    }

    pub fn pause(app: &AppHandle, id: &str) {
        with_op(app, id, |_, _, op| unsafe {
            let _ = op.Pause();
        });
    }

    pub fn resume(app: &AppHandle, id: &str) {
        with_op(app, id, |app, id, op| unsafe {
            if op.Resume().is_err() {
                app.state::<AppState>().media.update_job(id, |j| {
                    j.status = "failed".to_string();
                    j.can_resume = false;
                    j.error = Some("Can't be resumed: start it again from the page.".to_string());
                });
                crate::emit_downloads(app);
            }
        });
    }

    /// Stop a download and drop what was already fetched.
    pub fn cancel(app: &AppHandle, id: &str) {
        with_op(app, id, |app, id, op| {
            unsafe {
                let _ = op.Cancel();
            }
            OPS.with(|ops| ops.borrow_mut().remove(id));
            let tab = app
                .state::<AppState>()
                .media
                .list_jobs()
                .into_iter()
                .find(|j| j.id == id)
                .and_then(|j| j.tab_id);
            if let Some(tab) = tab {
                crate::after_download_ended(app, &tab);
            }
        });
    }

    /// The page view is going away: what stopped half-way can't be resumed any more.
    pub fn forget_tab(app: &AppHandle, tab_id: &str) {
        for j in app.state::<AppState>().media.list_jobs() {
            if j.is_file && j.can_resume && j.status == "failed" && j.tab_id.as_deref() == Some(tab_id) {
                app.state::<AppState>().media.update_job(&j.id, |j| j.can_resume = false);
                cancel(app, &j.id);
            }
        }
    }

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut core::ffi::c_void,
            verb: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }

    /// Open a file as a double-click in Explorer would (with Windows' own
    /// warning for programs that came from the internet).
    pub fn open_file(app: &AppHandle, path: &Path) -> Result<(), String> {
        if !path.is_file() {
            return Err("The file is no longer there.".to_string());
        }
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(Some(0)).collect();
        let _ = app.run_on_main_thread(move || unsafe {
            ShellExecuteW(
                core::ptr::null_mut(),
                core::ptr::null(),
                wide.as_ptr(),
                core::ptr::null(),
                core::ptr::null(),
                1,
            );
        });
        Ok(())
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use std::path::Path;
    use tauri::AppHandle;

    pub fn attach(_app: &AppHandle, _tab_id: &str, _webview: &tauri::Webview) {}
    pub fn pause(_app: &AppHandle, _id: &str) {}
    pub fn resume(_app: &AppHandle, _id: &str) {}
    pub fn cancel(_app: &AppHandle, _id: &str) {}
    pub fn show_warning_for(_app: &AppHandle, _id: &str) {}
    pub fn forget_tab(_app: &AppHandle, _tab_id: &str) {}
    pub fn open_file(_app: &AppHandle, _path: &Path) -> Result<(), String> {
        Err("Opening files is only supported on Windows.".into())
    }
}

pub use imp::{attach, cancel, forget_tab, open_file, pause, resume, show_warning_for};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert!(is_plain_type("a b.ZIP") && is_plain_type(r"C:\x.y\song.mp3"));
        assert!(!is_plain_type("setup.exe") && !is_plain_type("noext") && !is_plain_type("a.zip.js"));
        assert_eq!(speed_label(3.2 * 1024.0 * 1024.0), "3.2 MB/s");
        assert_eq!(speed_label(45.0 * 1024.0), "45 KB/s");
        assert_eq!(time_left_label(0.2), "1 s left");
        assert_eq!(time_left_label(61.0), "2 min left");
        assert_eq!(time_left_label(4800.0), "1 h 20 min left");
    }
}
