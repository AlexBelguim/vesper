//! Updates for the public edition, from the releases of its GitHub repository.
//!
//! Each release carries `latest.json` (tools/make-latest-json.mjs) and the signed installer; the
//! address and the public key are in tauri.conf.json. The author's own edition never updates this
//! way: the public installer would put the public program over it.

use std::sync::Mutex;

use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_updater::{Update, UpdaterExt};

static FOUND: Mutex<Option<Update>> = Mutex::new(None);

/// The version on offer, or nothing when this one is the newest.
#[tauri::command]
pub async fn update_check(app: AppHandle) -> Result<Option<String>, String> {
    if !crate::config::PUBLIC {
        return Ok(None);
    }
    let update = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
    let version = update.as_ref().map(|u| u.version.clone());
    *FOUND.lock().unwrap_or_else(|e| e.into_inner()) = update;
    Ok(version)
}

#[derive(serde::Serialize)]
pub struct UpdateInfo {
    version: String,
    current: String,
    notes: String,
}

/// What the "What's new" window shows.
#[tauri::command]
pub fn update_info() -> Option<UpdateInfo> {
    FOUND.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|u| UpdateInfo {
        version: u.version.clone(),
        current: u.current_version.clone(),
        notes: u.body.clone().unwrap_or_default(),
    })
}

/// Open the "What's new" window. `async`: making a window from a blocking command freezes it.
#[tauri::command]
pub async fn update_show(app: AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("update") {
        return w.set_focus().map_err(|e| e.to_string());
    }
    let builder = WebviewWindowBuilder::new(&app, "update", WebviewUrl::App("update.html".into()))
        .title("Vesper update")
        .inner_size(460.0, 440.0)
        .maximizable(false)
        .minimizable(false);
    // Every Vesper view shares one WebView2 environment, made with extensions on.
    #[cfg(target_os = "windows")]
    let builder = builder.browser_extensions_enabled(true);
    // Over Vesper, whichever screen it is on.
    let builder = match app.get_window("main").and_then(|m| Some((m.outer_position().ok()?, m.outer_size().ok()?, m.scale_factor().ok()?))) {
        Some((at, size, scale)) => builder.position(
            f64::from(at.x) / scale + (f64::from(size.width) / scale - 460.0) / 2.0,
            f64::from(at.y) / scale + (f64::from(size.height) / scale - 440.0) / 2.0,
        ),
        None => builder.center(),
    };
    builder.build().map(|_| ()).map_err(|e| e.to_string())
}

/// Download the version `update_check` found, then close Vesper and run its installer, which
/// starts Vesper again.
#[tauri::command]
pub async fn update_install(app: AppHandle) -> Result<(), String> {
    let update = FOUND.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(update) = update else {
        return Err("No update to install".into());
    };
    refuse_while_busy(&app)?;

    let (app_p, mut got, mut shown) = (app.clone(), 0u64, u64::MAX);
    let bytes = update
        .download(
            move |chunk, total| {
                got += chunk as u64;
                let percent = total.filter(|t| *t > 0).map(|t| got * 100 / t).unwrap_or(0);
                if percent != shown {
                    shown = percent;
                    let _ = app_p.emit("update:progress", percent);
                }
            },
            || {},
        )
        .await
        .map_err(|e| e.to_string())?;

    // A download or recording may have started meanwhile.
    refuse_while_busy(&app)?;
    // The installer ends this process: save what closing the window would save.
    crate::persist_session_now(&app);
    let state = app.state::<crate::AppState>();
    state.hdr.restore();
    state.bitwarden.lock();
    let done = crate::destroy_mpv_in_background(&app);
    let _ = tokio::task::spawn_blocking(move || done.recv_timeout(std::time::Duration::from_secs(2))).await;
    update.install(bytes).map_err(|e| e.to_string())
}

fn refuse_while_busy(app: &AppHandle) -> Result<(), String> {
    let busy = app
        .state::<crate::AppState>()
        .media
        .list_jobs()
        .iter()
        .any(|j| matches!(j.status.as_str(), "downloading" | "waiting" | "muxing"));
    if busy {
        return Err("Finish or stop your downloads first".into());
    }
    Ok(())
}
