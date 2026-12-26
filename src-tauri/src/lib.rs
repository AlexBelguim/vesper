use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};
use tauri::window::{Color, WindowBuilder};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, RunEvent,
    WebviewUrl, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_libmpv::MpvExt;

/// Set once the main window starts closing.
static CLOSING: AtomicBool = AtomicBool::new(false);
use tokio::sync::mpsc;

mod adblock_engine;
mod updater;
mod page_video;
mod bitwarden;
mod config;
mod file_downloads;
mod hdr;
mod history;
mod tp_local;
mod media;
#[cfg(feature = "personal")]
mod personal;
mod stream_relay;
mod tabpaladin;
mod tabs;
mod tp_bridge;
mod webview_hooks;

use adblock_engine::{host_in_allowlist, is_trusted_or_local_url, AdblockService, AdblockStats};
use bitwarden::{BitwardenCipherSummary, BitwardenService, BitwardenStatus, TotpCode};
use config::{
    default_apps, load_config, normalize_optional_http_url, save_config,
    switch_destination_if_home_app, BrowserConfig, HomeAppEntry, ServerConfigCompat,
};
use media::{
    install_ytdlp_binary, media_tools_status, probe_hls_playlist, probe_page_with_ytdlp,
    DetectedMedia, DownloadJob, MediaCandidate, MediaService, MediaToolsStatus, PageMediaProbe,
};
use tabpaladin::{random_tp_id, TabPaladinService, TabPaladinSnapshot, TpWorkflowTab};
use tabs::{
    internal_mpv_player_url, internal_newtab_url, now_ms, webview_label, BrowserStateView,
    ClosedTab, MpvLaunchSpec, SplitNode, Tab, TabGroup, TabManager,
};
use tp_bridge::{
    extract_feed_post_key, extract_youtube_video_id, feed_url_for, origin_of, same_origin,
    same_page, url_allowed, youtube_watch_url, TpBridgeState, TpSnapshotTab, TrackedWebTab,
};
use webview_hooks::{
    attach_tab_webview_hooks, set_media_hold, set_webview_transparent, HookServices, LoadedExtensionInfo,
};

const CHROME_HEIGHT: f64 = 76.0;
const DETACHED_CHROME_HEIGHT: f64 = 38.0;
const SIDEBAR_WIDTH: f64 = 368.0;
const RAIL_WIDTH: f64 = 46.0;
const TP_CONTENT_SCRIPTS_JS: &str = include_str!("tp_content_scripts.js");
const LINK_SKIPS_JS: &str = include_str!("link_skips.js");

/// The link-locker script with the switches of the Shield panel filled in.
/// A tab keeps the ones it was opened with.
fn link_skips_js(app: &AppHandle) -> String {
    let (lockers, tabs) = app
        .state::<AppState>()
        .config
        .lock()
        .map(|c| (c.skip_link_lockers, c.rentry_no_new_tabs))
        .unwrap_or((true, true));
    LINK_SKIPS_JS.replacen(
        "{ lockers: true, noNewTabs: true }",
        &format!("{{ lockers: {lockers}, noNewTabs: {tabs} }}"),
        1,
    )
}

/// A sign-in window a page opens ("Continue with Google"): it has to stay a real popup, linked to
/// the page that opened it, which waits for it to report back and close. As a tab, or blocked,
/// the page only says it could not open its popup.
fn is_sign_in_popup(url: &url::Url) -> bool {
    const HOSTS: &[&str] = &[
        "accounts.google.com",
        "appleid.apple.com",
        "login.microsoftonline.com",
        "login.live.com",
        "github.com",
        "www.facebook.com",
        "m.facebook.com",
        "discord.com",
        "x.com",
        "twitter.com",
        "api.twitter.com",
        "accounts.spotify.com",
        "id.twitch.tv",
        "login.yahoo.com",
        "steamcommunity.com",
        "www.linkedin.com",
        "www.tiktok.com",
    ];
    const SIGN_IN_HOSTS: &[&str] = &["firebaseapp.com", "auth0.com", "okta.com", "clerk.accounts.dev"];
    const PATHS: &[&str] = &["/__/auth/handler", "/oauth", "/o/oauth2", "/authorize", "/signin", "/sign-in", "/login", "/sso", "/dialog/oauth", "/openid"];
    let Some(host) = url.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    let path = url.path().to_ascii_lowercase();
    let on_path = PATHS.iter().any(|p| path.starts_with(p) || path.contains(&format!("{p}/")) || path.ends_with(p));
    if SIGN_IN_HOSTS.iter().any(|h| host == *h || host.ends_with(&format!(".{h}"))) {
        return true;
    }
    match host.as_str() {
        // Their whole sites are sign-in pages.
        "accounts.google.com" | "appleid.apple.com" | "login.microsoftonline.com" | "login.live.com"
        | "accounts.spotify.com" | "id.twitch.tv" | "login.yahoo.com" => true,
        h if HOSTS.contains(&h) => on_path,
        _ => false,
    }
}

const VESPER_MEDIA_JS: &str = include_str!("vesper_media.js");

#[cfg(target_os = "windows")]
#[repr(C)]
struct LastInputInfo {
    cb_size: u32,
    dw_time: u32,
}

#[cfg(target_os = "windows")]
#[link(name = "user32")]
extern "system" {
    fn GetLastInputInfo(plii: *mut LastInputInfo) -> i32;
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
extern "system" {
    fn GetTickCount() -> u32;
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> isize;
    fn TerminateProcess(handle: isize, code: u32) -> i32;
}

/// End the process at once. A normal exit runs library shutdown code, which
/// can wait forever on a lock held by a stuck thread and leave a zombie.
fn hard_exit() -> ! {
    #[cfg(target_os = "windows")]
    unsafe {
        TerminateProcess(GetCurrentProcess(), 0);
    }
    std::process::exit(0);
}

/// Seconds since the last keyboard or mouse input anywhere on the PC.
fn system_idle_secs() -> u64 {
    #[cfg(target_os = "windows")]
    unsafe {
        let mut info = LastInputInfo { cb_size: 8, dw_time: 0 };
        if GetLastInputInfo(&mut info) != 0 {
            return (GetTickCount().wrapping_sub(info.dw_time) / 1000) as u64;
        }
    }
    0
}

/// Pause and mute a tab ("pause"), play it again ("resume") or only unmute it
/// ("release"). `mark` records the background hold on the tab for the UI.
fn apply_media_hold(app: &AppHandle, tab_id: &str, mode: &'static str, mark: bool) {
    let state = app.state::<AppState>();
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tab) = mgr.find_tab_mut(tab_id) {
            if mode == "pause" {
                if mark {
                    tab.auto_paused = true;
                }
            } else {
                tab.auto_paused = false;
            }
        }
    }
    if let Some(wv) = app.get_webview(&webview_label(tab_id)) {
        set_media_hold(&wv, mode);
    }
}

fn auto_pause_enabled(app: &AppHandle) -> bool {
    app.state::<AppState>()
        .config
        .lock()
        .map(|c| c.auto_pause_background)
        .unwrap_or(true)
}

#[cfg(target_os = "windows")]
#[link(name = "user32")]
extern "system" {
    fn GetAsyncKeyState(vkey: i32) -> i16;
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DetachedWindowInfo {
    win_label: String,
    chrome_label: String,
    content_label: String,
    url: String,
    title: String,
    favicon: Option<String>,
}

struct AppState {
    config: Arc<Mutex<BrowserConfig>>,
    config_path: PathBuf,
    session_path: PathBuf,
    favicon_dir: PathBuf,
    bin_dir: PathBuf,
    tabs: Arc<Mutex<TabManager>>,
    adblock: AdblockService,
    media: Arc<MediaService>,
    tabpaladin: TabPaladinService,
    tp_bridge: Arc<TpBridgeState>,
    bitwarden: BitwardenService,
    hdr: hdr::HdrController,
    relay: Arc<stream_relay::MediaRelay>,
    media_tx: mpsc::UnboundedSender<MediaCandidate>,
    focus_tx: mpsc::UnboundedSender<String>,
    /// Tabs currently placed on screen (one, or the panes of a split group).
    last_visible: Mutex<Vec<String>>,
    state_dirty_tx: mpsc::UnboundedSender<()>,
    pending_favicons: Mutex<HashSet<String>>,
    last_bg_open_ms: AtomicI64,
    /// Shift+middle-click on a link: open it in the same pane, stacked.
    last_stack_open_ms: AtomicI64,
    popover_hover_gen: AtomicU64,
    popover_hovered: AtomicBool,
    popover_group_id: Mutex<Option<String>>,
    detached_windows: Mutex<HashMap<String, DetachedWindowInfo>>,
}

const CONTENT_TAB_INIT_JS: &str = r#"
(function () {
  function whenRootReady(fn) {
    if (document.documentElement) {
      try { fn(); } catch (_) {}
      return;
    }
    var done = false;
    var run = function () {
      if (done || !document.documentElement) return;
      done = true;
      try { fn(); } catch (_) {}
    };
    document.addEventListener("DOMContentLoaded", run, { once: true });
    document.addEventListener("readystatechange", run);
    var timer = setInterval(function () {
      if (document.documentElement) {
        clearInterval(timer);
        run();
      }
    }, 50);
  }

  try {
    if (window.__TAURI__ && window.__TAURI__.core && !window.__hbInvokePatched) {
      window.__hbInvokePatched = true;
      var origInvoke = window.__TAURI__.core.invoke.bind(window.__TAURI__.core);
      window.__TAURI__.core.invoke = async function (cmd, args) {
        if (cmd === "plugin:libmpv|init" && args && args.mpvConfig) {
          var opts = args.mpvConfig.initialOptions || {};
          if (!opts.wid) {
            try {
              var wid = await origInvoke("get_main_window_wid");
              opts = Object.assign({}, opts, { wid: wid });
              args = Object.assign({}, args, {
                mpvConfig: Object.assign({}, args.mpvConfig, { initialOptions: opts })
              });
            } catch (_) {}
          }
        }
        return origInvoke(cmd, args);
      };
    }
  } catch (_) {}

  function invoke(cmd, args) {
    if (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke) {
      return window.__TAURI__.core.invoke(cmd, args);
    }
    return Promise.reject(new Error("Tauri core invoke unavailable"));
  }

  try {
    if (!window.__HOME_DESKTOP__) {
      window.__HOME_DESKTOP__ = {
        getConfig: function () { return invoke("get_server_config"); },
        switchMode: function (mode) { return invoke("switch_connection_mode", mode ? { mode: mode } : {}); },
        goHome: function () { return invoke("go_home"); },
        openSetup: function () { return invoke("set_sidebar", { open: true, panel: "settings" }); }
      };
    }
  } catch (_) {}

  // Watch html.mpv-active class so trusted video players toggle native backdrop transparency cleanly
  whenRootReady(function () {
    if (!window.__hbMpvObserver && typeof MutationObserver !== "undefined" && document.documentElement) {
      window.__hbMpvObserver = true;
      var lastMpvActive = null;
      var syncMpv = function () {
        if (!document.documentElement) return;
        var active = document.documentElement.classList.contains("mpv-active");
        if (active === lastMpvActive) return;
        lastMpvActive = active;
        invoke("set_active_tab_mpv_mode", { active: active }).catch(function () {});
      };
      if (document.documentElement.classList.contains("mpv-active")) {
        syncMpv();
      }
      new MutationObserver(syncMpv).observe(document.documentElement, {
        attributes: true,
        attributeFilter: ["class"]
      });
    }
  });

  // Keyboard shortcuts pass-through for omnibox, new tab, close tab, reopen tab
  try {
    if (!window.__hbKeyShortcutsMounted) {
      window.__hbKeyShortcutsMounted = true;
      window.addEventListener("keydown", function (e) {
        var mod = e.ctrlKey || e.metaKey;
        if (mod && e.key && e.key.toLowerCase() === "t" && !e.shiftKey) {
          e.preventDefault();
          invoke("create_tab", { url: null, groupId: null, lazy: false }).catch(function () {});
        } else if (mod && e.shiftKey && e.key && e.key.toLowerCase() === "t") {
          e.preventDefault();
          invoke("reopen_closed_tab").catch(function () {});
        } else if (mod && !e.shiftKey && !e.altKey && e.key && e.key.toLowerCase() === "h") {
          e.preventDefault();
          invoke("open_history").catch(function () {});
        } else if (mod && e.key && e.key.toLowerCase() === "w") {
          e.preventDefault();
          invoke("close_tab", { tabId: null }).catch(function () {});
        } else if (mod && e.key && e.key.toLowerCase() === "l") {
          e.preventDefault();
          invoke("focus_chrome_omnibox").catch(function () {});
        } else if (mod && e.shiftKey && e.key && e.key.toLowerCase() === "l") {
          e.preventDefault();
          invoke("switch_connection_mode", {}).catch(function () {});
        } else if (e.altKey && e.key === "ArrowLeft") {
          e.preventDefault();
          history.back();
        } else if (e.altKey && e.key === "ArrowRight") {
          e.preventDefault();
          history.forward();
        }
      }, true);
    }
  } catch (_) {}

  // In a split view: a small button in the top right corner of the pane
  // takes this tab out of the view.
  try {
    if (!window.__vesperPaneMounted && window.top === window) {
      window.__vesperPaneMounted = true;
      var paneBtn = null, paneAsked = 0, paneIn = false, paneHide = null;
      // Ctrl+click on the page (not on a link; with Shift also on a link)
      // picks this pane. The frame and number show it is picked.
      var selBox = null, selKnown = 0, selIn = false;
      window.__vesperSel = function (n) {
        if (!n) { if (selBox) selBox.style.display = "none"; return; }
        if (!selBox) {
          selBox = document.createElement("div");
          selBox.style.cssText = "position:fixed;inset:0;z-index:2147483646;pointer-events:none;box-sizing:border-box;border:4px solid rgb(96,165,250);box-shadow:inset 0 0 0 1px rgba(0,0,0,.5),inset 0 0 40px rgba(96,165,250,.28);";
          var tag = document.createElement("div");
          tag.style.cssText = "position:absolute;left:50%;top:10px;transform:translateX(-50%);padding:6px 12px;border-radius:9px;background:rgb(37,99,235);color:rgb(255,255,255);font:600 13px/1.2 system-ui,sans-serif;white-space:nowrap;";
          selBox.appendChild(tag);
        }
        selBox.firstChild.textContent = n === 1 ? "Picked \u00b7 Ctrl+click another pane for options \u00b7 Esc to clear" : "Picked " + n;
        if (!selBox.isConnected) (document.body || document.documentElement).appendChild(selBox);
        selBox.style.display = "block";
      };
      var selAsk = function () {
        var now = Date.now();
        if (now - selKnown < 1500) return;
        selKnown = now;
        invoke("pane_in_view").then(function (v) { selIn = !!v; }).catch(function () {});
      };
      window.addEventListener("mousemove", selAsk, true);
      window.addEventListener("keydown", function (e) {
        if (e.key === "Control") selAsk();
        if (e.key === "Escape" && selBox && selBox.style.display !== "none") invoke("pane_select", { clear: true }).catch(function () {});
      }, true);
      var selWants = function (e) {
        return e.isTrusted && selIn && e.button === 0 && e.ctrlKey && !e.altKey && (e.shiftKey || !findLinkFromEvent(e));
      };
      ["mousedown", "mouseup", "click"].forEach(function (type) {
        window.addEventListener(type, function (e) {
          if (!selWants(e)) return;
          e.preventDefault(); e.stopImmediatePropagation();
          if (type === "click") invoke("pane_select", {}).catch(function () {});
        }, true);
      });
      var listBtn = null, paneCount = 0, listAsked = 0, listHide = null;
      // Top left corner: the tabs stacked in this pane, when there are several.
      var listShow = function () {
        if (!listBtn) {
          listBtn = document.createElement("div");
          listBtn.title = "Tabs in this pane";
          listBtn.style.cssText = "position:fixed;top:8px;left:8px;z-index:2147483647;padding:6px 11px;border-radius:9px;background:rgba(20,25,37,.94);color:rgb(238,241,247);font:600 12px/1.2 system-ui,sans-serif;border:1px solid rgba(255,255,255,.28);box-shadow:0 6px 18px rgba(0,0,0,.5);cursor:pointer;user-select:none;";
          listBtn.addEventListener("click", function (e) {
            e.preventDefault(); e.stopPropagation();
            invoke("pane_stack_menu").catch(function () {});
          }, true);
          listBtn.addEventListener("mousedown", function (e) { e.stopPropagation(); }, true);
        }
        listBtn.textContent = "\u2630 " + paneCount + " tabs";
        listBtn.style.zoom = String(1 / zoomF);
        if (!listBtn.isConnected) (document.body || document.documentElement).appendChild(listBtn);
        listBtn.style.display = "block";
      };
      window.addEventListener("mousemove", function (e) {
        var nearL = e.clientX < 170 / zoomF && e.clientY < 64 / zoomF;
        if (!nearL) {
          if (listBtn && listBtn.style.display !== "none" && !listHide) {
            listHide = setTimeout(function () { listHide = null; if (listBtn) listBtn.style.display = "none"; }, 350);
          }
          return;
        }
        if (listHide) { clearTimeout(listHide); listHide = null; }
        var now = Date.now();
        if (now - listAsked > 1500) {
          listAsked = now;
          invoke("pane_in_view").then(function (v) { paneCount = Number(v) || 0; if (paneCount > 1) listShow(); }).catch(function () {});
        } else if (paneCount > 1) {
          listShow();
        }
      }, true);
      var zoomF = 1, zoomTip = null, zoomTimer = null;
      // Vesper reports the page zoom here: the pane button keeps its size and
      // a short readout shows the percentage.
      window.__vesperZoom = function (f, show) {
        zoomF = f > 0 ? f : 1;
        if (paneBtn) paneBtn.style.zoom = String(1 / zoomF);
        if (listBtn) listBtn.style.zoom = String(1 / zoomF);
        if (!show) return;
        if (!zoomTip) {
          zoomTip = document.createElement("div");
          zoomTip.style.cssText = "position:fixed;top:10px;left:50%;transform:translateX(-50%);z-index:2147483647;padding:7px 14px;border-radius:10px;background:rgba(20,25,37,.94);color:rgb(238,241,247);font:600 14px/1.2 system-ui,sans-serif;border:1px solid rgba(255,255,255,.28);box-shadow:0 6px 18px rgba(0,0,0,.5);pointer-events:none;";
        }
        zoomTip.textContent = Math.round(zoomF * 100) + "%";
        zoomTip.style.zoom = String(1 / zoomF);
        if (!zoomTip.isConnected) (document.body || document.documentElement).appendChild(zoomTip);
        zoomTip.style.display = "block";
        if (zoomTimer) clearTimeout(zoomTimer);
        zoomTimer = setTimeout(function () { zoomTip.style.display = "none"; }, 1300);
      };
      var paneShow = function () {
        if (!paneBtn) {
          paneBtn = document.createElement("div");
          paneBtn.textContent = "\u2197 Split off";
          paneBtn.title = "Take this tab out of the split view";
          paneBtn.style.cssText = "position:fixed;top:8px;right:8px;z-index:2147483647;padding:6px 11px;border-radius:9px;background:rgba(20,25,37,.94);color:rgb(238,241,247);font:600 12px/1.2 system-ui,sans-serif;border:1px solid rgba(255,255,255,.28);box-shadow:0 6px 18px rgba(0,0,0,.5);cursor:pointer;user-select:none;";
          paneBtn.addEventListener("click", function (e) {
            e.preventDefault(); e.stopPropagation();
            paneBtn.style.display = "none";
            invoke("pane_split_off").catch(function () {});
          }, true);
          paneBtn.addEventListener("mousedown", function (e) { e.stopPropagation(); }, true);
          var more = document.createElement("span");
          more.textContent = "\u22EF";
          more.title = "Lock this pane's size, or make it the same size as another";
          more.style.cssText = "margin-left:9px;padding-left:9px;border-left:1px solid rgba(255,255,255,.28);";
          more.addEventListener("click", function (e) {
            e.preventDefault(); e.stopPropagation();
            invoke("pane_menu").catch(function () {});
          }, true);
          paneBtn.appendChild(more);
        }
        paneBtn.style.zoom = String(1 / zoomF);
        if (!paneBtn.isConnected) (document.body || document.documentElement).appendChild(paneBtn);
        paneBtn.style.display = "block";
      };
      window.addEventListener("mousemove", function (e) {
        var near = e.clientX > window.innerWidth - 150 / zoomF && e.clientY < 64 / zoomF;
        if (!near) {
          if (paneBtn && paneBtn.style.display !== "none" && !paneHide) {
            paneHide = setTimeout(function () { paneHide = null; if (paneBtn) paneBtn.style.display = "none"; }, 350);
          }
          return;
        }
        if (paneHide) { clearTimeout(paneHide); paneHide = null; }
        var now = Date.now();
        if (now - paneAsked > 1500) {
          paneAsked = now;
          invoke("pane_in_view").then(function (v) { paneIn = !!v; if (paneIn) paneShow(); }).catch(function () {});
        } else if (paneIn) {
          paneShow();
        }
      }, true);
    }
  } catch (_) {}

  // Track user middle-click / Ctrl+click on links so WebView2 opens them in background without switching tabs
  try {
    if (!window.__hbBgOpenMounted) {
      window.__hbBgOpenMounted = true;
      var findLinkFromEvent = function (e) {
        var path = typeof e.composedPath === "function" ? e.composedPath() : [e.target];
        for (var i = 0; i < path.length; i++) {
          var node = path[i];
          if (node && node.tagName === "A" && node.href) {
            var h = String(node.href);
            if (h.indexOf("http://") === 0 || h.indexOf("https://") === 0) return h;
          }
        }
        return null;
      };
      var markBg = function () {
        invoke("mark_background_open").catch(function () {});
      };
      // Shift+middle-click: open the link in this same pane, stacked on top.
      var markFor = function (e) {
        if (e.shiftKey) invoke("mark_stack_open").catch(function () {});
        else markBg();
      };
      window.addEventListener("mousedown", function (e) {
        if (e.isTrusted && e.button === 1 && findLinkFromEvent(e)) markFor(e);
      }, true);
      window.addEventListener("auxclick", function (e) {
        if (e.isTrusted && e.button === 1 && findLinkFromEvent(e)) markFor(e);
      }, true);
      window.addEventListener("click", function (e) {
        if (e.isTrusted && (e.ctrlKey || e.metaKey) && findLinkFromEvent(e)) markBg();
      }, true);
    }
  } catch (_) {}

  // Native TabPaladin helper bridge on TabPaladin origin
  try {
    if (window === window.top) {
      if (window.__tpNativeBridgeMounted) {
        if (window.__tpNativeAttach) window.__tpNativeAttach();
      } else {
        window.__tpNativeBridgeMounted = true;
        var instId = "00000000-0000-4000-8000-000000000001";
        var attached = false;
        var attachBridge = function () {
          invoke("tp_bridge_request", { op: "cs.attach", body: { origin: location.origin } }).then(function (data) {
            if (!data || !data.serverId) return;
            attached = true;
            window.postMessage(JSON.stringify({ tp: "tp-bridge", v: 1, dir: "hello", inst: instId, body: data }), location.origin);
          }).catch(function () {});
        };
        window.__tpNativeAttach = attachBridge;

        window.addEventListener("message", function (event) {
          if (event.source !== window || event.origin !== location.origin || typeof event.data !== "string") return;
          var msg;
          try { msg = JSON.parse(event.data); } catch (_) { return; }
          if (!msg || msg.tp !== "tp-bridge" || msg.v !== 1) return;
          if (msg.dir === "ping") {
            attachBridge();
            return;
          }
          if (msg.dir === "req") {
            var body = Object.assign({}, msg.body || {}, { _callerOrigin: location.origin });
            invoke("tp_bridge_request", { op: msg.op, body: body }).then(function (data) {
              window.postMessage(JSON.stringify({ tp: "tp-bridge", v: 1, dir: "res", inst: msg.inst || instId, id: msg.id, op: msg.op, body: { ok: true, data: data } }), location.origin);
            }).catch(function (err) {
              window.postMessage(JSON.stringify({ tp: "tp-bridge", v: 1, dir: "res", inst: msg.inst || instId, id: msg.id, op: msg.op, body: { ok: false, error: { code: "internal", message: String(err), retryable: false } } }), location.origin);
            });
          }
        });

        try {
          if (window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen) {
            window.__TAURI__.event.listen("tp:bridge-event", function (evt) {
              if (!attached || !evt || !evt.payload || !evt.payload.event) return;
              window.postMessage(JSON.stringify({
                tp: "tp-bridge",
                v: 1,
                dir: "evt",
                inst: instId,
                event: evt.payload.event,
                body: evt.payload.body || {}
              }), location.origin);
            }).catch(function () {});
          }
        } catch (_) {}

        var isTabPaladin = (location.port === "18921") || location.hostname.indexOf("bookmarks.") === 0;
        if (isTabPaladin) {
          attachBridge();
          document.addEventListener("DOMContentLoaded", attachBridge);
          window.addEventListener("load", attachBridge);
          document.addEventListener("visibilitychange", function () {
            if (document.visibilityState === "visible") attachBridge();
          });
        }
      }
    }
  } catch (_) {}
})();
"#;

fn build_browser_state_view(state: &AppState) -> BrowserStateView {
    let (mode, home_connected, home_username, tabpaladin_connected) = state
        .config
        .lock()
        .map(|c| {
            (
                c.mode.clone(),
                c.is_home_connected(),
                c.home_username.clone(),
                c.is_tabpaladin_connected(),
            )
        })
        .unwrap_or_else(|_| ("local".to_string(), false, String::new(), false));
    let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
    mgr.snapshot_view(
        &mode,
        home_connected,
        home_username,
        tabpaladin_connected,
        state.adblock.total_blocked_ads.load(Ordering::Relaxed),
        state.adblock.total_blocked_popups.load(Ordering::Relaxed),
    )
}

fn emit_browser_state(app: &AppHandle) {
    let state = app.state::<AppState>();
    let view = build_browser_state_view(&state);
    let _ = app.emit("browser:state", view);
    let _ = app.emit(
        "tp:bridge-event",
        json!({ "event": "tabs.changed", "body": { "windowId": 1 } }),
    );
}

/// Tears down the embedded libmpv player on a thread of its own. mpv's video window is a child of the
/// main window, and shutting it down needs the main thread's message loop: destroying it *from* the
/// main thread (window close, some tab paths) deadlocks the whole app. Returns a receiver that fires
/// once the player is gone.
fn destroy_mpv_in_background(app: &AppHandle) -> std::sync::mpsc::Receiver<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let app_c = app.clone();
    std::thread::spawn(move || {
        let _ = app_c.mpv().destroy("main");
        let _ = tx.send(());
    });
    rx
}

/// Is any open, awake tab a libmpv player tab? If not, a running mpv instance is an orphan.
fn mpv_has_owner(app: &AppHandle) -> bool {
    let state = app.state::<AppState>();
    let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
    mgr.tabs.iter().any(|t| t.mpv_launch.is_some() && !t.sleeping)
}

/// Tabs a page opened (a link with its own tab): tab id -> the tab it came from.
static OPENED_BY_PAGE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
fn note_opened_by_page(tab_id: &str, opener: &str) {
    OPENED_BY_PAGE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(tab_id.to_string(), opener.to_string());
}

/// Closed tabs whose page view stays, hidden, until its file is in.
static PARKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Do something on the main thread shortly, outside the event being handled now.
fn soon_on_main(app: &AppHandle, f: impl FnOnce(&AppHandle) + Send + 'static) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let app_c = app.clone();
        let _ = app.run_on_main_thread(move || f(&app_c));
    });
}

fn is_parked(tab_id: &str) -> bool {
    PARKED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|id| id == tab_id)
}

fn tab_is_shown(app: &AppHandle, tab_id: &str) -> bool {
    let state = app.state::<AppState>();
    let active = state.tabs.lock().unwrap_or_else(|e| e.into_inner()).active_tab_id.as_deref() == Some(tab_id);
    // A detached window or the side panel has no tab record: those are on screen.
    active
        || state.last_visible.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|id| id == tab_id)
        || app.get_webview(&webview_label(tab_id)).is_none()
}

/// Close the page view of a tab that goes away. A view that is still bringing
/// in a file would take the download with it, so that one is only hidden.
fn close_tab_webview(app: &AppHandle, tab_id: &str) {
    let Some(wv) = app.get_webview(&webview_label(tab_id)) else {
        return;
    };
    // A file waiting for its Keep/Delete answer can't get one any more.
    let media = Arc::clone(&app.state::<AppState>().media);
    for j in media.list_jobs() {
        if j.status == "confirm" && j.tab_id.as_deref() == Some(tab_id) {
            let _ = media.cancel_job(&j.id);
            file_downloads::cancel(app, &j.id);
        }
    }
    if media.tab_has_file_download(tab_id) {
        PARKED.lock().unwrap_or_else(|e| e.into_inner()).push(tab_id.to_string());
        set_media_hold(&wv, "pause");
        let _ = wv.hide();
    } else {
        file_downloads::forget_tab(app, tab_id);
        let _ = wv.close();
    }
}

fn after_download_ended(app: &AppHandle, tab_id: &str) {
    if app.state::<AppState>().media.tab_has_file_download(tab_id) {
        return;
    }
    let mut parked = PARKED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(i) = parked.iter().position(|id| id == tab_id) else {
        drop(parked);
        if tab_shows_nothing(app, tab_id) {
            close_empty_tab(app, tab_id);
        }
        return;
    };
    parked.remove(i);
    drop(parked);
    let tid = tab_id.to_string();
    soon_on_main(app, move |app| close_tab_webview(app, &tid));
}

fn tab_shows_nothing(app: &AppHandle, tab_id: &str) -> bool {
    app.get_webview(&webview_label(tab_id))
        .and_then(|wv| wv.url().ok())
        .is_some_and(|u| u.as_str() == "about:blank")
}

/// A click turned out to be a file. `page` is what the tab is really showing.
/// `may_ask`: the file may need a Keep/Delete answer, which only this tab can ask.
fn after_download_started(app: &AppHandle, tab_id: &str, page: &str, can_go_back: bool, may_ask: bool) {
    let blank = page.is_empty() || page == "about:blank";
    let state = app.state::<AppState>();
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tab) = mgr.find_tab_mut(tab_id) {
            // The address was already changed to the file's: put the page's back.
            if !blank {
                tab.url = page.to_string();
            }
            tab.loading = false;
        }
    }
    let _ = state.state_dirty_tx.send(());
    if blank && !can_go_back && !may_ask {
        close_empty_tab(app, tab_id);
    }
}

/// A tab that was only opened for a download link has nothing to show.
fn close_empty_tab(app: &AppHandle, tab_id: &str) {
    let opener = OPENED_BY_PAGE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|m| m.remove(tab_id));
    let Some(opener) = opener else {
        return;
    };
    let tid = tab_id.to_string();
    soon_on_main(app, move |app| {
        let state = app.state::<AppState>();
        let back_to_opener = {
            let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            mgr.active_tab_id.as_deref() == Some(tid.as_str()) && mgr.find_tab(&opener).is_some()
        };
        if back_to_opener {
            let _ = activate_tab_internal(app, &opener);
        }
        let closed_before = state.tabs.lock().unwrap_or_else(|e| e.into_inner()).closed_tabs.len();
        let _ = close_tab_internal(app, &tid);
        {
            // "Reopen closed tab" shouldn't download the file again.
            let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            if mgr.closed_tabs.len() > closed_before {
                mgr.closed_tabs.pop();
            }
        }
        emit_browser_state(app);
    });
}

/// Show the Downloads list (Ctrl+J).
fn show_downloads_panel(app: &AppHandle) {
    soon_on_main(app, |app| {
        {
            let state = app.state::<AppState>();
            let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            mgr.sidebar_panel = "media".to_string();
            mgr.sidebar_open = true;
            mgr.tp_panel_open = false;
        }
        relayout(app);
        emit_browser_state(app);
    });
}

fn emit_downloads(app: &AppHandle) {
    let state = app.state::<AppState>();
    let jobs = state.media.list_jobs();
    let _ = app.emit("downloads:updated", jobs);
}

fn emit_media(app: &AppHandle, tab_id: &str) {
    let state = app.state::<AppState>();
    let items = state.media.list_for_tab(tab_id);
    let counts = state.media.counts_by_tab();
    let _ = app.emit(
        "media:updated",
        json!({ "tabId": tab_id, "items": items, "counts": counts }),
    );
}

fn persist_session_now(app: &AppHandle) {
    let state = app.state::<AppState>();
    let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
    let _ = mgr.save_session(&state.session_path);
}

struct LayoutMetrics {
    win_w: u32,
    win_h: u32,
    chrome_h_px: u32,
    sidebar_w_px: u32,
    tp_panel_w_px: u32,
    content_x_px: u32,
    content_w_px: u32,
    content_h_px: u32,
    is_fs: bool,
    active_mpv: bool,
    active_id: Option<String>,
}

fn compute_physical_layout(app: &AppHandle) -> Option<LayoutMetrics> {
    let win = app.get_window("main")?;
    let phys = win.inner_size().ok()?;
    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);
    let is_fs = win.is_fullscreen().unwrap_or(false);

    let (sidebar_open, tp_panel_open, active_id, active_mpv) = {
        let state = app.state::<AppState>();
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.fullscreen = is_fs;
        let mpv = mgr
            .active_tab_id
            .as_deref()
            .and_then(|id| mgr.find_tab(id))
            .map(|t| t.mpv_active)
            .unwrap_or(false);
        (
            mgr.sidebar_open,
            mgr.tp_panel_open,
            mgr.active_tab_id.clone(),
            mpv,
        )
    };

    let win_w = phys.width.max(320);
    let win_h = phys.height.max(240);
    let chrome_h_px = if is_fs {
        0
    } else {
        (CHROME_HEIGHT * scale).round().max(48.0) as u32
    };

    let (sidebar_w_px, tp_panel_w_px, content_x_px) = if !is_fs && tp_panel_open {
        let rail_w = (RAIL_WIDTH * scale).round() as u32;
        let avail = win_w.saturating_sub(rail_w);
        let min_tp = (420.0 * scale).min(avail as f64 * 0.65);
        let max_tp = (avail as f64 * 0.58).max(min_tp);
        let tp_w = ((avail as f64 * 0.48).round().clamp(min_tp, max_tp)) as u32;
        (rail_w, tp_w, rail_w + tp_w)
    } else if !is_fs && sidebar_open {
        let max_side = (win_w as f64 * 0.42).max(280.0 * scale);
        let sw = (SIDEBAR_WIDTH * scale).round().min(max_side) as u32;
        // The sidebar floats over the page: nothing in view moves or resizes.
        (sw, 0, 0)
    } else {
        (0, 0, 0)
    };

    let content_w_px = win_w.saturating_sub(content_x_px).max(160);
    let content_h_px = win_h.saturating_sub(chrome_h_px).max(120);

    Some(LayoutMetrics {
        win_w,
        win_h,
        chrome_h_px,
        sidebar_w_px,
        tp_panel_w_px,
        content_x_px,
        content_w_px,
        content_h_px,
        is_fs,
        active_mpv,
        active_id,
    })
}

/// The tabs on screen: the active one alone, or, when it is part of its
/// group's split view, every pane of that view.
fn visible_tabs(mgr: &TabManager) -> (Vec<String>, Option<SplitNode>) {
    let Some(active) = mgr.active_tab_id.clone() else {
        return (Vec::new(), None);
    };
    let single = (vec![active.clone()], None);
    if mgr.fullscreen {
        return single;
    }
    let Some(gid) = mgr.find_tab(&active).and_then(|t| t.group_id.clone()) else {
        return single;
    };
    let Some(view) = mgr.groups.iter().find(|g| g.id == gid).and_then(|g| g.view.clone()) else {
        return single;
    };
    let ids = view.leaf_ids();
    // A view needs two or more panes; some may be free spaces.
    if view.cell_count() < 2 || !ids.contains(&active) {
        return single;
    }
    // Every pane must be a live tab of this group, and the mpv player
    // cannot share the page area.
    let ok = ids.iter().all(|id| {
        mgr.find_tab(id)
            .map(|t| t.group_id.as_deref() == Some(gid.as_str()) && !t.mpv_active && t.mpv_launch.is_none())
            .unwrap_or(false)
    });
    if !ok {
        return single;
    }
    (ids, Some(view))
}

/// Drop panes whose tab was closed or moved to another group; a view with
/// fewer than two panes is no view.
fn prune_views(mgr: &mut TabManager) {
    let active = mgr.active_tab_id.clone();
    let membership: Vec<(String, Option<String>)> =
        mgr.tabs.iter().map(|t| (t.id.clone(), t.group_id.clone())).collect();
    for g in &mut mgr.groups {
        let Some(view) = g.view.take() else {
            continue;
        };
        let mut kept = Some(view);
        for id in kept.as_ref().map(|v| v.all_ids()).unwrap_or_default() {
            let in_group = membership
                .iter()
                .any(|(tid, gid)| tid == &id && gid.as_deref() == Some(g.id.as_str()));
            if !in_group {
                kept = kept.and_then(|v| v.without(&id));
            }
        }
        // Clicking a tab that is stacked in a pane shows it in that pane.
        if let (Some(v), Some(active)) = (kept.as_mut(), active.as_deref()) {
            v.bring_forward(active);
        }
        g.view = kept.map(|v| v.tidy()).filter(|v| v.cell_count() >= 2 && !v.leaf_ids().is_empty());
        if g.view.is_none() {
            g.layout = None;
        }
    }
}

fn split_gap(app: &AppHandle) -> u32 {
    let scale = app
        .get_window("main")
        .and_then(|w| w.scale_factor().ok())
        .unwrap_or(1.0);
    let thin = app
        .state::<AppState>()
        .config
        .lock()
        .map(|c| c.split_thin_borders)
        .unwrap_or(false);
    if thin {
        2
    } else {
        (6.0 * scale).round() as u32
    }
}

/// Bring the set of tabs on screen in line with the active tab: wake and show
/// what should be visible, hide and quiet what no longer is.
/// A workflow whose split view changed since it was last seen has unsaved
/// changes: its chip shows the dot until it is synced to TabPaladin.
fn note_workflow_views(mgr: &mut TabManager) {
    static SEEN: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(HashMap::new);
    for g in &mut mgr.groups {
        if g.workflow_id.is_none() {
            continue;
        }
        let now = g.view.as_ref().and_then(|v| serde_json::to_string(v).ok()).unwrap_or_default();
        if let Some(before) = seen.insert(g.id.clone(), now.clone()) {
            if before != now {
                g.dirty = true;
            }
        }
    }
}

/// A group's split view with bookmark ids in place of tab ids, to store
/// with its workflow. None: no view (or nothing of it can be stored).
fn workflow_layout_value(mgr: &TabManager, group_id: &str) -> Option<Value> {
    let view = mgr.groups.iter().find(|g| g.id == group_id)?.view.as_ref()?;
    let mapped = view.map_ids(&|id| mgr.find_tab(id).and_then(|t| t.bookmark_id.clone()))?;
    if mapped.cell_count() < 2 {
        return None;
    }
    serde_json::to_value(&mapped).ok()
}

fn sync_visible(app: &AppHandle) {
    let state = app.state::<AppState>();
    let (now, urls): (Vec<String>, Vec<(String, String)>) = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        prune_views(&mut mgr);
        note_workflow_views(&mut mgr);
        let (ids, _) = visible_tabs(&mgr);
        let urls = ids
            .iter()
            .filter_map(|id| mgr.find_tab(id).map(|t| (id.clone(), t.url.clone())))
            .collect();
        (ids, urls)
    };
    for (id, url) in &urls {
        if app.get_webview(&webview_label(id)).is_none() {
            let _ = spawn_tab_webview(app, id, url, true);
        }
    }
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        for id in &now {
            if let Some(t) = mgr.find_tab_mut(id) {
                t.sleeping = false;
            }
        }
    }
    let prev = {
        let mut lv = state.last_visible.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *lv, now.clone())
    };
    relayout(app);
    let auto = auto_pause_enabled(app);
    for id in prev.iter().filter(|id| !now.contains(id)) {
        if let Some(wv) = app.get_webview(&webview_label(id)) {
            let _ = wv.hide();
        }
        let hold = auto && {
            let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            mgr.find_tab(id).map(|t| !t.pinned && !t.sleeping).unwrap_or(false)
        };
        if hold {
            apply_media_hold(app, id, "pause", true);
        }
    }
    for id in &now {
        let held = {
            let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            mgr.find_tab(id).map(|t| t.auto_paused).unwrap_or(false)
        };
        if held {
            apply_media_hold(app, id, "resume", true);
        }
    }
}

fn relayout(app: &AppHandle) {
    // A minimized window has no size. Laying out anyway squeezed the pages to
    // the minimum, and YouTube Shorts answers a resize by pressing play.
    if app.get_window("main").and_then(|w| w.is_minimized().ok()).unwrap_or(false) {
        return;
    }
    let Some(m) = compute_physical_layout(app) else {
        return;
    };

    if let Some(backdrop) = app.get_webview("backdrop") {
        let _ = backdrop.set_position(PhysicalPosition::new(0, 0));
        let _ = backdrop.set_size(PhysicalSize::new(m.win_w, m.win_h));
        if m.active_mpv {
            let _ = backdrop.hide();
        } else {
            let _ = backdrop.show();
        }
    }

    if let Some(chrome) = app.get_webview("chrome") {
        if m.is_fs {
            let _ = chrome.hide();
        } else {
            let _ = chrome.set_position(PhysicalPosition::new(0, 0));
            let _ = chrome.set_size(PhysicalSize::new(m.win_w, m.chrome_h_px));
            let _ = chrome.show();
        }
    }

    if let Some(sidebar) = app.get_webview("sidebar") {
        if m.sidebar_w_px > 0 {
            let _ = sidebar.set_position(PhysicalPosition::new(0, m.chrome_h_px as i32));
            let _ = sidebar.set_size(PhysicalSize::new(m.sidebar_w_px, m.content_h_px));
            let _ = sidebar.show();
        } else {
            let _ = sidebar.hide();
        }
    }

    if let Some(tp_panel) = app.get_webview("tp-panel") {
        if m.tp_panel_w_px > 0 {
            let _ = tp_panel.set_position(PhysicalPosition::new(m.sidebar_w_px as i32, m.chrome_h_px as i32));
            let _ = tp_panel.set_size(PhysicalSize::new(m.tp_panel_w_px, m.content_h_px));
            let _ = tp_panel.show();
        } else {
            let _ = tp_panel.hide();
        }
    }

    let (pane_ids, split) = {
        let state = app.state::<AppState>();
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        visible_tabs(&mgr)
    };
    if let (Some(view), false) = (split, m.is_fs) {
        let _ = &pane_ids;
        let mut rects = Vec::new();
        view.rects(
            m.content_x_px as i32,
            m.chrome_h_px as i32,
            m.content_w_px,
            m.content_h_px,
            split_gap(app),
            &mut rects,
        );
        for (id, (x, y, w, h)) in rects {
            if let Some(tab_wv) = app.get_webview(&webview_label(&id)) {
                let _ = tab_wv.set_position(PhysicalPosition::new(x, y));
                let _ = tab_wv.set_size(PhysicalSize::new(w, h));
                let _ = tab_wv.show();
            }
        }
    } else if let Some(tid) = m.active_id {
        if let Some(tab_wv) = app.get_webview(&webview_label(&tid)) {
            let _ = tab_wv.set_position(PhysicalPosition::new(m.content_x_px as i32, m.chrome_h_px as i32));
            let _ = tab_wv.set_size(PhysicalSize::new(m.content_w_px, m.content_h_px));
            let _ = tab_wv.show();
        }
    }

    // The floating sidebar stays above whatever page views were just placed.
    if m.sidebar_w_px > 0 && m.tp_panel_w_px == 0 {
        if let Some(sidebar) = app.get_webview("sidebar") {
            webview_hooks::raise_webview(&sidebar);
        }
    }

    if m.active_mpv && m.win_w > 0 && m.win_h > 0 {
        let ratio = if m.is_fs {
            tauri_plugin_libmpv::VideoMarginRatio {
                top: Some(0.0),
                left: Some(0.0),
                right: Some(0.0),
                bottom: Some(0.0),
            }
        } else {
            tauri_plugin_libmpv::VideoMarginRatio {
                top: Some(m.chrome_h_px as f64 / m.win_h as f64),
                left: Some(m.content_x_px as f64 / m.win_w as f64),
                right: Some(0.0),
                bottom: Some(0.0),
            }
        };
        let _ = app.mpv().set_video_margin_ratio(ratio, "main");
    }
}

fn spawn_favicon_fetch(app: AppHandle, tab_id: String, raw_url: String) {
    let Ok(parsed) = url::Url::parse(&raw_url) else {
        return;
    };
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return;
    }
    let Some(host) = parsed.host_str().map(|s| s.to_ascii_lowercase()) else {
        return;
    };
    let cache_key = if let Some(port) = parsed.port() {
        format!("{host}_{port}")
    } else {
        host.clone()
    };

    let state = app.state::<AppState>();
    let cached_path = state
        .favicon_dir
        .join(format!("{}.b64", cache_key.replace(':', "_")));
    if let Ok(data_uri) = fs::read_to_string(&cached_path) {
        if data_uri.starts_with("data:image/") {
            let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(t) = mgr.find_tab_mut(&tab_id) {
                t.favicon = Some(data_uri);
            }
            drop(mgr);
            emit_browser_state(&app);
            return;
        }
    }

    {
        let mut pending = state.pending_favicons.lock().unwrap_or_else(|e| e.into_inner());
        if !pending.insert(format!("{tab_id}:{cache_key}")) {
            return;
        }
    }

    let origin_ico = format!(
        "{}://{}{}/favicon.ico",
        scheme,
        host,
        parsed.port().map(|p| format!(":{p}")).unwrap_or_default()
    );
    let google_ico = format!("https://www.google.com/s2/favicons?domain={host}&sz=64");
    let is_local = is_trusted_or_local_url(&raw_url);

    tauri::async_runtime::spawn(async move {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(6))
            .build()
            .ok();
        let mut data_uri: Option<String> = None;
        if let Some(cli) = client {
            let candidates: Vec<&str> = if is_local {
                vec![&origin_ico, &google_ico]
            } else {
                vec![&google_ico, &origin_ico]
            };
            for url_cand in candidates {
                if let Ok(resp) = cli.get(url_cand).send().await {
                    if resp.status().is_success() {
                        let ct = resp
                            .headers()
                            .get("content-type")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("image/png")
                            .split(';')
                            .next()
                            .unwrap_or("image/png")
                            .to_string();
                        if let Ok(bytes) = resp.bytes().await {
                            if bytes.len() > 20 && bytes.len() < 256_000 {
                                let mime = if ct.starts_with("image/") {
                                    ct
                                } else {
                                    "image/png".to_string()
                                };
                                data_uri = Some(format!("data:{mime};base64,{}", B64.encode(&bytes)));
                                break;
                            }
                        }
                    }
                }
            }
        }

        if let Some(uri) = data_uri {
            let state = app.state::<AppState>();
            let _ = fs::create_dir_all(&state.favicon_dir);
            let _ = fs::write(&cached_path, &uri);
            {
                let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                for t in &mut mgr.tabs {
                    if url::Url::parse(&t.url)
                        .ok()
                        .and_then(|u| {
                            u.host_str().map(|h| {
                                if let Some(p) = u.port() {
                                    format!("{}_{}", h.to_ascii_lowercase(), p)
                                } else {
                                    h.to_ascii_lowercase()
                                }
                            })
                        })
                        .as_deref()
                        == Some(cache_key.as_str())
                    {
                        t.favicon = Some(uri.clone());
                    }
                }
            }
            emit_browser_state(&app);
        }
    });
}

fn consume_background_open(state: &AppState) -> bool {
    let prev = state.last_bg_open_ms.load(Ordering::Relaxed);
    if prev > 0 && now_ms() - prev < 2000 {
        state.last_bg_open_ms.store(0, Ordering::Relaxed);
        return true;
    }
    #[cfg(target_os = "windows")]
    unsafe {
        if GetAsyncKeyState(0x04) < 0 || GetAsyncKeyState(0x11) < 0 {
            return true;
        }
    }
    false
}

/// Dragging the tab bar of a maximised window: bring the window back to
/// its normal size under the cursor, then let Windows move it. A window
/// without a title bar is not restored by Windows itself.
#[tauri::command]
async fn drag_restore(app: AppHandle, x_ratio: f64, y_offset: f64) -> Result<(), String> {
    let win = app.get_window("main").ok_or_else(|| "No window".to_string())?;
    if win.is_maximized().unwrap_or(false) {
        win.unmaximize().map_err(|e| e.to_string())?;
        // The restored size is known a moment after the request.
        for _ in 0..20 {
            if !win.is_maximized().unwrap_or(false) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        if let (Ok(cur), Ok(size)) = (win.cursor_position(), win.outer_size()) {
            let x = cur.x - x_ratio.clamp(0.0, 1.0) * size.width as f64;
            let y = cur.y - y_offset.max(0.0);
            let _ = win.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
        }
    }
    win.start_dragging().map_err(|e| e.to_string())
}

fn internal_history_url() -> String {
    internal_newtab_url().replace("newtab.html", "history.html")
}

/// Show the History page: the tab that already has it, or a new one.
#[tauri::command]
async fn open_history(app: AppHandle) -> Result<(), String> {
    let existing = {
        let state = app.state::<AppState>();
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.tabs.iter().find(|t| t.url.contains("tauri.localhost/history.html")).map(|t| t.id.clone())
    };
    match existing {
        Some(id) => {
            activate_tab_internal(&app, &id)?;
            emit_browser_state(&app);
        }
        None => {
            create_tab_internal(&app, Some(internal_history_url()), None, false, true, None, true, Some("History".to_string()))?;
        }
    }
    Ok(())
}

#[tauri::command]
fn history_query(query: Option<String>, offset: Option<usize>, limit: Option<usize>) -> Value {
    let (visits, total) = history::query(query.as_deref().unwrap_or(""), offset.unwrap_or(0), limit.unwrap_or(200).min(1000));
    json!({ "visits": visits, "total": total })
}

#[tauri::command]
fn history_delete(url: String, at_ms: i64) {
    history::delete(&url, at_ms);
    history::flush();
}

/// Forget the last `hours` hours, or everything when no number is given.
#[tauri::command]
fn history_clear(hours: Option<f64>) {
    let since = match hours {
        Some(h) if h > 0.0 => now_ms() - (h * 3_600_000.0) as i64,
        _ => 0,
    };
    history::clear(since);
    history::flush();
}

#[tauri::command]
fn mark_stack_open(state: tauri::State<'_, AppState>) {
    state.last_stack_open_ms.store(now_ms(), Ordering::Relaxed);
}

#[cfg(target_os = "windows")]
#[link(name = "user32")]
extern "system" {
    fn OpenClipboard(hwnd: isize) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, mem: isize) -> isize;
    fn CloseClipboard() -> i32;
}
#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
    fn GlobalLock(mem: isize) -> *mut u16;
    fn GlobalUnlock(mem: isize) -> i32;
}

/// Put text on the Windows clipboard.
fn copy_to_clipboard(text: &str) {
    #[cfg(target_os = "windows")]
    unsafe {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        if OpenClipboard(0) == 0 {
            return;
        }
        EmptyClipboard();
        let mem = GlobalAlloc(0x0002, wide.len() * 2);
        if mem != 0 {
            let ptr = GlobalLock(mem);
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                GlobalUnlock(mem);
                // CF_UNICODETEXT; the clipboard owns the memory from here.
                SetClipboardData(13, mem);
            }
        }
        CloseClipboard();
    }
    #[cfg(not(target_os = "windows"))]
    let _ = text;
}

#[tauri::command]
fn copy_text(text: String) {
    copy_to_clipboard(&text);
}

#[tauri::command]
fn mark_background_open(state: tauri::State<'_, AppState>) {
    state.last_bg_open_ms.store(now_ms(), Ordering::Relaxed);
}

fn spawn_append_tab_to_tabpaladin(app: AppHandle, tab_id: String) {
    let state = app.state::<AppState>();
    let (tp_url, tp_token) = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        (cfg.active_tabpaladin_url(), cfg.active_tabpaladin_token())
    };
    if tp_token.trim().is_empty() || tp_url.trim().is_empty() {
        return;
    }
    let payload = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t) = mgr.find_tab_mut(&tab_id) else {
            return;
        };
        let Some(wf_id) = t.workflow_id.clone() else {
            return;
        };
        if !url_allowed(&t.url) {
            return;
        }
        let bid = t.bookmark_id.clone().unwrap_or_else(random_tp_id);
        t.bookmark_id = Some(bid.clone());
        t.pending_workflow_sync = false;
        (
            wf_id,
            TpWorkflowTab {
                id: bid,
                title: t.title.clone(),
                url: t.url.clone(),
            },
        )
    };
    let (wf_id, tp_tab) = payload;
    tauri::async_runtime::spawn(async move {
        let st = app.state::<AppState>();
        if let Ok(snap) = st
            .tabpaladin
            .append_workflow_tab(&tp_url, &tp_token, &wf_id, tp_tab)
            .await
        {
            {
                let mut mgr = st.tabs.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(g) = mgr
                    .groups
                    .iter_mut()
                    .find(|g| g.workflow_id.as_deref() == Some(wf_id.as_str()))
                {
                    g.dirty = false;
                }
            }
            let _ = app.emit("tabpaladin:updated", &snap);
            emit_browser_state(&app);
        }
    });
}

fn hide_workflow_popover_internal(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.popover_hovered.store(false, Ordering::Relaxed);
    state.popover_hover_gen.fetch_add(1, Ordering::Relaxed);
    *state
        .popover_group_id
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    if let Some(w) = app.get_webview_window("workflow-popover") {
        let _ = w.hide();
    }
}

fn ensure_workflow_popover_window(app: &AppHandle) -> Result<tauri::WebviewWindow, String> {
    if let Some(w) = app.get_webview_window("workflow-popover") {
        return Ok(w);
    }
    // Every Vesper view shares one WebView2 environment, which was created
    // with browser extensions on; a window without it fails to open.
    let builder = WebviewWindowBuilder::new(
        app,
        "workflow-popover",
        WebviewUrl::App("workflow-popover.html".into()),
    );
    #[cfg(target_os = "windows")]
    let builder = builder.browser_extensions_enabled(true);
    builder
    .title("Workflow Preview")
    .decorations(false)
    .shadow(true)
    .skip_taskbar(true)
    .always_on_top(true)
    .resizable(false)
    .visible(false)
    .focused(false)
    .background_color(Color(19, 23, 34, 255))
    .inner_size(296.0, 140.0)
    .build()
    .map_err(|e| format!("Failed to create workflow popover: {e}"))
}

/// See-through window laid over the page while a tab is dragged; it shows
/// the drop options. It never takes focus or mouse input.
fn ensure_drag_overlay_window(app: &AppHandle) -> Result<tauri::WebviewWindow, String> {
    if let Some(w) = app.get_webview_window("drag-overlay") {
        return Ok(w);
    }
    let builder = WebviewWindowBuilder::new(app, "drag-overlay", WebviewUrl::App("drag-overlay.html".into()));
    #[cfg(target_os = "windows")]
    let builder = builder.browser_extensions_enabled(true);
    let w = builder
        .title("Vesper drop options")
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .resizable(false)
        .visible(false)
        .focused(false)
        .focusable(false)
        .inner_size(400.0, 300.0)
        .build()
        .map_err(|e| format!("Failed to create drag overlay: {e}"))?;
    let _ = w.set_ignore_cursor_events(true);
    Ok(w)
}

#[tauri::command]
async fn show_drag_overlay(app: AppHandle, options: Value) -> Result<(), String> {
    let win = ensure_drag_overlay_window(&app)?;
    let m = compute_physical_layout(&app).ok_or_else(|| "Main window layout unavailable".to_string())?;
    let main_win = app.get_window("main").ok_or_else(|| "Main window not found".to_string())?;
    let scale = main_win.scale_factor().unwrap_or(1.0).max(0.5);
    let pos = main_win.inner_position().unwrap_or(PhysicalPosition::new(0, 0));
    let _ = win.set_position(PhysicalPosition::new(
        pos.x + m.content_x_px as i32,
        pos.y + m.chrome_h_px as i32,
    ));
    let _ = win.set_size(PhysicalSize::new(m.content_w_px.max(200), m.content_h_px.max(120)));
    let _ = app.emit_to(
        "drag-overlay",
        "drag-overlay:data",
        json!({
            "options": options,
            "panes": split_geometry(&app)["panes"],
            "originX": m.content_x_px as f64 / scale,
            "originY": m.chrome_h_px as f64 / scale,
        }),
    );
    let _ = win.set_ignore_cursor_events(true);
    let _ = win.show();
    Ok(())
}

#[tauri::command]
fn hide_drag_overlay(app: AppHandle) {
    if let Some(w) = app.get_webview_window("drag-overlay") {
        let _ = w.hide();
    }
}

fn spawn_tab_webview(
    app: &AppHandle,
    tab_id: &str,
    url_str: &str,
    visible: bool,
) -> Result<(), String> {
    let label = webview_label(tab_id);
    if app.get_webview(&label).is_some() {
        return Ok(());
    }
    let Some(win) = app.get_window("main") else {
        return Err("Main window not found".to_string());
    };
    let m = compute_physical_layout(app).ok_or_else(|| "Main window layout unavailable".to_string())?;

    let parsed = url::Url::parse(url_str)
        .unwrap_or_else(|_| url::Url::parse(&internal_newtab_url()).unwrap());
    let wv_url = if parsed.host_str() == Some("tauri.localhost") || parsed.scheme() == "tauri" {
        let rel = parsed.path().trim_start_matches('/');
        let with_query = match parsed.query() {
            Some(q) if !q.is_empty() => format!("{rel}?{q}"),
            _ => rel.to_string(),
        };
        WebviewUrl::App(PathBuf::from(if with_query.is_empty() {
            "newtab.html".to_string()
        } else {
            with_query
        }))
    } else {
        WebviewUrl::External(parsed)
    };

    let app_title = app.clone();
    let tid_title = tab_id.to_string();
    let app_nav = app.clone();
    let tid_nav = tab_id.to_string();
    let app_load = app.clone();
    let tid_load = tab_id.to_string();
    let app_popup = app.clone();
    let tid_popup = tab_id.to_string();

    let mut builder = WebviewBuilder::new(&label, wv_url)
        .transparent(false)
        .background_color(Color(13, 16, 22, 255))
        .initialization_script(CONTENT_TAB_INIT_JS)
        .initialization_script(TP_CONTENT_SCRIPTS_JS)
        .initialization_script(link_skips_js(&app))
        .initialization_script_for_all_frames(VESPER_MEDIA_JS)
        .initialization_script_for_all_frames(page_video::init_script())
        // Ctrl+scroll and Ctrl +/- zoom the page, each tab (and pane) by itself.
        .zoom_hotkeys_enabled(true)
        .on_document_title_changed(move |_wv, title| {
            let state = app_title.state::<AppState>();
            {
                let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(tab) = mgr.find_tab_mut(&tid_title) {
                    if !title.trim().is_empty() {
                        history::set_title(&tab.url, &title);
                        tab.title = title;
                    }
                }
            }
            let _ = state.state_dirty_tx.send(());
        })
        .on_navigation(move |nav_url| {
            let u_str = nav_url.to_string();
            let state = app_nav.state::<AppState>();
            let prev_host = {
                let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                let old_host = mgr
                    .find_tab(&tid_nav)
                    .and_then(|t| url::Url::parse(&t.url).ok())
                    .and_then(|u| u.host_str().map(|s| s.to_string()));
                if let Some(tab) = mgr.find_tab_mut(&tid_nav) {
                    tab.url = u_str.clone();
                    tab.loading = true;
                    tab.mpv_active = false;
                }
                old_host
            };
            let new_host = nav_url.host_str().map(|s| s.to_string());
            if prev_host != new_host {
                state.media.clear_tab(&tid_nav);
                emit_media(&app_nav, &tid_nav);
            }
            spawn_favicon_fetch(app_nav.clone(), tid_nav.clone(), u_str);
            let _ = state.state_dirty_tx.send(());
            true
        })
        .on_page_load(move |wv, payload| {
            let loaded_url = payload.url().to_string();
            match payload.event() {
                PageLoadEvent::Started => {
                    let state = app_load.state::<AppState>();
                    {
                        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(tab) = mgr.find_tab_mut(&tid_load) {
                            tab.url = loaded_url.clone();
                            tab.loading = true;
                        }
                    }
                    let _ = state.state_dirty_tx.send(());
                }
                PageLoadEvent::Finished => {
                    let state = app_load.state::<AppState>();
                    let should_sync_wf = {
                        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(tab) = mgr.find_tab_mut(&tid_load) {
                            tab.url = loaded_url.clone();
                            tab.loading = false;
                            history::record(&loaded_url, &tab.title, now_ms());
                            tab.pending_workflow_sync
                                && tab.workflow_id.is_some()
                                && url_allowed(&loaded_url)
                        } else {
                            false
                        }
                    };
                    if should_sync_wf {
                        spawn_append_tab_to_tabpaladin(app_load.clone(), tid_load.clone());
                    }
                    let (enabled, allowlist) = match state.config.lock() {
                        Ok(cfg) => (cfg.adblock_enabled, cfg.adblock_allowlist.clone()),
                        Err(_) => (true, Vec::new()),
                    };
                    if let Some((css, script)) =
                        state
                            .adblock
                            .cosmetic_css_and_script(&loaded_url, enabled, &allowlist)
                    {
                        if !css.is_empty() {
                            let css_json = serde_json::to_string(&css).unwrap_or_else(|_| "\"\"".into());
                            let _ = wv.eval(format!(
                                "(function(){{var s=document.getElementById('hb-cosmetic')||document.createElement('style');s.id='hb-cosmetic';s.textContent={css_json};(document.head||document.documentElement).appendChild(s);}})();"
                            ));
                        }
                        if !script.is_empty() {
                            let _ = wv.eval(script);
                        }
                    }
                    let _ = wv.eval(CONTENT_TAB_INIT_JS);
                    let _ = wv.eval(TP_CONTENT_SCRIPTS_JS);
                    persist_session_now(&app_load);
                    let _ = state.state_dirty_tx.send(());
                }
            }
        })
        .on_new_window(move |target_url, _features| {
            let u_str = target_url.to_string();
            if !matches!(target_url.scheme(), "http" | "https") {
                return NewWindowResponse::Deny;
            }
            if is_sign_in_popup(&target_url) {
                return NewWindowResponse::Allow;
            }
            let state = app_popup.state::<AppState>();
            let is_stack = {
                let prev = state.last_stack_open_ms.swap(0, Ordering::Relaxed);
                prev > 0 && now_ms() - prev < 2000
            };
            let is_bg = consume_background_open(&state) && !is_stack;
            let (source_url, active_wf_gid) = {
                let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                let src_tab = mgr.find_tab(&tid_popup);
                let src = src_tab.map(|t| t.url.clone()).unwrap_or_default();
                // A link opened from a tab in a group stays in that group.
                let gid = mgr
                    .active_workflow_group_id
                    .clone()
                    .or_else(|| src_tab.and_then(|t| t.group_id.clone()));
                (src, gid)
            };
            let (adblock_enabled, ad_allowlist, popup_enabled, popup_allowlist) =
                match state.config.lock() {
                    Ok(cfg) => (
                        cfg.adblock_enabled,
                        cfg.adblock_allowlist.clone(),
                        cfg.popup_blocker_enabled,
                        cfg.popup_allowlist.clone(),
                    ),
                    Err(_) => (true, Vec::new(), true, Vec::new()),
                };

            let ad_blocked = state.adblock.check_network(
                &u_str,
                &source_url,
                "popup",
                adblock_enabled,
                &ad_allowlist,
            );
            let same_host = url::Url::parse(&u_str)
                .ok()
                .and_then(|a| a.host_str().map(|s| s.to_string()))
                == url::Url::parse(&source_url)
                    .ok()
                    .and_then(|b| b.host_str().map(|s| s.to_string()));
            let trusted_src = is_trusted_or_local_url(&source_url)
                || host_in_allowlist(&source_url, &popup_allowlist);

            if ad_blocked || (!is_bg && popup_enabled && !trusted_src && !same_host) {
                state
                    .adblock
                    .total_blocked_popups
                    .fetch_add(1, Ordering::Relaxed);
                {
                    let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(tab) = mgr.find_tab_mut(&tid_popup) {
                        tab.blocked_popups = tab.blocked_popups.saturating_add(1);
                        tab.recent_blocked_popups.insert(
                            0,
                            tabs::BlockedPopup {
                                url: u_str,
                                blocked_at_ms: now_ms(),
                            },
                        );
                        tab.recent_blocked_popups.truncate(20);
                    }
                }
                let _ = state.state_dirty_tx.send(());
                return NewWindowResponse::Deny;
            }

            let app_open = app_popup.clone();
            let after_tid = tid_popup.clone();
            let _ = app_popup.run_on_main_thread(move || {
                if is_stack {
                    // Shift+middle-click: the link opens in the same pane, on
                    // top of the tab it came from.
                    let made = create_tab_internal(
                        &app_open,
                        Some(u_str),
                        active_wf_gid,
                        false,
                        false,
                        Some(after_tid.clone()),
                        false,
                        None,
                    );
                    if let Ok(new_tab) = made {
                        note_opened_by_page(&new_tab.id, &after_tid);
                        {
                            let st = app_open.state::<AppState>();
                            let mut mgr = st.tabs.lock().unwrap_or_else(|e| e.into_inner());
                            for g in &mut mgr.groups {
                                if let Some(v) = g.view.as_mut() {
                                    if v.stack_onto(&after_tid, &new_tab.id) {
                                        break;
                                    }
                                }
                            }
                        }
                        let _ = activate_tab_internal(&app_open, &new_tab.id);
                        emit_browser_state(&app_open);
                    }
                    return;
                }
                let made = create_tab_internal(
                    &app_open,
                    Some(u_str),
                    active_wf_gid,
                    false,
                    !is_bg,
                    Some(after_tid.clone()),
                    false,
                    None,
                );
                if let Ok(new_tab) = made {
                    note_opened_by_page(&new_tab.id, &after_tid);
                }
            });
            NewWindowResponse::Deny
        });

    #[cfg(target_os = "windows")]
    {
        builder = builder.browser_extensions_enabled(true);
    }

    let spawn_pos = if visible {
        PhysicalPosition::new(m.content_x_px as i32, m.chrome_h_px as i32)
    } else {
        PhysicalPosition::new(-20000, -20000)
    };
    let wv = win
        .add_child(
            builder,
            spawn_pos,
            PhysicalSize::new(m.content_w_px, m.content_h_px),
        )
        .map_err(|e| format!("Failed to create child webview: {e}"))?;
    if !visible {
        let _ = wv.hide();
    }

    let state = app.state::<AppState>();
    let hook_svc = HookServices {
        adblock: state.adblock.clone(),
        config: Arc::clone(&state.config),
        tabs: Arc::clone(&state.tabs),
        media_tx: state.media_tx.clone(),
        state_dirty_tx: state.state_dirty_tx.clone(),
        focus_tx: state.focus_tx.clone(),
    };
    attach_tab_webview_hooks(app, tab_id, &wv, hook_svc);
    file_downloads::attach(app, tab_id, &wv);
    {
        let st = app.state::<AppState>();
        let mobile = st.tabs.lock().unwrap_or_else(|e| e.into_inner()).find_tab(tab_id).map(|t| t.mobile).unwrap_or(false);
        if mobile {
            webview_hooks::set_mobile(&wv, true, true);
        }
    }

    Ok(())
}

fn ensure_tp_panel_webview(app: &AppHandle) -> Result<(), String> {
    if app.get_webview("tp-panel").is_some() {
        return Ok(());
    }
    let Some(win) = app.get_window("main") else {
        return Err("Main window not found".to_string());
    };
    let m = compute_physical_layout(app).ok_or_else(|| "Main window layout unavailable".to_string())?;
    let tp_url_str = {
        let state = app.state::<AppState>();
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.active_tabpaladin_url()
    };
    if tp_url_str.trim().is_empty() {
        return Err("Configure TabPaladin URL in Settings first.".to_string());
    }
    let parsed = url::Url::parse(&tp_url_str)
        .map_err(|e| format!("Invalid TabPaladin URL '{tp_url_str}': {e}"))?;

    let app_popup = app.clone();
    let mut builder = WebviewBuilder::new("tp-panel", WebviewUrl::External(parsed))
        .transparent(false)
        .background_color(Color(13, 16, 22, 255))
        .initialization_script(CONTENT_TAB_INIT_JS)
        .on_page_load(move |wv, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let _ = wv.eval(CONTENT_TAB_INIT_JS);
                let _ = wv.eval("window.__tpNativeAttach && window.__tpNativeAttach();");
            }
        })
        .on_new_window(move |target_url, _features| {
            if matches!(target_url.scheme(), "http" | "https") {
                let u_str = target_url.to_string();
                let st = app_popup.state::<AppState>();
                let is_bg = consume_background_open(&st);
                let app_open = app_popup.clone();
                let _ = app_popup.run_on_main_thread(move || {
                    let _ = create_tab_internal(
                        &app_open,
                        Some(u_str),
                        None,
                        false,
                        !is_bg,
                        None,
                        false,
                        None,
                    );
                });
            }
            NewWindowResponse::Deny
        });

    #[cfg(target_os = "windows")]
    {
        builder = builder.browser_extensions_enabled(true);
    }

    let w_px = if m.tp_panel_w_px > 0 {
        m.tp_panel_w_px
    } else {
        (m.win_w as f64 * 0.48).round() as u32
    };
    let wv = win
        .add_child(
            builder,
            PhysicalPosition::new(m.sidebar_w_px as i32, m.chrome_h_px as i32),
            PhysicalSize::new(w_px, m.content_h_px),
        )
        .map_err(|e| format!("Failed to create TabPaladin panel: {e}"))?;
    file_downloads::attach(app, "tp-panel", &wv);
    if m.tp_panel_w_px == 0 {
        let _ = wv.hide();
    }
    Ok(())
}

fn activate_tab_internal(app: &AppHandle, tab_id: &str) -> Result<BrowserStateView, String> {
    let state = app.state::<AppState>();
    let tp_origin = state
        .config
        .lock()
        .map(|c| c.active_tabpaladin_url())
        .unwrap_or_default();
    let (prev_active, url_to_spawn) = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let prev = mgr.active_tab_id.clone();
        let tab = mgr
            .find_tab_mut(tab_id)
            .ok_or_else(|| format!("Tab '{tab_id}' not found"))?;
        let target_url = tab.url.clone();
        let is_normal = tab.group_id.is_none();
        tab.last_active_ms = now_ms();
        mgr.active_tab_id = Some(tab_id.to_string());
        if is_normal {
            mgr.last_normal_tab_id = Some(tab_id.to_string());
        }
        if url_allowed(&target_url) && !same_origin(&target_url, &tp_origin) {
            mgr.last_non_tp_tab_id = Some(tab_id.to_string());
        }
        (prev, target_url)
    };

    let label = webview_label(tab_id);
    if app.get_webview(&label).is_none() {
        spawn_tab_webview(app, tab_id, &url_to_spawn, true)?;
    }
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tab) = mgr.find_tab_mut(tab_id) {
            tab.sleeping = false;
            tab.last_active_ms = now_ms();
        }
    }

    // Show & layout the new active tab BEFORE hiding the previous tab to prevent desktop flash
    relayout(app);
    if let Some(wv) = app.get_webview(&label) {
        let _ = wv.show();
        let _ = wv.set_focus();
    }

    let prev_active_copy = prev_active.clone();
    if let Some(old_id) = prev_active {
        if old_id != tab_id {
            let was_mpv = {
                let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                mgr.find_tab(&old_id).map(|t| t.mpv_active).unwrap_or(false)
            };
            if was_mpv {
                state.hdr.restore();
            }
        }
    }
    {
        // The previous tab counts as shown even if nothing recorded it yet.
        let mut lv = state.last_visible.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old_id) = &prev_active_copy {
            if !lv.contains(old_id) {
                lv.push(old_id.clone());
            }
        }
    }
    // Shows every pane of a split group; hides and quiets what left the screen
    // (unless it sits in the keep-playing zone).
    sync_visible(app);
    if let Some(wv) = app.get_webview(&label) {
        let _ = wv.set_focus();
    }

    persist_session_now(app);
    emit_browser_state(app);

    Ok(build_browser_state_view(&state))
}

#[allow(clippy::too_many_arguments)]
fn create_tab_internal(
    app: &AppHandle,
    url: Option<String>,
    group_id: Option<String>,
    lazy: bool,
    activate: bool,
    insert_after_tab_id: Option<String>,
    force_ungrouped: bool,
    custom_title: Option<String>,
) -> Result<Tab, String> {
    let resolved_url = url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(internal_newtab_url);

    let (tab, sync_now) = {
        let state = app.state::<AppState>();
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let effective_group_id = if force_ungrouped {
            None
        } else {
            group_id
                .filter(|gid| mgr.groups.iter().any(|g| &g.id == gid))
                .or_else(|| mgr.active_workflow_group_id.clone())
        };
        let wf_id = effective_group_id.as_ref().and_then(|gid| {
            mgr.groups
                .iter()
                .find(|g| &g.id == gid)
                .and_then(|g| g.workflow_id.clone())
        });
        let bid = wf_id.as_ref().map(|_| random_tp_id());
        let mut tab = mgr.new_tab_record(
            resolved_url.clone(),
            custom_title,
            effective_group_id.clone(),
            wf_id.clone(),
            bid,
            lazy,
        );
        if wf_id.is_some() {
            tab.pending_workflow_sync = true;
            if let Some(gid) = &effective_group_id {
                if let Some(g) = mgr.groups.iter_mut().find(|g| &g.id == gid) {
                    g.dirty = true;
                }
            }
        }
        let insert_idx = insert_after_tab_id
            .as_deref()
            .and_then(|after_id| mgr.tabs.iter().position(|t| t.id == after_id))
            .map(|pos| pos + 1);
        if let Some(idx) = insert_idx {
            mgr.tabs.insert(idx, tab.clone());
        } else {
            mgr.tabs.push(tab.clone());
        }
        let immediate_sync = lazy && wf_id.is_some() && url_allowed(&resolved_url);
        (tab, immediate_sync)
    };

    spawn_favicon_fetch(app.clone(), tab.id.clone(), resolved_url.clone());

    if !lazy {
        if activate {
            let _ = activate_tab_internal(app, &tab.id)?;
        } else {
            spawn_tab_webview(app, &tab.id, &resolved_url, false)?;
            // A tab opened in the background starts muted until it is shown.
            if auto_pause_enabled(app) {
                apply_media_hold(app, &tab.id, "pause", true);
            }
            persist_session_now(app);
            emit_browser_state(app);
        }
    } else {
        persist_session_now(app);
        emit_browser_state(app);
    }

    if sync_now {
        spawn_append_tab_to_tabpaladin(app.clone(), tab.id.clone());
    }

    Ok(tab)
}

fn create_and_maybe_activate_tab(
    app: &AppHandle,
    url: Option<String>,
    group_id: Option<String>,
    lazy: bool,
    custom_title: Option<String>,
) -> Result<Tab, String> {
    create_tab_internal(app, url, group_id, lazy, !lazy, None, false, custom_title)
}

fn unload_tab_internal(app: &AppHandle, tab_id: &str) -> Result<(), String> {
    let state = app.state::<AppState>();
    if state.media.tab_has_file_download(tab_id) {
        return Err("This tab is still downloading a file.".to_string());
    }
    let active_id = {
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.active_tab_id.clone()
    };

    if active_id.as_deref() == Some(tab_id) {
        let fallback_id = {
            let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            mgr.tabs
                .iter()
                .find(|t| t.id != tab_id && !t.sleeping)
                .or_else(|| mgr.tabs.iter().find(|t| t.id != tab_id))
                .map(|t| t.id.clone())
        };
        if let Some(next_id) = fallback_id {
            let _ = activate_tab_internal(app, &next_id);
        } else {
            return Err("Cannot unload the only open tab.".to_string());
        }
    }

    close_tab_webview(app, tab_id);
    let (was_mpv_tab, mpv_relay_tok) = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let mut flag = false;
        let mut tok = None;
        if let Some(tab) = mgr.find_tab_mut(tab_id) {
            flag = tab.mpv_active || tab.mpv_launch.is_some();
            tok = tab.mpv_launch.as_ref().and_then(|s| s.relay_token.clone());
            tab.sleeping = true;
            tab.loading = false;
            tab.audible = false;
            tab.mpv_active = false;
            tab.auto_paused = false;
        }
        (flag, tok)
    };
    if let Some(tok) = mpv_relay_tok {
        state.relay.unregister_session(&tok);
    }
    if was_mpv_tab {
        state.hdr.restore();
        destroy_mpv_in_background(app);
    }
    state.media.clear_tab(tab_id);
    emit_media(app, tab_id);
    emit_browser_state(app);
    Ok(())
}

fn cleanup_empty_groups_in_mgr(mgr: &mut TabManager) {
    mgr.groups
        .retain(|g| mgr.tabs.iter().any(|t| t.group_id.as_deref() == Some(g.id.as_str())));
    if let Some(wf_gid) = mgr.active_workflow_group_id.clone() {
        if !mgr.groups.iter().any(|g| g.id == wf_gid) {
            mgr.active_workflow_group_id = None;
        }
    }
}

fn pick_fallback_tab_in_mgr(mgr: &TabManager, prefer_near_pos: usize) -> Option<String> {
    if mgr.tabs.is_empty() {
        return None;
    }
    if let Some(wf_gid) = &mgr.active_workflow_group_id {
        let wf_tabs: Vec<&Tab> = mgr
            .tabs
            .iter()
            .filter(|t| t.group_id.as_deref() == Some(wf_gid.as_str()))
            .collect();
        if !wf_tabs.is_empty() {
            let idx = prefer_near_pos.min(wf_tabs.len() - 1);
            return Some(wf_tabs[idx].id.clone());
        }
    }
    if let Some(last_norm) = &mgr.last_normal_tab_id {
        if mgr.tabs.iter().any(|t| &t.id == last_norm && t.group_id.is_none()) {
            return Some(last_norm.clone());
        }
    }
    let ungrouped: Vec<&Tab> = mgr.tabs.iter().filter(|t| t.group_id.is_none()).collect();
    if !ungrouped.is_empty() {
        let idx = prefer_near_pos.min(ungrouped.len() - 1);
        return Some(ungrouped[idx].id.clone());
    }
    None
}

fn close_tab_internal(app: &AppHandle, tab_id: &str) -> Result<(), String> {
    let state = app.state::<AppState>();

    let (removed, closed_in_wf_view, need_new_normal_tab, next_active, removed_bookmark, sync_info) = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pos) = mgr.tabs.iter().position(|t| t.id == tab_id) else {
            return Ok(());
        };
        let relative_pos = if let Some(ref wf_gid) = mgr.active_workflow_group_id {
            mgr.tabs[..pos]
                .iter()
                .filter(|t| t.group_id.as_deref() == Some(wf_gid.as_str()))
                .count()
        } else {
            mgr.tabs[..pos]
                .iter()
                .filter(|t| t.group_id.is_none())
                .count()
        };
        let tab = mgr.tabs.remove(pos);

        if tab.mpv_launch.is_none() {
            mgr.closed_tabs.push(ClosedTab {
                title: tab.title.clone(),
                url: tab.url.clone(),
                favicon: tab.favicon.clone(),
                group_id: tab.group_id.clone(),
                workflow_id: tab.workflow_id.clone(),
                bookmark_id: tab.bookmark_id.clone(),
                closed_at_ms: now_ms(),
            });
            if mgr.closed_tabs.len() > 50 {
                mgr.closed_tabs.remove(0);
            }
        }

        let closed_in_workflow_view = tab.group_id.is_some()
            && mgr.active_workflow_group_id.as_deref() == tab.group_id.as_deref();

        let mut removed_bm = None;
        if closed_in_workflow_view {
            if let Some(gid) = &tab.group_id {
                if let Some(g) = mgr.groups.iter_mut().find(|g| &g.id == gid) {
                    if g.workflow_id.is_some() {
                        g.dirty = true;
                        if let Some(bid) = &tab.bookmark_id {
                            removed_bm = Some((bid.clone(), tab.url.clone(), gid.clone()));
                        }
                    }
                }
            }
        }

        cleanup_empty_groups_in_mgr(&mut mgr);

        let was_active = mgr.active_tab_id.as_deref() == Some(tab_id);
        let next = if was_active {
            pick_fallback_tab_in_mgr(&mgr, relative_pos)
        } else {
            None
        };
        if was_active {
            mgr.active_tab_id = next.clone();
        }
        let need_new_normal = was_active && next.is_none();

        let cfg = state.config.lock().ok();
        let sync = cfg.as_ref().and_then(|c| {
            if c.tabpaladin_auto_sync_closes && c.is_tabpaladin_connected() {
                Some((c.active_tabpaladin_url(), c.active_tabpaladin_token()))
            } else {
                None
            }
        });
        (tab, closed_in_workflow_view, need_new_normal, next, removed_bm, sync)
    };

    if let Some(tok) = removed.mpv_launch.as_ref().and_then(|s| s.relay_token.clone()) {
        state.relay.unregister_session(&tok);
    }
    if removed.mpv_active || removed.mpv_launch.is_some() {
        state.hdr.restore();
        destroy_mpv_in_background(app);
    }
    close_tab_webview(app, tab_id);
    state.media.clear_tab(tab_id);

    if closed_in_wf_view {
        if let Some(_origin) = state
            .tp_bridge
            .record_closed_tab(tab_id, &webview_label(tab_id))
        {
            let _ = app.emit(
                "tp:bridge-event",
                json!({ "event": "removals.available", "body": {} }),
            );
        }
        if let (Some((bid, url, gid)), Some((tp_url, tp_token))) = (removed_bookmark, sync_info) {
            let app_c = app.clone();
            tauri::async_runtime::spawn(async move {
                let st = app_c.state::<AppState>();
                if st
                    .tabpaladin
                    .remove_bookmark_items(&tp_url, &tp_token, vec![(bid, url)])
                    .await
                    .is_ok()
                {
                    {
                        let mut mgr = st.tabs.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(g) = mgr.groups.iter_mut().find(|g| g.id == gid) {
                            g.dirty = false;
                        }
                    }
                    emit_browser_state(&app_c);
                }
            });
        }
    } else {
        state
            .tp_bridge
            .discard_tab_tracking(tab_id, &webview_label(tab_id));
    }

    if let Some(nid) = next_active {
        let _ = activate_tab_internal(app, &nid);
    } else if need_new_normal_tab {
        let _ = create_tab_internal(app, None, None, false, true, None, true, None);
    } else {
        persist_session_now(app);
        emit_browser_state(app);
    }

    Ok(())
}

// ---------------- Commands ----------------

#[tauri::command]
fn get_browser_state(state: tauri::State<'_, AppState>) -> BrowserStateView {
    build_browser_state_view(&state)
}

#[tauri::command]
fn get_browser_config(state: tauri::State<'_, AppState>) -> BrowserConfig {
    state
        .config
        .lock()
        .map(|c| c.clone())
        .unwrap_or_default()
}

#[tauri::command]
fn set_browser_config(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    patch: Value,
) -> Result<BrowserConfig, String> {
    let updated = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = patch.get("homeLocalUrl").and_then(|v| v.as_str()) {
            cfg.home_local_url = normalize_optional_http_url(v)?;
        }
        if let Some(v) = patch.get("homeHttpsUrl").and_then(|v| v.as_str()) {
            cfg.home_https_url = normalize_optional_http_url(v)?;
        }
        if let Some(v) = patch.get("mode").and_then(|v| v.as_str()) {
            cfg.mode = if v == "https" { "https".into() } else { "local".into() };
        }
        if let Some(v) = patch.get("tabpaladinLocalUrl").and_then(|v| v.as_str()) {
            cfg.tabpaladin_local_url = normalize_optional_http_url(v)?;
        }
        if let Some(v) = patch.get("tabpaladinHttpsUrl").and_then(|v| v.as_str()) {
            cfg.tabpaladin_https_url = normalize_optional_http_url(v)?;
        }
        if let Some(v) = patch.get("tabpaladinAutoSyncCloses").and_then(|v| v.as_bool()) {
            cfg.tabpaladin_auto_sync_closes = v;
        }
        if let Some(v) = patch.get("bitwardenServerUrl").and_then(|v| v.as_str()) {
            cfg.bitwarden_server_url = bitwarden::normalize_bw_server(v);
        }
        if let Some(v) = patch.get("bitwardenAutoLockMinutes").and_then(|v| v.as_u64()) {
            cfg.bitwarden_auto_lock_minutes = v as u32;
        }
        if let Some(v) = patch.get("idleUnloadMinutes").and_then(|v| v.as_u64()) {
            cfg.idle_unload_minutes = v as u32;
        }
        if let Some(v) = patch.get("autoPauseBackground").and_then(|v| v.as_bool()) {
            cfg.auto_pause_background = v;
        }
        if let Some(v) = patch.get("skipLinkLockers").and_then(|v| v.as_bool()) {
            cfg.skip_link_lockers = v;
        }
        if let Some(v) = patch.get("rentryNoNewTabs").and_then(|v| v.as_bool()) {
            cfg.rentry_no_new_tabs = v;
        }
        if let Some(v) = patch.get("idlePauseMinutes").and_then(|v| v.as_u64()) {
            cfg.idle_pause_minutes = v.min(1440) as u32;
        }
        if let Some(v) = patch.get("downloadDir").and_then(|v| v.as_str()) {
            if !v.trim().is_empty() {
                cfg.download_dir = v.trim().to_string();
            }
        }
        if let Some(v) = patch.get("ytdlpPath").and_then(|v| v.as_str()) {
            cfg.ytdlp_path = v.trim().to_string();
        }
        if let Some(v) = patch.get("searchEngine").and_then(|v| v.as_str()) {
            if !v.trim().is_empty() {
                cfg.search_engine = v.trim().to_string();
            }
        }
        save_config(&state.config_path, &cfg)?;
        cfg.clone()
    };
    if !updated.auto_pause_background {
        // Switched off: give every held tab its sound back.
        let held: Vec<String> = {
            let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            mgr.tabs.iter().filter(|t| t.auto_paused).map(|t| t.id.clone()).collect()
        };
        for id in held {
            apply_media_hold(&app, &id, "resume", true);
        }
    }
    emit_browser_state(&app);
    Ok(updated)
}

#[tauri::command]
fn get_server_config(state: tauri::State<'_, AppState>) -> Result<ServerConfigCompat, String> {
    let guard = state
        .config
        .lock()
        .map_err(|_| "Config lock poisoned".to_string())?;
    Ok(guard.compat_server_config())
}

#[tauri::command]
fn set_server_config(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    local_url: String,
    https_url: String,
    mode: String,
    _navigate: Option<bool>,
) -> Result<ServerConfigCompat, String> {
    let clean_local = normalize_optional_http_url(&local_url)?;
    let clean_https = normalize_optional_http_url(&https_url)?;
    let updated = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.home_local_url = clean_local;
        cfg.home_https_url = clean_https;
        cfg.mode = if mode == "https" { "https".into() } else { "local".into() };
        save_config(&state.config_path, &cfg)?;
        cfg.compat_server_config()
    };
    emit_browser_state(&app);
    Ok(updated)
}

#[tauri::command]
async fn switch_connection_mode(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    mode: Option<String>,
) -> Result<ServerConfigCompat, String> {
    if config::PUBLIC {
        return Err("Not in this edition of Vesper.".to_string());
    }
    {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        if !cfg.is_home_connected() {
            return Ok(cfg.compat_server_config());
        }
    }
    state.hdr.restore();
    let (compat, active_tab_id, next_url) = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        let next_mode = match mode.as_deref() {
            Some("local") => "local",
            Some("https") => "https",
            _ => {
                if cfg.mode == "https" {
                    "local"
                } else {
                    "https"
                }
            }
        };
        cfg.mode = next_mode.to_string();
        save_config(&state.config_path, &cfg)?;

        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let active_id = mgr.active_tab_id.clone();
        let cur_url = active_id
            .as_deref()
            .and_then(|id| mgr.find_tab(id))
            .map(|t| t.url.clone());
        let dest = switch_destination_if_home_app(cur_url.as_deref(), &cfg, next_mode);
        (cfg.compat_server_config(), active_id, dest)
    };

    if let (Some(tid), Some(dest)) = (active_tab_id, next_url) {
        let _ = navigate_tab_internal(&app, &tid, &dest);
    }
    if let Some(tp_wv) = app.get_webview("tp-panel") {
        let tp_url = state
            .config
            .lock()
            .map(|c| c.active_tabpaladin_url())
            .unwrap_or_default();
        if let Ok(parsed) = url::Url::parse(&tp_url) {
            let _ = tp_wv.navigate(parsed);
        }
    }
    emit_browser_state(&app);
    Ok(compat)
}

#[tauri::command]
async fn go_home(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<(), String> {
    state.hdr.restore();
    let dest = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        // Home, for the edition that has none, is the built-in TabPaladin.
        let tp = if config::PUBLIC { cfg.active_tabpaladin_url() } else { String::new() };
        if cfg.is_home_connected() {
            cfg.active_home_url()
        } else if !tp.is_empty() {
            format!("{tp}/")
        } else {
            internal_newtab_url()
        }
    };
    let active_id = state.tabs.lock().unwrap_or_else(|e| e.into_inner()).active_tab_id.clone();
    if let Some(tid) = active_id {
        navigate_tab_internal(&app, &tid, &dest)?;
    } else {
        create_and_maybe_activate_tab(&app, Some(dest), None, false, None)?;
    }
    Ok(())
}

fn parse_home_apps_from_state(
    body: &Value,
    home_local_url: &str,
    home_https_url: &str,
) -> Vec<HomeAppEntry> {
    let mut apps = Vec::new();
    if let Some(arr) = body.get("apps").and_then(|v| v.as_array()) {
        for entry in arr {
            if entry.get("hidden").and_then(|v| v.as_bool()).unwrap_or(false) {
                continue;
            }
            let Some(id) = entry.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()) else {
                continue;
            };
            let name = entry
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(&id)
                .to_string();
            let raw_url = entry
                .get("url")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| s.starts_with("http://") || s.starts_with("https://"));
            let raw_local = entry
                .get("local")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| s.starts_with("http://") || s.starts_with("https://"));
            if raw_url.is_none() && raw_local.is_none() {
                continue;
            }

            let public_url = raw_url
                .as_ref()
                .filter(|u| u.starts_with("https://"))
                .cloned();
            let local_url = raw_local.clone().or_else(|| {
                raw_url
                    .as_ref()
                    .filter(|u| u.starts_with("http://"))
                    .cloned()
            });
            let port = local_url
                .as_deref()
                .or(raw_url.as_deref())
                .and_then(|u| url::Url::parse(u).ok())
                .and_then(|u| u.port_or_known_default())
                .or_else(|| entry.get("port").and_then(|v| v.as_u64()).map(|p| p as u16))
                .unwrap_or(0);
            let lan_only = entry
                .get("lanOnly")
                .and_then(|v| v.as_bool())
                .unwrap_or(public_url.is_none());
            let blur = entry
                .get("blur")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            apps.push(HomeAppEntry {
                id,
                name,
                port,
                local_url,
                public_url,
                lan_only,
                blur,
            });
        }
    }

    if !apps.iter().any(|a| a.id == "home") {
        let local_opt = (!home_local_url.trim().is_empty()).then(|| home_local_url.to_string());
        let https_opt = (!home_https_url.trim().is_empty()).then(|| home_https_url.to_string());
        let port = local_opt
            .as_deref()
            .and_then(|u| url::Url::parse(u).ok())
            .and_then(|u| u.port_or_known_default())
            .unwrap_or(4800);
        apps.insert(
            0,
            HomeAppEntry {
                id: "home".to_string(),
                name: "Home".to_string(),
                port,
                local_url: local_opt,
                public_url: https_opt,
                lan_only: home_https_url.trim().is_empty(),
                blur: false,
            },
        );
    }

    apps
}

fn extract_home_sid_from_headers(headers: &reqwest::header::HeaderMap) -> Option<String> {
    for val in headers.get_all(reqwest::header::SET_COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        let first = raw.split(';').next().unwrap_or("").trim();
        if let Some(tok) = first.strip_prefix("home_sid=") {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn populate_tabpaladin_urls_from_apps(cfg: &mut BrowserConfig) {
    let tp_entry = cfg.apps.iter().find(|a| a.id == "tabpaladin");
    let tp_port = tp_entry.map(|a| a.port).filter(|&p| p > 0).unwrap_or(18921);

    if cfg.tabpaladin_local_url.trim().is_empty() {
        if let Some(u) = tp_entry.and_then(|a| a.local_url.clone()).filter(|u| !u.trim().is_empty()) {
            cfg.tabpaladin_local_url = u;
        } else if let Ok(local_home) = url::Url::parse(cfg.home_local_url.trim()) {
            if let Some(host) = local_home.host_str() {
                cfg.tabpaladin_local_url = format!("http://{host}:{tp_port}");
            }
        }
    }

    if cfg.tabpaladin_https_url.trim().is_empty() {
        if let Some(u) = tp_entry.and_then(|a| a.public_url.clone()).filter(|u| !u.trim().is_empty()) {
            cfg.tabpaladin_https_url = u;
        } else {
            #[cfg(feature = "personal")]
            {
                cfg.tabpaladin_https_url = personal::TABPALADIN_HTTPS_FALLBACK.to_string();
            }
        }
    }
}

fn find_home_sid_from_webviews(app: &AppHandle, cfg: &BrowserConfig) -> Option<String> {
    if !cfg.home_session_token.trim().is_empty() {
        return Some(cfg.home_session_token.trim().to_string());
    }

    let mut urls: Vec<String> = Vec::new();
    for raw in [
        &cfg.home_https_url,
        &cfg.home_local_url,
        &cfg.tabpaladin_https_url,
        &cfg.tabpaladin_local_url,
    ] {
        let t = raw.trim();
        if !t.is_empty() && !urls.iter().any(|x| x == t) {
            urls.push(t.to_string());
        }
    }

    let webview = app
        .get_webview("chrome")
        .or_else(|| app.get_webview("sidebar"))
        .or_else(|| app.webviews().into_values().next());
    let Some(wv) = webview else {
        return None;
    };

    for raw in urls {
        if let Ok(parsed) = tauri::Url::parse(&raw) {
            if let Ok(list) = wv.cookies_for_url(parsed) {
                for c in list {
                    if c.name() == "home_sid" && !c.value().trim().is_empty() {
                        return Some(c.value().to_string());
                    }
                }
            }
        }
    }

    if let Ok(all) = wv.cookies() {
        for c in all {
            if c.name() == "home_sid" && !c.value().trim().is_empty() {
                return Some(c.value().to_string());
            }
        }
    }

    None
}

async fn connect_tabpaladin_via_home_inner(
    app: &AppHandle,
    state: &AppState,
    explicit_home_sid: Option<String>,
    local_url: Option<String>,
    https_url: Option<String>,
) -> Result<TabPaladinSnapshot, String> {
    if config::PUBLIC {
        return Err("Not in this edition of Vesper.".to_string());
    }
    let (candidates, cfg_snapshot) = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(u) = local_url {
            cfg.tabpaladin_local_url = normalize_optional_http_url(&u)?;
        }
        if let Some(u) = https_url {
            cfg.tabpaladin_https_url = normalize_optional_http_url(&u)?;
        }
        populate_tabpaladin_urls_from_apps(&mut cfg);
        let urls = tabpaladin_candidate_urls(&cfg);
        if urls.is_empty() {
            return Err("Enter a TabPaladin Local URL or HTTPS URL first.".to_string());
        }
        save_config(&state.config_path, &cfg)?;
        (urls, cfg.clone())
    };

    let Some(home_sid) = explicit_home_sid
        .filter(|s| !s.trim().is_empty())
        .or_else(|| find_home_sid_from_webviews(app, &cfg_snapshot))
    else {
        return Err("No active Home session cookie found. Sign out and back into Home in Settings (or sign in on your Home tab) first.".to_string());
    };

    let mut used_url = String::new();
    let mut token = None;
    let mut last_err = String::from("Failed to reach TabPaladin.");
    for url in candidates {
        match state.tabpaladin.login_via_home(&url, &home_sid).await {
            Ok(tok) => {
                used_url = url;
                token = Some(tok);
                break;
            }
            Err(err) if err.starts_with("Failed to reach TabPaladin:") => {
                last_err = err;
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    let Some(token) = token else {
        return Err(last_err);
    };

    {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.tabpaladin_token = token.clone();
        if cfg.home_session_token.trim().is_empty() {
            cfg.home_session_token = home_sid;
        }
        save_config(&state.config_path, &cfg)?;
    }
    let snap = state.tabpaladin.snapshot(&used_url, &token);
    let _ = app.emit("tabpaladin:updated", &snap);
    emit_browser_state(app);
    Ok(snap)
}

#[tauri::command]
async fn home_login(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    local_url: String,
    https_url: String,
    username: String,
    password: String,
) -> Result<BrowserConfig, String> {
    if config::PUBLIC {
        return Err("Not in this edition of Vesper.".to_string());
    }
    let clean_local = normalize_optional_http_url(&local_url)?;
    let clean_https = normalize_optional_http_url(&https_url)?;
    if clean_local.is_empty() && clean_https.is_empty() {
        return Err("Enter at least a Home Local URL or HTTPS URL.".to_string());
    }
    let clean_user = username.trim().to_string();
    if clean_user.is_empty() || password.is_empty() {
        return Err("Enter your Home username and password.".to_string());
    }

    let prefer_https = state
        .config
        .lock()
        .map(|c| c.mode == "https")
        .unwrap_or(false);
    let mut candidates: Vec<(bool, String)> = Vec::new();
    if prefer_https {
        if !clean_https.is_empty() {
            candidates.push((true, clean_https.clone()));
        }
        if !clean_local.is_empty() {
            candidates.push((false, clean_local.clone()));
        }
    } else {
        if !clean_local.is_empty() {
            candidates.push((false, clean_local.clone()));
        }
        if !clean_https.is_empty() {
            candidates.push((true, clean_https.clone()));
        }
    }

    let client = reqwest::Client::builder()
        .cookie_store(true)
        .timeout(std::time::Duration::from_secs(12))
        .build()
        .map_err(|e| format!("Failed to initialize HTTP client: {e}"))?;

    let mut last_err = String::from("Failed to reach Home server.");
    for (is_https, base) in candidates {
        let login_url = format!("{}/auth/login", base.trim_end_matches('/'));
        let resp = match client
            .post(&login_url)
            .json(&json!({ "name": clean_user, "password": password }))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("Failed to reach Home ({base}): {e}");
                continue;
            }
        };

        let status = resp.status();
        let extracted_sid = extract_home_sid_from_headers(resp.headers());
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        let ok_flag = body.get("ok").and_then(|v| v.as_bool()).unwrap_or(false)
            || body.get("user").is_some();
        if !status.is_success() || !ok_flag {
            let msg = body
                .get("error")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("Home sign in failed ({status})"));
            return Err(msg);
        }

        let resolved_user = body
            .get("user")
            .and_then(|u| u.get("name"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| clean_user.clone());

        let state_url = format!("{}/api/state", base.trim_end_matches('/'));
        let fetched_apps = match client.get(&state_url).send().await {
            Ok(sr) if sr.status().is_success() => sr
                .json::<Value>()
                .await
                .ok()
                .map(|v| parse_home_apps_from_state(&v, &clean_local, &clean_https))
                .unwrap_or_default(),
            _ => Vec::new(),
        };

        let updated = {
            let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
            cfg.home_logged_in = true;
            cfg.home_username = resolved_user;
            cfg.home_session_token = extracted_sid.clone().unwrap_or_default();
            cfg.home_local_url = clean_local;
            cfg.home_https_url = clean_https;
            cfg.mode = if is_https { "https" } else { "local" }.to_string();
            if !fetched_apps.is_empty() {
                cfg.apps = fetched_apps;
            } else if cfg.apps.is_empty() {
                cfg.apps = default_apps();
            }
            populate_tabpaladin_urls_from_apps(&mut cfg);
            save_config(&state.config_path, &cfg)?;
            cfg.clone()
        };

        emit_browser_state(&app);
        let _ = connect_tabpaladin_via_home_inner(&app, &state, extracted_sid, None, None).await;
        let latest = state
            .config
            .lock()
            .map(|g| g.clone())
            .unwrap_or(updated);
        return Ok(latest);
    }

    Err(last_err)
}

#[tauri::command]
async fn home_logout(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<BrowserConfig, String> {
    let updated = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.home_logged_in = false;
        cfg.home_username.clear();
        cfg.home_session_token.clear();
        cfg.apps.clear();
        save_config(&state.config_path, &cfg)?;
        cfg.clone()
    };
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if mgr.sidebar_panel == "apps" {
            mgr.sidebar_panel = "settings".to_string();
        }
    }
    emit_browser_state(&app);
    Ok(updated)
}

fn resolve_input_to_url(raw: &str, search_template: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "home://newtab" {
        return internal_newtab_url();
    }
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("file://")
    {
        return trimmed.to_string();
    }
    if trimmed.contains(' ') {
        return search_template.replace("%s", &url::form_urlencoded::byte_serialize(trimmed.as_bytes()).collect::<String>());
    }
    if trimmed.starts_with("localhost")
        || trimmed.starts_with("127.")
        || trimmed.starts_with("192.168.")
        || trimmed.starts_with("10.")
    {
        return format!("http://{trimmed}");
    }
    if trimmed.contains('.') {
        return format!("https://{trimmed}");
    }
    search_template.replace("%s", &url::form_urlencoded::byte_serialize(trimmed.as_bytes()).collect::<String>())
}

fn navigate_tab_internal(app: &AppHandle, tab_id: &str, input: &str) -> Result<(), String> {
    let state = app.state::<AppState>();
    let search = state
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .search_engine
        .clone();
    let final_url = resolve_input_to_url(input, &search);
    let parsed = url::Url::parse(&final_url).map_err(|e| format!("Invalid URL: {e}"))?;

    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = mgr.find_tab_mut(tab_id) {
            t.url = final_url.clone();
            t.loading = true;
            t.mpv_active = false;
            t.mpv_launch = None;
            if t.workflow_id.is_some() && url_allowed(&final_url) {
                t.pending_workflow_sync = true;
            }
        }
    }
    state.media.clear_tab(tab_id);
    emit_media(app, tab_id);

    let label = webview_label(tab_id);
    if let Some(wv) = app.get_webview(&label) {
        set_webview_transparent(&wv, false);
        wv.navigate(parsed)
            .map_err(|e| format!("Failed to navigate tab: {e}"))?;
        let _ = wv.set_focus();
    } else {
        activate_tab_internal(app, tab_id)?;
    }
    relayout(app);
    spawn_favicon_fetch(app.clone(), tab_id.to_string(), final_url);
    emit_browser_state(app);
    Ok(())
}

#[tauri::command]
async fn create_tab(
    app: AppHandle,
    url: Option<String>,
    group_id: Option<String>,
    lazy: Option<bool>,
    activate: Option<bool>,
    force_ungrouped: Option<bool>,
) -> Result<Tab, String> {
    let is_lazy = lazy.unwrap_or(false);
    let want_activate = activate.unwrap_or(!is_lazy);
    create_tab_internal(
        &app,
        url,
        group_id,
        is_lazy,
        want_activate,
        None,
        force_ungrouped.unwrap_or(false),
        None,
    )
}

#[tauri::command]
async fn activate_tab(app: AppHandle, tab_id: String) -> Result<BrowserStateView, String> {
    activate_tab_internal(&app, &tab_id)
}

#[tauri::command]
async fn close_tab(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tab_id: Option<String>,
) -> Result<(), String> {
    let target = tab_id.or_else(|| state.tabs.lock().unwrap_or_else(|e| e.into_inner()).active_tab_id.clone());
    if let Some(tid) = target {
        close_tab_internal(&app, &tid)?;
        // A split group may now need its next tab in the freed pane.
        sync_visible(&app);
    }
    Ok(())
}

#[tauri::command]
async fn unload_tab(app: AppHandle, tab_id: String) -> Result<(), String> {
    unload_tab_internal(&app, &tab_id)
}

#[tauri::command]
async fn reload_tab(app: AppHandle, state: tauri::State<'_, AppState>, tab_id: Option<String>) -> Result<(), String> {
    let target = tab_id.or_else(|| state.tabs.lock().unwrap_or_else(|e| e.into_inner()).active_tab_id.clone());
    if let Some(tid) = target {
        if let Some(wv) = app.get_webview(&webview_label(&tid)) {
            let _ = wv.eval("window.location.reload()");
        } else {
            activate_tab_internal(&app, &tid)?;
        }
    }
    Ok(())
}

#[tauri::command]
async fn navigate_tab(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tab_id: Option<String>,
    url: String,
) -> Result<(), String> {
    let target = tab_id.or_else(|| state.tabs.lock().unwrap_or_else(|e| e.into_inner()).active_tab_id.clone());
    if let Some(tid) = target {
        navigate_tab_internal(&app, &tid, &url)?;
    } else {
        create_and_maybe_activate_tab(&app, Some(url), None, false, None)?;
    }
    Ok(())
}

#[tauri::command]
async fn go_back(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<(), String> {
    let tid = state.tabs.lock().unwrap_or_else(|e| e.into_inner()).active_tab_id.clone();
    if let Some(tid) = tid {
        if let Some(wv) = app.get_webview(&webview_label(&tid)) {
            let _ = wv.eval("window.history.back()");
        }
    }
    Ok(())
}

#[tauri::command]
async fn go_forward(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<(), String> {
    let tid = state.tabs.lock().unwrap_or_else(|e| e.into_inner()).active_tab_id.clone();
    if let Some(tid) = tid {
        if let Some(wv) = app.get_webview(&webview_label(&tid)) {
            let _ = wv.eval("window.history.forward()");
        }
    }
    Ok(())
}

#[tauri::command]
fn pin_tab(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tab_id: String,
    pinned: Option<bool>,
) -> Result<(), String> {
    // "Pinned" is the keep-playing zone: never sleeps, never auto-pauses.
    let (now_pinned, held, is_active, sleeping) = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let active = mgr.active_tab_id.as_deref() == Some(tab_id.as_str());
        let tab = mgr
            .find_tab_mut(&tab_id)
            .ok_or_else(|| "Tab not found".to_string())?;
        tab.pinned = pinned.unwrap_or(!tab.pinned);
        (tab.pinned, tab.auto_paused, active, tab.sleeping)
    };
    if now_pinned && held {
        apply_media_hold(&app, &tab_id, "resume", true);
    } else if !now_pinned && !held && !is_active && !sleeping && auto_pause_enabled(&app) {
        apply_media_hold(&app, &tab_id, "pause", true);
    }
    persist_session_now(&app);
    emit_browser_state(&app);
    Ok(())
}

#[tauri::command]
async fn duplicate_tab(app: AppHandle, state: tauri::State<'_, AppState>, tab_id: String) -> Result<Tab, String> {
    let (url, group_id) = {
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let t = mgr
            .find_tab(&tab_id)
            .ok_or_else(|| "Tab not found".to_string())?;
        (t.url.clone(), t.group_id.clone())
    };
    create_and_maybe_activate_tab(&app, Some(url), group_id, false, None)
}

#[tauri::command]
async fn reopen_closed_tab(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<Option<Tab>, String> {
    let closed = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.closed_tabs.pop()
    };
    let Some(c) = closed else {
        return Ok(None);
    };
    let tab = create_and_maybe_activate_tab(&app, Some(c.url), c.group_id, false, Some(c.title))?;
    Ok(Some(tab))
}

// Async: this can wake a sleeping tab, and creating a webview from a
// blocking command freezes the app on Windows.
#[tauri::command]
async fn create_group(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    title: String,
    color: Option<String>,
    tab_ids: Option<Vec<String>>,
    layout: Option<String>,
) -> Result<TabGroup, String> {
    let g = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let mut g = mgr.create_group_record(title, color, None, None);
        if let Some(ids) = tab_ids {
            for t in &mut mgr.tabs {
                if ids.contains(&t.id) {
                    t.group_id = Some(g.id.clone());
                }
            }
        }
        if let Some(l) = layout {
            apply_preset(&mut mgr, &g.id, Some(l));
            if let Some(stored) = mgr.groups.iter().find(|x| x.id == g.id) {
                g = stored.clone();
            }
        }
        g
    };
    sync_visible(&app);
    persist_session_now(&app);
    emit_browser_state(&app);
    Ok(g)
}

/// Build a group's view from a ready-made arrangement of its first tabs,
/// or clear it (None).
fn apply_preset(mgr: &mut TabManager, group_id: &str, layout: Option<String>) {
    let ids: Vec<String> = mgr
        .tabs
        .iter()
        .filter(|t| t.group_id.as_deref() == Some(group_id) && !t.mpv_active && t.mpv_launch.is_none())
        .map(|t| t.id.clone())
        .collect();
    let view = layout.as_deref().and_then(|l| SplitNode::preset(l, &ids));
    if let Some(g) = mgr.groups.iter_mut().find(|g| g.id == group_id) {
        g.layout = if view.is_some() { layout } else { None };
        g.view = view;
    }
}

/// Arrange a group's first tabs as "cols2", "rows2", "main-side" or
/// "grid4"; nothing separates the view (one tab at a time).
#[tauri::command]
async fn set_group_layout(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    group_id: String,
    layout: Option<String>,
) -> Result<(), String> {
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if !mgr.groups.iter().any(|g| g.id == group_id) {
            return Err("Group not found".to_string());
        }
        apply_preset(&mut mgr, &group_id, layout);
    }
    sync_visible(&app);
    persist_session_now(&app);
    emit_browser_state(&app);
    Ok(())
}

/// Snap a tab next to another one: the target's pane is split and the tab
/// takes the given side ("left", "right", "top", "bottom"). A loose target
/// gets a new group to hold the view.
#[tauri::command]
async fn split_drop(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tab_id: String,
    target_tab_id: String,
    side: String,
) -> Result<(), String> {
    if tab_id == target_tab_id {
        return Ok(());
    }
    // Dropped on a free space of the view on screen: the tab fills it.
    if let Some(n) = target_tab_id.strip_prefix("slot-").and_then(|n| n.parse::<usize>().ok()) {
        {
            let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            let gid = mgr
                .active_tab_id
                .clone()
                .and_then(|id| mgr.find_tab(&id).and_then(|t| t.group_id.clone()))
                .ok_or_else(|| "No split view on screen".to_string())?;
            for g in &mut mgr.groups {
                if let Some(v) = g.view.take() {
                    g.view = v.without(&tab_id).filter(|v| v.cell_count() >= 2 && !v.leaf_ids().is_empty());
                }
            }
            let wf_of_group = mgr.groups.iter().find(|g| g.id == gid).and_then(|g| g.workflow_id.clone());
            if let Some(t) = mgr.find_tab_mut(&tab_id) {
                if t.pinned {
                    return Err("Keep-playing tabs cannot be part of a split view.".to_string());
                }
                t.group_id = Some(gid.clone());
                t.workflow_id = wf_of_group;
            }
            if let Some(v) = mgr.groups.iter_mut().find(|g| g.id == gid).and_then(|g| g.view.as_mut()) {
                v.fill_slot(n, &tab_id);
            }
            cleanup_empty_groups_in_mgr(&mut mgr);
        }
        let _ = activate_tab_internal(&app, &tab_id);
        sync_visible(&app);
        persist_session_now(&app);
        emit_browser_state(&app);
        return Ok(());
    }
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let target = mgr.find_tab(&target_tab_id).cloned().ok_or_else(|| "Target tab not found".to_string())?;
        let dragged = mgr.find_tab(&tab_id).cloned().ok_or_else(|| "Tab not found".to_string())?;
        if target.pinned || dragged.pinned {
            return Err("Keep-playing tabs cannot be part of a split view.".to_string());
        }
        let is_wf = |mgr: &TabManager, gid: &Option<String>| {
            gid.as_ref()
                .and_then(|g| mgr.groups.iter().find(|x| &x.id == g))
                .map(|g| g.workflow_id.is_some())
                .unwrap_or(false)
        };
        // A tab leaving a workflow for another group's view: both change.
        let _ = &is_wf;
        let gid = match target.group_id.clone() {
            Some(g) => g,
            None => {
                let n = mgr.groups.len() + 1;
                let g = mgr.create_group_record(format!("Split {n}"), None, None, None);
                if let Some(t) = mgr.find_tab_mut(&target_tab_id) {
                    t.group_id = Some(g.id.clone());
                }
                g.id
            }
        };
        // Take the tab out of whatever view it was in, then move it over.
        for g in &mut mgr.groups {
            if let Some(v) = g.view.take() {
                g.view = v.without(&tab_id).filter(|v| v.cell_count() >= 2 && !v.leaf_ids().is_empty());
            }
        }
        let (wf_of_group, old_gid) = (
            mgr.groups.iter().find(|g| g.id == gid).and_then(|g| g.workflow_id.clone()),
            dragged.group_id.clone(),
        );
        if let Some(t) = mgr.find_tab_mut(&tab_id) {
            t.group_id = Some(gid.clone());
            t.workflow_id = wf_of_group.clone();
        }
        if old_gid.as_deref() != Some(gid.as_str()) {
            for g in &mut mgr.groups {
                if g.workflow_id.is_some() && (g.id == gid || Some(&g.id) == old_gid.as_ref()) {
                    g.dirty = true;
                }
            }
        }
        // Keep the group's tabs together in the bar: place it by the target.
        if let Some(from) = mgr.tabs.iter().position(|t| t.id == tab_id) {
            let moved = mgr.tabs.remove(from);
            let at = mgr.tabs.iter().position(|t| t.id == target_tab_id).unwrap_or(mgr.tabs.len().saturating_sub(1));
            let before = side == "left" || side == "top";
            mgr.tabs.insert(if before { at } else { at + 1 }, moved);
        }
        if let Some(g) = mgr.groups.iter_mut().find(|g| g.id == gid) {
            let mut view = g
                .view
                .take()
                .filter(|v| v.contains(&target_tab_id))
                .unwrap_or_else(|| SplitNode::leaf(&target_tab_id));
            view.insert_at(&target_tab_id, &tab_id, &side);
            g.view = Some(view);
            g.layout = Some("custom".to_string());
            g.collapsed = false;
        }
        cleanup_empty_groups_in_mgr(&mut mgr);
    }
    let _ = activate_tab_internal(&app, &tab_id);
    sync_visible(&app);
    persist_session_now(&app);
    emit_browser_state(&app);
    Ok(())
}

/// Take one tab out of its split view (it stays in the group unless
/// `ungroup`), or with no tab given, separate the whole view of a group.
#[tauri::command]
async fn view_remove(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tab_id: Option<String>,
    group_id: Option<String>,
    ungroup: Option<bool>,
) -> Result<(), String> {
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = &tab_id {
            for g in &mut mgr.groups {
                if let Some(v) = g.view.take() {
                    g.view = v.without(id).filter(|v| v.cell_count() >= 2 && !v.leaf_ids().is_empty());
                    if g.view.is_none() {
                        g.layout = None;
                    }
                }
            }
            if ungroup.unwrap_or(false) {
                if let Some(t) = mgr.find_tab_mut(id) {
                    t.group_id = None;
                    t.workflow_id = None;
                }
                cleanup_empty_groups_in_mgr(&mut mgr);
            }
        } else if let Some(gid) = &group_id {
            if let Some(g) = mgr.groups.iter_mut().find(|g| &g.id == gid) {
                g.view = None;
                g.layout = None;
            }
        }
    }
    sync_visible(&app);
    persist_session_now(&app);
    emit_browser_state(&app);
    Ok(())
}

/// Asked by a page: is this tab a pane of the split view on screen?
#[tauri::command]
fn pane_in_view(webview: tauri::Webview, state: tauri::State<'_, AppState>) -> u32 {
    // 0: not a pane of the view on screen; otherwise how many tabs the pane holds.
    let Some(id) = webview.label().strip_prefix("tab_") else {
        return 0;
    };
    let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
    let (ids, view) = visible_tabs(&mgr);
    match view {
        Some(mut v) if ids.iter().any(|t| t == id) => v.pane_tabs(id).len().max(1) as u32,
        _ => 0,
    }
}

/// The pane's own button: take this tab out of the split view.
#[tauri::command]
async fn pane_split_off(app: AppHandle, webview: tauri::Webview) -> Result<(), String> {
    let Some(id) = webview.label().strip_prefix("tab_").map(|s| s.to_string()) else {
        return Ok(());
    };
    let state = app.state::<AppState>();
    view_remove(app.clone(), state, Some(id), None, None).await
}

/// Build menu entries from `[{id,label,enabled?} | {label,items:[..]} | "sep"]`.
fn build_menu_items(
    app: &AppHandle,
    items: &[Value],
) -> Result<Vec<Box<dyn tauri::menu::IsMenuItem<tauri::Wry>>>, String> {
    use tauri::menu::{IsMenuItem, MenuItem, PredefinedMenuItem, Submenu};
    let mut out: Vec<Box<dyn IsMenuItem<tauri::Wry>>> = Vec::new();
    for it in items {
        if it.is_string() {
            out.push(Box::new(PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?));
            continue;
        }
        let label = it["label"].as_str().unwrap_or("");
        if let Some(children) = it["items"].as_array() {
            let kids = build_menu_items(app, children)?;
            let refs: Vec<&dyn IsMenuItem<tauri::Wry>> = kids.iter().map(|b| b.as_ref()).collect();
            out.push(Box::new(
                Submenu::with_items(app, label, true, &refs).map_err(|e| e.to_string())?,
            ));
        } else {
            let id = it["id"].as_str().unwrap_or("ctx:none").to_string();
            let enabled = it["enabled"].as_bool().unwrap_or(true);
            out.push(Box::new(
                MenuItem::with_id(app, id, label, enabled, None::<&str>).map_err(|e| e.to_string())?,
            ));
        }
    }
    Ok(out)
}

/// The right-click menu of a tab, group or site chip, opened at the mouse.
/// The choice comes back to the tab bar as a `ctx-menu:choice` event.
#[tauri::command]
async fn show_context_menu(app: AppHandle, items: Vec<Value>) -> Result<(), String> {
    use tauri::menu::{ContextMenu, IsMenuItem, Menu};
    let built = build_menu_items(&app, &items)?;
    let refs: Vec<&dyn IsMenuItem<tauri::Wry>> = built.iter().map(|b| b.as_ref()).collect();
    let menu = Menu::with_items(&app, &refs).map_err(|e| e.to_string())?;
    let win = app.get_window("main").ok_or_else(|| "No main window".to_string())?;
    menu.popup(win).map_err(|e| e.to_string())
}

/// The toolbar button in a split view: thick borders you can grab, or hairlines.
#[tauri::command]
fn toggle_split_borders(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<bool, String> {
    let thin = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.split_thin_borders = !cfg.split_thin_borders;
        save_config(&state.config_path, &cfg)?;
        cfg.split_thin_borders
    };
    relayout(&app);
    Ok(thin)
}

/// Ctrl+click on a divider: equal sizes for its row or column; with Shift,
/// for the whole view.
#[tauri::command]
fn split_equalize(app: AppHandle, path: String, all: bool) {
    // "turn:<path>" from a test or shortcut turns that split instead.
    if let Some(p) = path.strip_prefix("turn:") {
        handle_split_menu(&app, &format!("split-turn:{p}"));
        return;
    }
    let id = if all { "split-eqall".to_string() } else { format!("split-eqrun:{path}") };
    handle_split_menu(&app, &id);
}

/// The pane's own menu (the "..." beside Split off): lock its size, make it
/// the same size as another pane, or take it out.
#[tauri::command]
async fn pane_menu(app: AppHandle, webview: tauri::Webview) -> Result<(), String> {
    let Some(id) = webview.label().strip_prefix("tab_").map(|s| s.to_string()) else {
        return Ok(());
    };
    let items: Vec<Value> = {
        let state = app.state::<AppState>();
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let (ids, view) = visible_tabs(&mgr);
        let Some(view) = view else {
            return Ok(());
        };
        let others = |axis: &str| -> Vec<Value> {
            ids.iter()
                .filter(|t| **t != id)
                .map(|t| {
                    let title = mgr.find_tab(t).map(|x| x.title.clone()).unwrap_or_default();
                    let short: String = title.chars().take(44).collect();
                    json!({ "id": format!("pane-match{axis}:{id}:{t}"), "label": short })
                })
                .collect()
        };
        let (others_w, others_h) = (others("h"), others("v"));
        let mobile = mgr.find_tab(&id).map(|t| t.mobile).unwrap_or(false);
        vec![
            json!({ "id": format!("pane-copy:{id}"), "label": "Copy address" }),
            json!("sep"),
            json!({ "id": format!("pane-lock:{id}"), "label": if view.locked(&id) { "Unlock this pane's size" } else { "Lock this pane's size" } }),
            json!({ "label": "Same width as", "items": others_w }),
            json!({ "label": "Same height as", "items": others_h }),
            json!("sep"),
            json!({ "id": format!("pane-mobile:{id}"), "label": if mobile { "Show the desktop page" } else { "Show the mobile page" } }),
            json!({ "id": format!("pane-off:{id}"), "label": "Split off" }),
        ]
    };
    show_context_menu(app, items).await
}

/// Panes picked with Ctrl+click, in the order they were picked.
static PANE_SELECTION: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn show_pane_selection(app: &AppHandle, visible: &[String], selected: &[String]) {
    for id in visible {
        if let Some(wv) = app.get_webview(&format!("tab_{id}")) {
            let n = selected.iter().position(|s| s == id).map(|i| i + 1).unwrap_or(0);
            let _ = wv.eval(format!("window.__vesperSel && window.__vesperSel({n})"));
        }
    }
}

fn clear_pane_selection(app: &AppHandle) {
    let had = {
        let mut sel = PANE_SELECTION.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *sel)
    };
    if !had.is_empty() {
        show_pane_selection(app, &had, &[]);
    }
}

/// Ctrl+click in a pane picks it (again: lets it go). With two or more
/// picked, a menu offers what can be done with them together.
#[tauri::command]
async fn pane_select(app: AppHandle, webview: tauri::Webview, clear: Option<bool>) -> Result<(), String> {
    if clear.unwrap_or(false) {
        clear_pane_selection(&app);
        return Ok(());
    }
    let Some(id) = webview.label().strip_prefix("tab_").map(|s| s.to_string()) else {
        return Ok(());
    };
    let (visible, selected) = {
        let state = app.state::<AppState>();
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let (visible, view) = visible_tabs(&mgr);
        if view.is_none() || !visible.contains(&id) {
            return Ok(());
        }
        let mut sel = PANE_SELECTION.lock().unwrap_or_else(|e| e.into_inner());
        sel.retain(|s| visible.contains(s));
        if let Some(i) = sel.iter().position(|s| *s == id) {
            sel.remove(i);
        } else {
            sel.push(id);
        }
        (visible, sel.clone())
    };
    show_pane_selection(&app, &visible, &selected);
    if selected.len() < 2 {
        return Ok(());
    }
    let n = selected.len();
    let models = |axis: &str| -> Vec<Value> {
        let state = app.state::<AppState>();
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        selected
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let title: String =
                    mgr.find_tab(t).map(|x| x.title.clone()).unwrap_or_default().chars().take(40).collect();
                json!({ "id": format!("pane-sel-{axis}:{t}"), "label": format!("Pane {} · {title}", i + 1) })
            })
            .collect()
    };
    let mut items = vec![
        json!({ "label": "Same width as", "items": models("w") }),
        json!({ "label": "Same height as", "items": models("h") }),
    ];
    if n == 2 {
        items.push(json!({ "id": "pane-sel-swap", "label": "Swap the 2 picked panes" }));
    }
    items.push(json!({ "id": "pane-sel-lock", "label": format!("Lock the size of the {n} picked panes") }));
    items.push(json!({ "id": "pane-sel-unlock", "label": "Unlock them" }));
    items.push(json!("sep"));
    items.push(json!({ "id": "pane-sel-clear", "label": "Clear the selection" }));
    show_context_menu(app, items).await
}

/// The list button in a pane's top left corner: the tabs stacked in it.
#[tauri::command]
async fn pane_stack_menu(app: AppHandle, webview: tauri::Webview) -> Result<(), String> {
    let Some(id) = webview.label().strip_prefix("tab_").map(|s| s.to_string()) else {
        return Ok(());
    };
    let items: Vec<Value> = {
        let state = app.state::<AppState>();
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut view) = visible_tabs(&mgr).1 else {
            return Ok(());
        };
        let tabs = view.pane_tabs(&id);
        let name = |t: &String| -> String {
            mgr.find_tab(t).map(|x| x.title.clone()).unwrap_or_default().chars().take(48).collect()
        };
        let mut items: Vec<Value> = tabs
            .iter()
            .map(|t| {
                let mark = if *t == id { "●  " } else { "     " };
                json!({ "id": format!("pane-show:{t}"), "label": format!("{mark}{}", name(t)) })
            })
            .collect();
        items.push(json!("sep"));
        items.push(json!({
            "label": "Move out of this pane",
            "items": tabs.iter().map(|t| json!({ "id": format!("pane-off:{t}"), "label": name(t) })).collect::<Vec<_>>(),
        }));
        if tabs.len() > 1 {
            items.push(json!({ "id": format!("pane-only:{id}"), "label": "Move all out except the one shown" }));
        }
        items
    };
    show_context_menu(app, items).await
}

/// For the page's own right-click menu: (mobile page on, pane of the split
/// view on screen, its size locked).
pub(crate) fn page_menu_info(app: &AppHandle, tab_id: &str) -> (bool, bool, bool) {
    let state = app.state::<AppState>();
    let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
    let mobile = mgr.find_tab(tab_id).map(|t| t.mobile).unwrap_or(false);
    let (ids, view) = visible_tabs(&mgr);
    match view {
        Some(v) if ids.iter().any(|t| t == tab_id) => (mobile, true, v.locked(tab_id)),
        _ => (mobile, false, false),
    }
}

/// Whether there is a TabPaladin to save a page or a link to.
pub(crate) fn tabpaladin_ready(app: &AppHandle) -> bool {
    app.state::<AppState>()
        .config
        .lock()
        .map(|c| !c.active_tabpaladin_url().trim().is_empty())
        .unwrap_or(false)
}

/// "Save page / Save link to TabPaladin" from the page's right-click menu.
pub(crate) fn page_menu_save(app: &AppHandle, url: String, title: String) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        if let Err(e) = tp_open_save(app.clone(), state, url, Some(title)).await {
            eprintln!("[tabpaladin] save from the menu: {e}");
        }
    });
}

/// An entry Vesper added to the page's right-click menu was chosen.
pub(crate) fn page_menu_pick(app: &AppHandle, tab_id: &str, action: &str) {
    let app = app.clone();
    let tab_id = tab_id.to_string();
    let action = action.to_string();
    let app_run = app.clone();
    // Run after the menu has closed, not inside its callback.
    let _ = app.run_on_main_thread(move || match action.as_str() {
        "more" => {
            if let Some(wv) = app_run.get_webview(&format!("tab_{tab_id}")) {
                let a = app_run.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = pane_menu(a, wv).await;
                });
            }
        }
        other => handle_pane_menu(&app_run, &format!("pane-{other}:{tab_id}")),
    });
}

/// Switch a tab between the phone and the desktop version of sites, and
/// load the page again so the site sees it.
fn toggle_tab_mobile(app: &AppHandle, tab_id: &str) {
    let on = {
        let state = app.state::<AppState>();
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t) = mgr.find_tab_mut(tab_id) else {
            return;
        };
        t.mobile = !t.mobile;
        t.mobile
    };
    if let Some(wv) = app.get_webview(&format!("tab_{tab_id}")) {
        webview_hooks::set_mobile(&wv, on, true);
    }
    persist_session_now(app);
    emit_browser_state(app);
}

#[tauri::command]
async fn set_tab_mobile(app: AppHandle, tab_id: String) -> Result<(), String> {
    toggle_tab_mobile(&app, &tab_id);
    Ok(())
}

fn handle_pane_menu(app: &AppHandle, id: &str) {
    let state = app.state::<AppState>();
    if let Some(tab) = id.strip_prefix("pane-copy:") {
        let url = {
            let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            mgr.find_tab(tab).map(|t| t.url.clone())
        };
        if let Some(url) = url {
            copy_to_clipboard(&url);
        }
        return;
    }
    if let Some(tab) = id.strip_prefix("pane-mobile:") {
        toggle_tab_mobile(app, tab);
        return;
    }
    if let Some(tab) = id.strip_prefix("pane-show:") {
        let _ = activate_tab_internal(app, tab);
        emit_browser_state(app);
        return;
    }
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let gid = mgr
            .active_tab_id
            .clone()
            .and_then(|id| mgr.find_tab(&id).and_then(|t| t.group_id.clone()));
        let Some(g) = gid.and_then(|gid| mgr.groups.iter_mut().find(|g| g.id == gid)) else {
            return;
        };
        if id.starts_with("pane-sel-") {
            let sel = PANE_SELECTION.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(v) = g.view.as_mut() {
                match id {
                    _ if id.starts_with("pane-sel-w:") => {
                        v.same_size_as(&sel, &id["pane-sel-w:".len()..], "h");
                    }
                    _ if id.starts_with("pane-sel-h:") => {
                        v.same_size_as(&sel, &id["pane-sel-h:".len()..], "v");
                    }
                    "pane-sel-same" => {
                        v.same_size(&sel);
                    }
                    "pane-sel-swap" if sel.len() == 2 => {
                        v.swap_panes(&sel[0], &sel[1]);
                    }
                    "pane-sel-lock" | "pane-sel-unlock" => {
                        for t in &sel {
                            v.set_locked(t, id == "pane-sel-lock");
                        }
                    }
                    _ => {}
                }
            }
        } else if let Some(tab) = id.strip_prefix("pane-lock:") {
            if let Some(v) = g.view.as_mut() {
                let on = !v.locked(tab);
                v.set_locked(tab, on);
            }
        } else if let Some((axis, rest)) = id
            .strip_prefix("pane-matchh:")
            .map(|r| ("h", r))
            .or_else(|| id.strip_prefix("pane-matchv:").map(|r| ("v", r)))
        {
            if let (Some((tab, other)), Some(v)) = (rest.split_once(':'), g.view.as_mut()) {
                v.same_size_as(&[tab.to_string(), other.to_string()], other, axis);
            }
        } else if let Some(tab) = id.strip_prefix("pane-only:") {
            if let Some(v) = g.view.as_mut() {
                v.clear_stack(tab);
            }
        } else if let Some(tab) = id.strip_prefix("pane-off:") {
            if let Some(v) = g.view.take() {
                g.view = v.without(tab).filter(|v| v.cell_count() >= 2 && !v.leaf_ids().is_empty());
                if g.view.is_none() {
                    g.layout = None;
                }
            }
        } else {
            return;
        }
    }
    clear_pane_selection(app);
    sync_visible(app);
    persist_session_now(app);
    emit_browser_state(app);
}

/// Names of the saved split-view layouts.
#[tauri::command]
fn list_layouts(state: tauri::State<'_, AppState>) -> Vec<String> {
    let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
    cfg.saved_layouts.iter().map(|l| l.name.clone()).collect()
}

/// Save a group's split view under a name (the arrangement only, panes empty),
/// or with no group given, remove the layout of that name.
#[tauri::command]
fn save_layout(state: tauri::State<'_, AppState>, group_id: Option<String>, name: String) -> Result<(), String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("Give the layout a name.".to_string());
    }
    let view = match group_id {
        Some(gid) => {
            let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            Some(
                mgr.groups
                    .iter()
                    .find(|g| g.id == gid)
                    .and_then(|g| g.view.as_ref())
                    .map(|v| v.blank())
                    .ok_or_else(|| "This group has no split view to save.".to_string())?,
            )
        }
        None => None,
    };
    let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
    cfg.saved_layouts.retain(|l| l.name != name);
    if let Some(view) = view {
        cfg.saved_layouts.push(config::SavedLayout { name, view });
    }
    save_config(&state.config_path, &cfg)
}

/// Open a saved layout in a group: its tabs fill the panes in order, and
/// panes without a tab stay free spaces to drop tabs on.
#[tauri::command]
async fn apply_layout(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    group_id: String,
    name: String,
) -> Result<(), String> {
    let mut view = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.saved_layouts
            .iter()
            .find(|l| l.name == name)
            .map(|l| l.view.clone())
            .ok_or_else(|| "Layout not found".to_string())?
    };
    let first = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let in_view: Vec<String> = mgr
            .groups
            .iter()
            .find(|g| g.id == group_id)
            .and_then(|g| g.view.as_ref())
            .map(|v| v.leaf_ids())
            .unwrap_or_default();
        let mut order = in_view.clone();
        for t in &mgr.tabs {
            if t.group_id.as_deref() == Some(group_id.as_str())
                && !t.pinned
                && !t.mpv_active
                && t.mpv_launch.is_none()
                && !order.contains(&t.id)
            {
                order.push(t.id.clone());
            }
        }
        let mut first = None;
        for id in &order {
            if !view.fill_slot(0, id) {
                break;
            }
            first.get_or_insert(id.clone());
        }
        let g = mgr
            .groups
            .iter_mut()
            .find(|g| g.id == group_id)
            .ok_or_else(|| "Group not found".to_string())?;
        g.view = Some(view);
        g.layout = Some("custom".to_string());
        g.collapsed = false;
        first.ok_or_else(|| "The group has no tab to show in the layout.".to_string())?
    };
    let _ = activate_tab_internal(&app, &first);
    sync_visible(&app);
    persist_session_now(&app);
    emit_browser_state(&app);
    Ok(())
}

/// Right-click on a divider: a small menu to swap its two sides or to
/// separate the whole view.
#[tauri::command]
async fn divider_menu(app: AppHandle, path: String) -> Result<(), String> {
    use tauri::menu::{ContextMenu, MenuBuilder};
    // What the divider under the mouse splits now, to name the turn entry.
    let side_by_side = {
        let state = app.state::<AppState>();
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        visible_tabs(&mgr).1.and_then(|v| v.dir_at(&path)).as_deref() != Some("v")
    };
    let menu = MenuBuilder::new(&app)
        .text(format!("split-swap:{path}"), "Swap the two panes next to this border")
        .text(
            format!("split-turn:{path}"),
            if side_by_side {
                "Put these two panes above each other"
            } else {
                "Put these two panes side by side"
            },
        )
        .separator()
        .text(format!("split-even:{path}"), "Same size for the two panes next to this border")
        .text(
            format!("split-eqrun:{path}"),
            if side_by_side { "Same size for every pane in this row" } else { "Same size for every pane in this column" },
        )
        .text("split-eqall", "Same size everywhere")
        .separator()
        .text("split-separate", "Separate all")
        .build()
        .map_err(|e| e.to_string())?;
    let win = app.get_window("main").ok_or_else(|| "No main window".to_string())?;
    menu.popup(win).map_err(|e| e.to_string())
}

fn handle_split_menu(app: &AppHandle, id: &str) {
    let state = app.state::<AppState>();
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let gid = mgr
            .active_tab_id
            .clone()
            .and_then(|id| mgr.find_tab(&id).and_then(|t| t.group_id.clone()));
        let Some(g) = gid.and_then(|gid| mgr.groups.iter_mut().find(|g| g.id == gid)) else {
            return;
        };
        if let Some(path) = id.strip_prefix("split-swap:") {
            if let Some(v) = g.view.as_mut() {
                v.swap(path);
            }
        } else if let Some(path) = id.strip_prefix("split-even:") {
            if let Some(v) = g.view.as_mut() {
                v.equalize_pair(path);
            }
        } else if let Some(path) = id.strip_prefix("split-turn:") {
            if let Some(v) = g.view.as_mut() {
                v.turn(path);
            }
        } else if let Some(path) = id.strip_prefix("split-eqrun:") {
            if let Some(v) = g.view.as_mut() {
                v.equalize_run(path);
            }
        } else if id == "split-eqall" {
            if let Some(v) = g.view.as_mut() {
                v.equalize_all();
            }
        } else if id == "split-separate" {
            g.view = None;
            g.layout = None;
        } else {
            return;
        }
    }
    sync_visible(app);
    persist_session_now(app);
    emit_browser_state(app);
}

/// Move one divider of the view on screen. `path` names it ("" is the
/// outermost, then "a"/"b" steps); `ratio` is its place within its own area.
#[tauri::command]
fn set_split_ratio(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    path: Option<String>,
    ratio: Option<f64>,
    done: bool,
) -> Result<(), String> {
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let gid = mgr
            .active_tab_id
            .clone()
            .and_then(|id| mgr.find_tab(&id).and_then(|t| t.group_id.clone()));
        if let (Some(g), Some(p), Some(r)) = (
            gid.and_then(|gid| mgr.groups.iter_mut().find(|g| g.id == gid)),
            path,
            ratio.filter(|v| v.is_finite()),
        ) {
            if let Some(view) = g.view.as_mut() {
                view.set_ratio(&p, r);
            }
        }
    }
    relayout(&app);
    if done {
        let changed = {
            let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            let before: Vec<bool> = mgr.groups.iter().map(|g| g.dirty).collect();
            note_workflow_views(&mut mgr);
            mgr.groups.iter().map(|g| g.dirty).collect::<Vec<bool>>() != before
        };
        persist_session_now(&app);
        if changed {
            emit_browser_state(&app);
        }
    }
    Ok(())
}

/// Panes and dividers of the view on screen, in logical pixels of the main
/// window. The backdrop uses the dividers, the drop overlay the panes.
fn split_geometry(app: &AppHandle) -> Value {
    let Some(m) = compute_physical_layout(app) else {
        return json!({ "panes": [], "dividers": [] });
    };
    let scale = app
        .get_window("main")
        .and_then(|w| w.scale_factor().ok())
        .unwrap_or(1.0)
        .max(0.5);
    let state = app.state::<AppState>();
    let (ids, view) = {
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        visible_tabs(&mgr)
    };
    let (x, y, w, h) = (m.content_x_px as i32, m.chrome_h_px as i32, m.content_w_px, m.content_h_px);
    let lg = |r: (i32, i32, u32, u32)| {
        json!({ "x": r.0 as f64 / scale, "y": r.1 as f64 / scale, "w": r.2 as f64 / scale, "h": r.3 as f64 / scale })
    };
    let mut panes = Vec::new();
    let mut dividers = Vec::new();
    match view {
        Some(v) if !m.is_fs => {
            let gap = split_gap(app);
            let mut rects = Vec::new();
            v.rects(x, y, w, h, gap, &mut rects);
            let mut slot = 0;
            for (id, r) in rects {
                // A free space is addressed by its number.
                let id = if id.is_empty() {
                    slot += 1;
                    format!("slot-{}", slot - 1)
                } else {
                    id
                };
                panes.push(json!({ "tabId": id, "rect": lg(r) }));
            }
            let mut ds = Vec::new();
            v.dividers(x, y, w, h, gap, "", &mut ds);
            for (path, dir, rd, parent) in ds {
                dividers.push(json!({ "path": path, "dir": dir, "rect": lg(rd), "parent": lg(parent) }));
            }
        }
        _ => {
            if let Some(id) = ids.first() {
                panes.push(json!({ "tabId": id, "rect": lg((x, y, w, h)) }));
            }
        }
    }
    let thin = state.config.lock().map(|c| c.split_thin_borders).unwrap_or(false);
    json!({ "panes": panes, "dividers": dividers, "thin": thin, "originX": x as f64 / scale, "originY": y as f64 / scale })
}

#[tauri::command]
fn get_split_info(app: AppHandle) -> Value {
    split_geometry(&app)
}

#[tauri::command]
fn assign_tab_group(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tab_id: String,
    group_id: Option<String>,
) -> Result<(), String> {
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let old_gid = mgr
            .find_tab(&tab_id)
            .and_then(|t| t.group_id.clone());
        let new_wf = group_id.as_ref().and_then(|gid| {
            mgr.groups
                .iter()
                .find(|g| &g.id == gid)
                .and_then(|g| g.workflow_id.clone())
        });
        if let Some(t) = mgr.find_tab_mut(&tab_id) {
            t.group_id = group_id.clone();
            t.workflow_id = new_wf;
        }
        for gid in old_gid.into_iter().chain(group_id.into_iter()) {
            if let Some(g) = mgr.groups.iter_mut().find(|g| g.id == gid) {
                if g.workflow_id.is_some() {
                    g.dirty = true;
                }
            }
        }
    }
    persist_session_now(&app);
    sync_visible(&app);
    emit_browser_state(&app);
    Ok(())
}

#[tauri::command]
fn toggle_group_collapse(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    group_id: String,
) -> Result<(), String> {
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(g) = mgr.groups.iter_mut().find(|g| g.id == group_id) {
            g.collapsed = !g.collapsed;
        }
    }
    persist_session_now(&app);
    emit_browser_state(&app);
    Ok(())
}

#[tauri::command]
async fn unload_group(app: AppHandle, state: tauri::State<'_, AppState>, group_id: String) -> Result<usize, String> {
    let candidate_ids: Vec<String> = {
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.tabs
            .iter()
            .filter(|t| t.group_id.as_deref() == Some(group_id.as_str()) && !t.sleeping)
            .map(|t| t.id.clone())
            .collect()
    };
    let mut unloaded = 0usize;
    for id in candidate_ids {
        if unload_tab_internal(&app, &id).is_ok() {
            unloaded += 1;
        }
    }
    Ok(unloaded)
}

#[tauri::command]
async fn close_group(app: AppHandle, state: tauri::State<'_, AppState>, group_id: String) -> Result<(), String> {
    let tab_ids: Vec<String> = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if mgr.active_workflow_group_id.as_deref() == Some(group_id.as_str()) {
            mgr.active_workflow_group_id = None;
        }
        let ids: Vec<String> = mgr
            .tabs
            .iter()
            .filter(|t| t.group_id.as_deref() == Some(group_id.as_str()))
            .map(|t| t.id.clone())
            .collect();
        // Detach group metadata from these tabs before closing so closing the group in Normal View
        // does not delete individual bookmarks from TabPaladin.
        for t in &mut mgr.tabs {
            if t.group_id.as_deref() == Some(group_id.as_str()) {
                t.group_id = None;
                t.workflow_id = None;
            }
        }
        mgr.groups.retain(|g| g.id != group_id);
        ids
    };
    for id in tab_ids {
        let _ = close_tab_internal(&app, &id);
    }
    persist_session_now(&app);
    emit_browser_state(&app);
    Ok(())
}

#[tauri::command]
async fn enter_workflow_view(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    group_id: String,
) -> Result<BrowserStateView, String> {
    hide_workflow_popover_internal(&app);
    let target_tab_id = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if !mgr.groups.iter().any(|g| g.id == group_id) {
            return Err("Workflow group not found".to_string());
        }
        if mgr.active_workflow_group_id.is_none() {
            if let Some(cur_id) = mgr.active_tab_id.clone() {
                if mgr.find_tab(&cur_id).and_then(|t| t.group_id.as_ref()).is_none() {
                    mgr.last_normal_tab_id = Some(cur_id);
                }
            }
        }
        mgr.active_workflow_group_id = Some(group_id.clone());
        let already_in_group = mgr
            .active_tab_id
            .as_deref()
            .and_then(|aid| mgr.find_tab(aid))
            .is_some_and(|t| t.group_id.as_deref() == Some(group_id.as_str()));
        if already_in_group {
            mgr.active_tab_id.clone()
        } else {
            // The tab used last; when all of them are asleep (just opened),
            // the first pane of the saved layout, or else the first tab.
            let in_group = |t: &&tabs::Tab| t.group_id.as_deref() == Some(group_id.as_str());
            mgr.tabs
                .iter()
                .filter(in_group)
                .filter(|t| !t.sleeping)
                .max_by_key(|t| t.last_active_ms)
                .map(|t| t.id.clone())
                .or_else(|| {
                    mgr.groups
                        .iter()
                        .find(|g| g.id == group_id)
                        .and_then(|g| g.view.as_ref())
                        .and_then(|v| v.leaf_ids().into_iter().next())
                })
                .or_else(|| mgr.tabs.iter().find(in_group).map(|t| t.id.clone()))
        }
    };
    if let Some(tid) = target_tab_id {
        activate_tab_internal(&app, &tid)
    } else {
        persist_session_now(&app);
        emit_browser_state(&app);
        Ok(build_browser_state_view(&state))
    }
}

#[tauri::command]
async fn exit_workflow_view(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<BrowserStateView, String> {
    hide_workflow_popover_internal(&app);
    let target_normal_id = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.active_workflow_group_id = None;
        let last_norm = mgr
            .last_normal_tab_id
            .clone()
            .filter(|id| mgr.tabs.iter().any(|t| &t.id == id && t.group_id.is_none()));
        last_norm.or_else(|| {
            mgr.tabs
                .iter()
                .find(|t| t.group_id.is_none())
                .map(|t| t.id.clone())
        })
    };
    if let Some(tid) = target_normal_id {
        activate_tab_internal(&app, &tid)
    } else {
        let _ = create_tab_internal(&app, None, None, false, true, None, true, None)?;
        Ok(build_browser_state_view(&state))
    }
}

#[tauri::command]
async fn open_workflow_tab_from_popover(
    app: AppHandle,
    _state: tauri::State<'_, AppState>,
    tab_id: String,
) -> Result<BrowserStateView, String> {
    hide_workflow_popover_internal(&app);
    activate_tab_internal(&app, &tab_id)
}

#[tauri::command]
async fn pull_tab_out_of_workflow(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tab_id: String,
    activate: Option<bool>,
    exit_view: Option<bool>,
) -> Result<BrowserStateView, String> {
    hide_workflow_popover_internal(&app);
    let should_activate = activate.unwrap_or(true);
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = mgr.find_tab_mut(&tab_id) {
            t.group_id = None;
            t.workflow_id = None;
            t.bookmark_id = None;
            t.pending_workflow_sync = false;
        }
        cleanup_empty_groups_in_mgr(&mut mgr);
        if exit_view.unwrap_or(false) {
            mgr.active_workflow_group_id = None;
        }
    }
    state
        .tp_bridge
        .discard_tab_tracking(&tab_id, &webview_label(&tab_id));
    if should_activate {
        activate_tab_internal(&app, &tab_id)
    } else {
        persist_session_now(&app);
        emit_browser_state(&app);
        Ok(build_browser_state_view(&state))
    }
}

#[tauri::command]
fn reorder_tab(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tab_id: String,
    target_tab_id: Option<String>,
    insert_after: bool,
    target_group_id: Option<String>,
) -> Result<(), String> {
    let mut should_sync_new_wf = false;
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(src_idx) = mgr.tabs.iter().position(|t| t.id == tab_id) else {
            return Err("Source tab not found".to_string());
        };
        if target_tab_id.as_deref() == Some(tab_id.as_str()) {
            return Ok(());
        }
        let mut tab = mgr.tabs.remove(src_idx);

        if let Some(ref gid) = target_group_id {
            if gid.is_empty() {
                tab.group_id = None;
                tab.workflow_id = None;
                tab.bookmark_id = None;
                tab.pending_workflow_sync = false;
            } else {
                let wf_id = mgr
                    .groups
                    .iter()
                    .find(|g| &g.id == gid)
                    .and_then(|g| g.workflow_id.clone());
                let changed_group = tab.group_id.as_deref() != Some(gid.as_str());
                tab.group_id = Some(gid.clone());
                tab.workflow_id = wf_id.clone();
                if changed_group && wf_id.is_some() {
                    if tab.bookmark_id.is_none() {
                        tab.bookmark_id = Some(random_tp_id());
                    }
                    if url_allowed(&tab.url) {
                        should_sync_new_wf = true;
                    } else {
                        tab.pending_workflow_sync = true;
                    }
                }
            }
        }

        let insert_idx = if let Some(tid) = target_tab_id.as_deref() {
            if let Some(pos) = mgr.tabs.iter().position(|t| t.id == tid) {
                if insert_after { pos + 1 } else { pos }
            } else {
                mgr.tabs.len()
            }
        } else if let Some(ref gid) = target_group_id {
            if !gid.is_empty() {
                mgr.tabs
                    .iter()
                    .rposition(|t| t.group_id.as_deref() == Some(gid.as_str()))
                    .map(|p| p + 1)
                    .unwrap_or(mgr.tabs.len())
            } else {
                mgr.tabs.len()
            }
        } else {
            mgr.tabs.len()
        };

        let clamped = insert_idx.min(mgr.tabs.len());
        mgr.tabs.insert(clamped, tab);
        cleanup_empty_groups_in_mgr(&mut mgr);
    }
    if should_sync_new_wf {
        spawn_append_tab_to_tabpaladin(app.clone(), tab_id);
    }
    persist_session_now(&app);
    sync_visible(&app);
    emit_browser_state(&app);
    Ok(())
}

#[tauri::command]
fn reorder_group(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    group_id: String,
    target_tab_id: Option<String>,
    insert_after: bool,
) -> Result<(), String> {
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let mut group_tabs = Vec::new();
        let mut remaining = Vec::with_capacity(mgr.tabs.len());
        for t in mgr.tabs.drain(..) {
            if t.group_id.as_deref() == Some(group_id.as_str()) {
                group_tabs.push(t);
            } else {
                remaining.push(t);
            }
        }
        if group_tabs.is_empty() {
            mgr.tabs = remaining;
            return Ok(());
        }
        let insert_idx = if let Some(tid) = target_tab_id.as_deref() {
            if let Some(pos) = remaining.iter().position(|t| t.id == tid) {
                if insert_after { pos + 1 } else { pos }
            } else {
                remaining.len()
            }
        } else {
            remaining.len()
        };
        let clamped = insert_idx.min(remaining.len());
        let tail = remaining.split_off(clamped);
        remaining.extend(group_tabs);
        remaining.extend(tail);
        mgr.tabs = remaining;
    }
    persist_session_now(&app);
    emit_browser_state(&app);
    Ok(())
}

#[tauri::command]
async fn show_workflow_popover(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    group_id: Option<String>,
    tab_ids: Option<Vec<String>>,
    title: Option<String>,
    anchor_x: f64,
    anchor_y: f64,
) -> Result<(), String> {
    state.popover_hover_gen.fetch_add(1, Ordering::Relaxed);
    *state
        .popover_group_id
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = group_id.clone();

    // A tab can be added to the split view when the tab in view is in a plain group.
    let can_split = {
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.active_tab_id
            .clone()
            .and_then(|id| mgr.find_tab(&id).cloned())
            .filter(|t| !t.pinned && !t.mpv_active)
            .and_then(|t| t.group_id)
            .map(|gid| mgr.groups.iter().any(|g| g.id == gid))
            .unwrap_or(false)
    };
    let (payload, tab_count) = if let Some(ids) = tab_ids {
        // A site stack: the given tabs, most recently used first.
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<Tab> = mgr.tabs.iter().filter(|t| ids.contains(&t.id)).cloned().collect();
        list.sort_by(|a, b| b.last_active_ms.cmp(&a.last_active_ms));
        let cnt = list.len();
        (
            json!({
                "mode": "stack",
                "canSplit": can_split,
                "group": { "id": "", "title": title.unwrap_or_default(), "color": "#94a3b8" },
                "activeTabId": mgr.active_tab_id,
                "tabs": list
            }),
            cnt,
        )
    } else {
        let group_id = group_id.ok_or_else(|| "Workflow group not found".to_string())?;
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let group = mgr
            .groups
            .iter()
            .find(|g| g.id == group_id)
            .cloned()
            .ok_or_else(|| "Workflow group not found".to_string())?;
        let wf_tabs: Vec<Tab> = mgr
            .tabs
            .iter()
            .filter(|t| t.group_id.as_deref() == Some(group_id.as_str()))
            .cloned()
            .collect();
        let cnt = wf_tabs.len();
        (
            json!({
                "group": group,
                "canSplit": can_split,
                "activeTabId": mgr.active_tab_id,
                "tabs": wf_tabs
            }),
            cnt,
        )
    };

    let win = ensure_workflow_popover_window(&app)?;
    let pop_w = 296.0_f64;
    let has_view = payload["mode"].is_null() && payload["group"]["view"].is_object();
    let pop_h = ((tab_count.clamp(1, 10) * 34) + 52 + if has_view { 104 } else { 0 } + if payload["mode"] == "stack" { 34 } else { 0 }) as f64;
    let _ = win.set_size(LogicalSize::new(pop_w, pop_h));

    if let Some(main_win) = app.get_window("main") {
        let scale = main_win.scale_factor().unwrap_or(1.0).max(0.5);
        let main_pos = main_win
            .inner_position()
            .unwrap_or(PhysicalPosition::new(80, 80));
        let main_size = main_win
            .inner_size()
            .unwrap_or(PhysicalSize::new(1280, 800));
        let main_w_log = main_size.width as f64 / scale;
        let max_x = (main_w_log - pop_w - 8.0).max(8.0);
        let rel_x = anchor_x.clamp(8.0, max_x);
        let rel_y = anchor_y.clamp(28.0, 48.0);
        let screen_x = (main_pos.x as f64) + rel_x * scale;
        let screen_y = (main_pos.y as f64) + rel_y * scale;
        let _ = win.set_position(PhysicalPosition::new(
            screen_x.round() as i32,
            screen_y.round() as i32,
        ));
    }

    let _ = app.emit_to("workflow-popover", "workflow-popover:data", payload);
    let _ = win.show();
    Ok(())
}

/// A site's own icon as a data URI: the page's <link rel="icon">, then
/// /favicon.ico, then a public favicon service. Cached with the tab favicons.
async fn resolve_site_icon(favicon_dir: PathBuf, raw_url: String) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let key = match parsed.port() {
        Some(p) => format!("{host}_{p}"),
        None => host.clone(),
    };
    let cached = favicon_dir.join(format!("{}.svc.b64", key.replace(':', "_")));
    if let Ok(uri) = fs::read_to_string(&cached) {
        if uri.starts_with("data:image/") {
            return Some(uri);
        }
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(6))
        .build()
        .ok()?;
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(resp) = client.get(parsed.clone()).send().await {
        let base = resp.url().clone();
        if let Ok(html) = resp.text().await {
            let head: String = html.chars().take(60_000).collect();
            if let Ok(link_re) = regex::Regex::new(r#"(?is)<link\b[^>]*>"#) {
                let rel_re = regex::Regex::new(r#"(?i)rel\s*=\s*["']?[^"'>]*icon"#).ok()?;
                let href_re = regex::Regex::new(r#"(?i)href\s*=\s*["']([^"']+)["']"#).ok()?;
                for m in link_re.find_iter(&head) {
                    let tag = m.as_str();
                    if !rel_re.is_match(tag) {
                        continue;
                    }
                    if let Some(c) = href_re.captures(tag) {
                        if let Ok(u) = base.join(&c[1]) {
                            candidates.push(u.to_string());
                        }
                    }
                }
            }
        }
    }
    if let Ok(u) = parsed.join("/favicon.ico") {
        candidates.push(u.to_string());
    }
    candidates.push(format!("https://www.google.com/s2/favicons?domain={host}&sz=64"));
    for cand in candidates {
        let Ok(resp) = client.get(&cand).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        let Ok(bytes) = resp.bytes().await else {
            continue;
        };
        if bytes.len() <= 20 || bytes.len() >= 256_000 {
            continue;
        }
        let mime = if ct.starts_with("image/") {
            ct
        } else if cand.ends_with(".svg") {
            "image/svg+xml".to_string()
        } else if cand.ends_with(".ico") || cand.ends_with(".png") {
            "image/png".to_string()
        } else {
            continue;
        };
        let uri = format!("data:{mime};base64,{}", B64.encode(&bytes));
        let _ = fs::create_dir_all(&favicon_dir);
        let _ = fs::write(&cached, &uri);
        return Some(uri);
    }
    None
}

/// Real icons of Home, TabPaladin and Bitwarden for the sidebar rail.
#[tauri::command]
async fn get_service_icons(state: tauri::State<'_, AppState>) -> Result<Value, String> {
    let (home, tp, bw) = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        (
            cfg.active_home_url(),
            cfg.active_tabpaladin_url(),
            cfg.bitwarden_server_url.clone(),
        )
    };
    let dir = state.favicon_dir.clone();
    let (h, t, b) = tokio::join!(
        resolve_site_icon(dir.clone(), home),
        resolve_site_icon(dir.clone(), tp),
        resolve_site_icon(dir.clone(), bw),
    );
    Ok(json!({ "apps": h, "tabpaladin": t, "bitwarden": b }))
}

#[tauri::command]
fn workflow_popover_hover(app: AppHandle, state: tauri::State<'_, AppState>, hovering: bool) {
    state.popover_hovered.store(hovering, Ordering::Relaxed);
    let gen = state.popover_hover_gen.fetch_add(1, Ordering::Relaxed) + 1;
    if !hovering {
        let app_c = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(220)).await;
            let st = app_c.state::<AppState>();
            let cur_gen = st.popover_hover_gen.load(Ordering::Relaxed);
            let still_out = !st.popover_hovered.load(Ordering::Relaxed);
            if cur_gen == gen && still_out {
                let app_m = app_c.clone();
                let _ = app_c.run_on_main_thread(move || {
                    hide_workflow_popover_internal(&app_m);
                });
            }
        });
    }
}

#[tauri::command]
fn hide_workflow_popover(app: AppHandle) {
    hide_workflow_popover_internal(&app);
}

#[tauri::command]
async fn detach_tab_to_window(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tab_id: String,
    screen_x: Option<f64>,
    screen_y: Option<f64>,
) -> Result<(), String> {
    hide_workflow_popover_internal(&app);
    let (tab, next_active, need_new_normal) = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pos) = mgr.tabs.iter().position(|t| t.id == tab_id) else {
            return Err("Tab not found".to_string());
        };
        let tab = mgr.tabs.remove(pos);
        cleanup_empty_groups_in_mgr(&mut mgr);
        let was_active = mgr.active_tab_id.as_deref() == Some(tab_id.as_str());
        let next = if was_active {
            pick_fallback_tab_in_mgr(&mgr, pos)
        } else {
            None
        };
        if was_active {
            mgr.active_tab_id = next.clone();
        }
        let need_new = was_active && next.is_none();
        (tab, next, need_new)
    };

    if tab.mpv_active || tab.mpv_launch.is_some() {
        state.hdr.restore();
        destroy_mpv_in_background(&app);
    }
    close_tab_webview(&app, &tab_id);
    state.media.clear_tab(&tab_id);
    state
        .tp_bridge
        .discard_tab_tracking(&tab_id, &webview_label(&tab_id));

    if let Some(nid) = next_active {
        let _ = activate_tab_internal(&app, &nid);
    } else if need_new_normal {
        let _ = create_tab_internal(&app, None, None, false, true, None, true, None);
    } else {
        persist_session_now(&app);
        emit_browser_state(&app);
    }

    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let win_label = format!("detached_{short_id}");
    let chrome_label = format!("detached_chrome_{short_id}");
    let content_label = format!("detached_tab_{short_id}");

    let wx = screen_x.map(|x| (x - 240.0).max(20.0)).unwrap_or(140.0);
    let wy = screen_y.map(|y| (y - 20.0).max(20.0)).unwrap_or(100.0);

    let win = WindowBuilder::new(&app, &win_label)
        .title(format!("{} — Vesper", tab.title))
        .inner_size(1180.0, 760.0)
        .min_inner_size(520.0, 380.0)
        .position(wx, wy)
        .decorations(false)
        .transparent(false)
        .build()
        .map_err(|e| format!("Failed to create detached window: {e}"))?;

    let info = DetachedWindowInfo {
        win_label: win_label.clone(),
        chrome_label: chrome_label.clone(),
        content_label: content_label.clone(),
        url: tab.url.clone(),
        title: tab.title.clone(),
        favicon: tab.favicon.clone(),
    };
    state
        .detached_windows
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(win_label.clone(), info);

    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);
    let phys = win.inner_size().unwrap_or(PhysicalSize::new(1180, 760));
    let win_w = phys.width.max(320);
    let win_h = phys.height.max(240);
    let chrome_h_px = (DETACHED_CHROME_HEIGHT * scale).round().max(30.0) as u32;
    let content_h_px = win_h.saturating_sub(chrome_h_px).max(120);

    let chrome_url = WebviewUrl::App(PathBuf::from(format!("detached-chrome.html?winId={win_label}")));
    let mut chrome_builder = WebviewBuilder::new(&chrome_label, chrome_url)
        .transparent(false)
        .background_color(Color(19, 23, 34, 255));
    #[cfg(target_os = "windows")]
    {
        chrome_builder = chrome_builder.browser_extensions_enabled(true);
    }
    win.add_child(
        chrome_builder,
        PhysicalPosition::new(0, 0),
        PhysicalSize::new(win_w, chrome_h_px),
    )
    .map_err(|e| format!("Failed to attach detached chrome: {e}"))?;

    let parsed = url::Url::parse(&tab.url)
        .unwrap_or_else(|_| url::Url::parse(&internal_newtab_url()).unwrap());
    let wv_url = if parsed.host_str() == Some("tauri.localhost") || parsed.scheme() == "tauri" {
        let rel = parsed.path().trim_start_matches('/');
        let with_query = match parsed.query() {
            Some(q) if !q.is_empty() => format!("{rel}?{q}"),
            _ => rel.to_string(),
        };
        WebviewUrl::App(PathBuf::from(if with_query.is_empty() {
            "newtab.html".to_string()
        } else {
            with_query
        }))
    } else {
        WebviewUrl::External(parsed)
    };

    let app_title = app.clone();
    let wl_title = win_label.clone();
    let app_nav = app.clone();
    let wl_nav = win_label.clone();
    let app_load = app.clone();
    let wl_load = win_label.clone();
    let app_popup = app.clone();

    let mut content_builder = WebviewBuilder::new(&content_label, wv_url)
        .transparent(false)
        .background_color(Color(13, 16, 22, 255))
        .initialization_script(CONTENT_TAB_INIT_JS)
        .initialization_script(TP_CONTENT_SCRIPTS_JS)
        .initialization_script(link_skips_js(&app))
        .initialization_script_for_all_frames(VESPER_MEDIA_JS)
        .initialization_script_for_all_frames(page_video::init_script())
        // Ctrl+scroll and Ctrl +/- zoom the page, each tab (and pane) by itself.
        .zoom_hotkeys_enabled(true)
        .on_document_title_changed(move |_wv, title| {
            let st = app_title.state::<AppState>();
            let info_opt = {
                let mut map = st.detached_windows.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(d) = map.get_mut(&wl_title) {
                    if !title.trim().is_empty() {
                        d.title = title;
                    }
                    Some(d.clone())
                } else {
                    None
                }
            };
            if let Some(d) = info_opt {
                let _ = app_title.emit_to(&d.chrome_label, "detached:state", &d);
            }
        })
        .on_navigation(move |nav_url| {
            let u_str = nav_url.to_string();
            let st = app_nav.state::<AppState>();
            let info_opt = {
                let mut map = st.detached_windows.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(d) = map.get_mut(&wl_nav) {
                    d.url = u_str;
                    Some(d.clone())
                } else {
                    None
                }
            };
            if let Some(d) = info_opt {
                let _ = app_nav.emit_to(&d.chrome_label, "detached:state", &d);
            }
            true
        })
        .on_page_load(move |wv, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                let loaded_url = payload.url().to_string();
                let st = app_load.state::<AppState>();
                let info_opt = {
                    let mut map = st.detached_windows.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(d) = map.get_mut(&wl_load) {
                        d.url = loaded_url.clone();
                        Some(d.clone())
                    } else {
                        None
                    }
                };
                if let Some(d) = info_opt {
                    let _ = app_load.emit_to(&d.chrome_label, "detached:state", &d);
                }
                let _ = wv.eval(CONTENT_TAB_INIT_JS);
                let _ = wv.eval(TP_CONTENT_SCRIPTS_JS);
            }
        })
        .on_new_window(move |target_url, _features| {
            if is_sign_in_popup(&target_url) {
                return NewWindowResponse::Allow;
            }
            if matches!(target_url.scheme(), "http" | "https") {
                let u_str = target_url.to_string();
                let st = app_popup.state::<AppState>();
                let is_bg = consume_background_open(&st);
                let app_open = app_popup.clone();
                let _ = app_popup.run_on_main_thread(move || {
                    let _ = create_tab_internal(
                        &app_open,
                        Some(u_str),
                        None,
                        false,
                        !is_bg,
                        None,
                        true,
                        None,
                    );
                });
            }
            NewWindowResponse::Deny
        });

    #[cfg(target_os = "windows")]
    {
        content_builder = content_builder.browser_extensions_enabled(true);
    }

    let content_wv = win
        .add_child(
            content_builder,
            PhysicalPosition::new(0, chrome_h_px as i32),
            PhysicalSize::new(win_w, content_h_px),
        )
        .map_err(|e| format!("Failed to attach detached tab webview: {e}"))?;

    let hook_svc = HookServices {
        adblock: state.adblock.clone(),
        config: Arc::clone(&state.config),
        tabs: Arc::clone(&state.tabs),
        media_tx: state.media_tx.clone(),
        state_dirty_tx: state.state_dirty_tx.clone(),
        focus_tx: state.focus_tx.clone(),
    };
    attach_tab_webview_hooks(&app, &content_label, &content_wv, hook_svc);
    file_downloads::attach(&app, &content_label, &content_wv);

    let app_evt = app.clone();
    let wl_evt = win_label.clone();
    win.on_window_event(move |event| match event {
        WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
            let app_c = app_evt.clone();
            let wl_c = wl_evt.clone();
            let _ = app_evt.run_on_main_thread(move || {
                let Some(w) = app_c.get_window(&wl_c) else {
                    return;
                };
                // Minimized: leave the page at its size (see `relayout`).
                if w.is_minimized().unwrap_or(false) {
                    return;
                }
                let sc = w.scale_factor().unwrap_or(1.0).max(0.5);
                let sz = w.inner_size().unwrap_or(PhysicalSize::new(1180, 760));
                let ww = sz.width.max(320);
                let wh = sz.height.max(240);
                let ch = (DETACHED_CHROME_HEIGHT * sc).round().max(30.0) as u32;
                let bh = wh.saturating_sub(ch).max(120);
                let info_opt = app_c
                    .state::<AppState>()
                    .detached_windows
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&wl_c)
                    .cloned();
                if let Some(d) = info_opt {
                    if let Some(cwv) = app_c.get_webview(&d.chrome_label) {
                        let _ = cwv.set_position(PhysicalPosition::new(0, 0));
                        let _ = cwv.set_size(PhysicalSize::new(ww, ch));
                    }
                    if let Some(twv) = app_c.get_webview(&d.content_label) {
                        let _ = twv.set_position(PhysicalPosition::new(0, ch as i32));
                        let _ = twv.set_size(PhysicalSize::new(ww, bh));
                    }
                }
            });
        }
        WindowEvent::Destroyed => {
            let st = app_evt.state::<AppState>();
            st.detached_windows
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&wl_evt);
        }
        _ => {}
    });

    Ok(())
}

#[tauri::command]
fn detached_get_state(
    state: tauri::State<'_, AppState>,
    win_id: String,
) -> Option<DetachedWindowInfo> {
    state
        .detached_windows
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&win_id)
        .cloned()
}

#[tauri::command]
fn detached_navigate(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    win_id: String,
    url: String,
) -> Result<(), String> {
    let search = state
        .config
        .lock()
        .map(|c| c.search_engine.clone())
        .unwrap_or_else(|_| "https://duckduckgo.com/?q=%s".to_string());
    let final_url = resolve_input_to_url(&url, &search);
    let parsed = url::Url::parse(&final_url).map_err(|e| format!("Invalid URL: {e}"))?;
    let info = {
        let mut map = state.detached_windows.lock().unwrap_or_else(|e| e.into_inner());
        let d = map
            .get_mut(&win_id)
            .ok_or_else(|| "Detached window not found".to_string())?;
        d.url = final_url;
        d.clone()
    };
    if let Some(twv) = app.get_webview(&info.content_label) {
        let _ = twv.navigate(parsed);
        let _ = twv.set_focus();
    }
    let _ = app.emit_to(&info.chrome_label, "detached:state", &info);
    Ok(())
}

#[tauri::command]
fn detached_nav_action(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    win_id: String,
    action: String,
) -> Result<(), String> {
    let content_label = state
        .detached_windows
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&win_id)
        .map(|d| d.content_label.clone())
        .ok_or_else(|| "Detached window not found".to_string())?;
    if let Some(twv) = app.get_webview(&content_label) {
        let js = match action.as_str() {
            "back" => "window.history.back()",
            "forward" => "window.history.forward()",
            "reload" => "window.location.reload()",
            _ => return Ok(()),
        };
        let _ = twv.eval(js);
    }
    Ok(())
}

#[tauri::command]
async fn detached_dock_to_main(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    win_id: String,
) -> Result<(), String> {
    let info = state
        .detached_windows
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&win_id)
        .ok_or_else(|| "Detached window not found".to_string())?;
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.active_workflow_group_id = None;
    }
    let _ = create_tab_internal(
        &app,
        Some(info.url),
        None,
        false,
        true,
        None,
        true,
        Some(info.title),
    )?;
    if let Some(main_win) = app.get_window("main") {
        let _ = main_win.set_focus();
    }
    if let Some(w) = app.get_window(&win_id) {
        let _ = w.close();
    }
    Ok(())
}

#[tauri::command]
async fn set_sidebar(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    open: Option<bool>,
    panel: Option<String>,
) -> Result<BrowserStateView, String> {
    let (home_connected, tabpaladin_connected) = state
        .config
        .lock()
        .map(|c| (c.is_home_connected(), c.is_tabpaladin_connected()))
        .unwrap_or((false, false));
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut p) = panel {
            if (p == "apps" && !home_connected) || (p == "tabpaladin" && !tabpaladin_connected) {
                p = "settings".to_string();
            }
            if mgr.sidebar_open && open.is_none() && mgr.sidebar_panel == p {
                mgr.sidebar_open = false;
            } else {
                mgr.sidebar_panel = p;
                mgr.sidebar_open = open.unwrap_or(true);
            }
        } else {
            mgr.sidebar_open = open.unwrap_or(!mgr.sidebar_open);
        }
        if mgr.sidebar_open || open == Some(false) {
            mgr.tp_panel_open = false;
        }
    }
    relayout(&app);
    emit_browser_state(&app);
    Ok(get_browser_state(state))
}

#[tauri::command]
async fn toggle_tp_panel(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    open: Option<bool>,
) -> Result<BrowserStateView, String> {
    let want_open = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let next = open.unwrap_or(!mgr.tp_panel_open);
        mgr.tp_panel_open = next;
        if next {
            mgr.sidebar_open = false;
        }
        next
    };
    if want_open {
        ensure_tp_panel_webview(&app)?;
    }
    relayout(&app);
    emit_browser_state(&app);
    Ok(get_browser_state(state))
}

#[tauri::command]
async fn open_tabpaladin_tab(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let tp_url = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.active_tabpaladin_url()
    };
    if tp_url.trim().is_empty() {
        return Err("Configure TabPaladin URL in Settings first.".to_string());
    }
    let mut active_wf_to_exit = false;
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.tp_panel_open = false;
        if let Some(aid) = mgr.active_tab_id.clone() {
            if mgr.find_tab(&aid).and_then(|t| t.group_id.as_ref()).is_some()
                && mgr.active_workflow_group_id.is_some()
            {
                active_wf_to_exit = true;
            }
        }
    }
    let _ = active_wf_to_exit;
    let existing_id = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.tp_panel_open = false;
        mgr.tabs
            .iter()
            .find(|t| t.group_id.is_none() && same_origin(&t.url, &tp_url))
            .map(|t| t.id.clone())
    };
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.active_workflow_group_id = None;
    }
    if let Some(tid) = existing_id {
        activate_tab_internal(&app, &tid)?;
    } else {
        create_tab_internal(
            &app,
            Some(tp_url),
            None,
            false,
            true,
            None,
            true,
            Some("TabPaladin".to_string()),
        )?;
    }
    Ok(())
}

#[tauri::command]
async fn focus_chrome_omnibox(app: AppHandle) {
    if let Some(chrome) = app.get_webview("chrome") {
        let _ = chrome.set_focus();
        let _ = chrome.eval("window.__focusOmnibox && window.__focusOmnibox()");
    }
}

// HDR commands
#[cfg(target_os = "windows")]
fn main_hwnd_raw(app: &AppHandle) -> Result<isize, String> {
    let win = app
        .get_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;
    let hwnd = win.hwnd().map_err(|e| format!("Failed to get HWND: {e}"))?;
    Ok(hwnd.0 as isize)
}

#[cfg(not(target_os = "windows"))]
fn main_hwnd_raw(_app: &AppHandle) -> Result<isize, String> {
    Ok(0)
}

#[tauri::command]
fn get_main_window_wid(app: AppHandle) -> Result<i64, String> {
    Ok(main_hwnd_raw(&app)? as i64)
}

#[tauri::command]
fn get_display_hdr_status(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<hdr::HdrStatus, String> {
    let hwnd = main_hwnd_raw(&app)?;
    Ok(state.hdr.get_status(hwnd))
}

#[tauri::command]
async fn set_active_tab_mpv_mode(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    active: bool,
) -> Result<(), String> {
    let active_id = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let aid = mgr.active_tab_id.clone();
        if let Some(id) = &aid {
            if let Some(t) = mgr.find_tab_mut(id) {
                t.mpv_active = active;
            }
        }
        aid
    };
    if let Some(id) = active_id {
        if let Some(wv) = app.get_webview(&webview_label(&id)) {
            set_webview_transparent(&wv, active);
        }
    }
    relayout(&app);
    emit_browser_state(&app);
    Ok(())
}

#[tauri::command]
fn set_display_hdr(
    state: tauri::State<'_, AppState>,
    app: AppHandle,
    enabled: bool,
) -> Result<hdr::HdrStatus, String> {
    let hwnd = main_hwnd_raw(&app)?;
    state.hdr.set_hdr(hwnd, enabled)
}

// Adblock & Popup Blocker commands
#[tauri::command]
fn adblock_get_stats(state: tauri::State<'_, AppState>) -> AdblockStats {
    let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
    state.adblock.stats(cfg.adblock_enabled, cfg.popup_blocker_enabled)
}

#[tauri::command]
fn adblock_toggle_global(app: AppHandle, state: tauri::State<'_, AppState>, enabled: bool) -> Result<AdblockStats, String> {
    let stats = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.adblock_enabled = enabled;
        save_config(&state.config_path, &cfg)?;
        state.adblock.stats(cfg.adblock_enabled, cfg.popup_blocker_enabled)
    };
    emit_browser_state(&app);
    Ok(stats)
}

#[tauri::command]
fn adblock_toggle_site(app: AppHandle, state: tauri::State<'_, AppState>, host: String) -> Result<bool, String> {
    let clean = host.trim().to_ascii_lowercase();
    if clean.is_empty() {
        return Err("Empty host".into());
    }
    let allowed = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = cfg.adblock_allowlist.iter().position(|h| h.eq_ignore_ascii_case(&clean)) {
            cfg.adblock_allowlist.remove(pos);
            save_config(&state.config_path, &cfg)?;
            false
        } else {
            cfg.adblock_allowlist.push(clean);
            save_config(&state.config_path, &cfg)?;
            true
        }
    };
    emit_browser_state(&app);
    Ok(allowed)
}

#[tauri::command]
async fn adblock_update_lists(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<AdblockStats, String> {
    let mut stats = state.adblock.update_lists().await?;
    let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
    stats.enabled = cfg.adblock_enabled;
    stats.popup_blocker_enabled = cfg.popup_blocker_enabled;
    let _ = app.emit("adblock:updated", &stats);
    Ok(stats)
}

#[tauri::command]
fn popup_toggle_global(app: AppHandle, state: tauri::State<'_, AppState>, enabled: bool) -> Result<bool, String> {
    {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.popup_blocker_enabled = enabled;
        save_config(&state.config_path, &cfg)?;
    }
    emit_browser_state(&app);
    Ok(enabled)
}

#[tauri::command]
fn popup_allow_site(app: AppHandle, state: tauri::State<'_, AppState>, host: String) -> Result<bool, String> {
    let clean = host.trim().to_ascii_lowercase();
    if clean.is_empty() {
        return Err("Empty host".into());
    }
    let allowed = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = cfg.popup_allowlist.iter().position(|h| h.eq_ignore_ascii_case(&clean)) {
            cfg.popup_allowlist.remove(pos);
            save_config(&state.config_path, &cfg)?;
            false
        } else {
            cfg.popup_allowlist.push(clean);
            save_config(&state.config_path, &cfg)?;
            true
        }
    };
    emit_browser_state(&app);
    Ok(allowed)
}

#[tauri::command]
async fn popup_open_blocked(app: AppHandle, url: String, group_id: Option<String>) -> Result<Tab, String> {
    create_and_maybe_activate_tab(&app, Some(url), group_id, false, None)
}

#[tauri::command]
async fn load_unpacked_extension(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    folder_path: String,
) -> Result<LoadedExtensionInfo, String> {
    let tid = state
        .tabs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .active_tab_id
        .clone()
        .ok_or_else(|| "Open any tab first".to_string())?;
    let wv = app
        .get_webview(&webview_label(&tid))
        .ok_or_else(|| "Active tab webview not awake".to_string())?;
    webview_hooks::load_unpacked_extension(wv, folder_path).await
}

#[tauri::command]
async fn list_extensions(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<LoadedExtensionInfo>, String> {
    let tid = state
        .tabs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .active_tab_id
        .clone()
        .ok_or_else(|| "Open any tab first".to_string())?;
    let wv = app
        .get_webview(&webview_label(&tid))
        .ok_or_else(|| "Active tab webview not awake".to_string())?;
    webview_hooks::list_extensions(wv).await
}

// Media Sniffer & Downloads
#[tauri::command]
fn get_tab_media(state: tauri::State<'_, AppState>, tab_id: Option<String>) -> Vec<DetectedMedia> {
    let target = tab_id.or_else(|| state.tabs.lock().unwrap_or_else(|e| e.into_inner()).active_tab_id.clone());
    match target {
        Some(tid) => state.media.list_for_tab(&tid),
        None => Vec::new(),
    }
}

#[tauri::command]
fn get_downloads(state: tauri::State<'_, AppState>) -> Vec<DownloadJob> {
    state.media.list_jobs()
}

#[tauri::command]
fn start_media_download(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    media_id: String,
    variant_url: Option<String>,
    custom_filename: Option<String>,
) -> Result<DownloadJob, String> {
    let dl_dir = PathBuf::from(&state.config.lock().unwrap_or_else(|e| e.into_inner()).download_dir);
    let bin_dir = state.bin_dir.clone();
    let relay = Arc::clone(&state.relay);
    let app_cb = app.clone();
    state.media.start_download(
        &media_id,
        variant_url,
        &dl_dir,
        &bin_dir,
        relay,
        custom_filename,
        move || emit_downloads(&app_cb),
    )
}

#[tauri::command]
fn download_with_ytdlp(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tab_id: Option<String>,
    url: String,
    title: Option<String>,
    format_selector: Option<String>,
    audio_only: Option<bool>,
) -> Result<DownloadJob, String> {
    let (dl_dir, ytdlp_bin) = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        (PathBuf::from(&cfg.download_dir), cfg.ytdlp_path.clone())
    };
    let bin_dir = state.bin_dir.clone();
    let tid = tab_id.or_else(|| state.tabs.lock().unwrap_or_else(|e| e.into_inner()).active_tab_id.clone());
    let app_cb = app.clone();
    state.media.start_ytdlp_download(
        url,
        title.unwrap_or_else(|| "yt-dlp Video".into()),
        tid,
        if ytdlp_bin.is_empty() { None } else { Some(ytdlp_bin) },
        &bin_dir,
        &dl_dir,
        format_selector,
        audio_only.unwrap_or(false),
        move || emit_downloads(&app_cb),
    )
}

#[tauri::command]
async fn probe_tab_media(
    state: tauri::State<'_, AppState>,
    url: String,
) -> Result<PageMediaProbe, String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err("Open an http/https video page first.".to_string());
    }
    if let Some(cached) = state.media.get_cached_probe(trimmed) {
        return Ok(cached);
    }
    let ytdlp_bin = state
        .config
        .lock()
        .map(|c| c.ytdlp_path.clone())
        .unwrap_or_default();
    let cfg_opt = (!ytdlp_bin.trim().is_empty()).then_some(ytdlp_bin);
    let probe = probe_page_with_ytdlp(trimmed, cfg_opt.as_deref(), &state.bin_dir).await?;
    state.media.set_cached_probe(probe.clone());
    Ok(probe)
}

#[tauri::command]
fn get_media_tools_status(state: tauri::State<'_, AppState>) -> MediaToolsStatus {
    let ytdlp_cfg = state
        .config
        .lock()
        .map(|c| c.ytdlp_path.clone())
        .unwrap_or_default();
    let cfg_opt = (!ytdlp_cfg.trim().is_empty()).then_some(ytdlp_cfg);
    media_tools_status(cfg_opt.as_deref(), &state.bin_dir)
}

#[tauri::command]
async fn install_ytdlp(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<MediaToolsStatus, String> {
    let _path = install_ytdlp_binary(&state.bin_dir).await?;
    let status = get_media_tools_status(state);
    let _ = app.emit("media:tools-updated", &status);
    Ok(status)
}

#[tauri::command]
fn cancel_download(app: AppHandle, state: tauri::State<'_, AppState>, job_id: String) -> Result<(), String> {
    state.media.cancel_job(&job_id)?;
    file_downloads::cancel(&app, &job_id);
    emit_downloads(&app);
    Ok(())
}

#[tauri::command]
fn pause_download(app: AppHandle, job_id: String) {
    file_downloads::pause(&app, &job_id);
}

/// Show the engine's Keep/Delete warning for a program, in the tab it came from.
#[tauri::command]
async fn confirm_download(app: AppHandle, state: tauri::State<'_, AppState>, job_id: String) -> Result<(), String> {
    let tab = state.media.list_jobs().into_iter().find(|j| j.id == job_id).and_then(|j| j.tab_id);
    if let Some(tab) = tab {
        if !tab_is_shown(&app, &tab) {
            activate_tab_internal(&app, &tab)?;
            emit_browser_state(&app);
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        }
    }
    file_downloads::show_warning_for(&app, &job_id);
    Ok(())
}

#[tauri::command]
fn resume_download(app: AppHandle, job_id: String) {
    file_downloads::resume(&app, &job_id);
}

#[tauri::command]
fn open_downloaded_file(app: AppHandle, state: tauri::State<'_, AppState>, job_id: String) -> Result<(), String> {
    let job = state
        .media
        .list_jobs()
        .into_iter()
        .find(|j| j.id == job_id && j.status == "completed")
        .ok_or_else(|| "This download is not finished.".to_string())?;
    file_downloads::open_file(&app, std::path::Path::new(&job.output_path))
}

#[tauri::command]
fn stop_and_save_download(app: AppHandle, state: tauri::State<'_, AppState>, job_id: String) -> Result<(), String> {
    state.media.stop_and_save_job(&job_id)?;
    emit_downloads(&app);
    Ok(())
}

#[tauri::command]
fn clear_finished_downloads(app: AppHandle, state: tauri::State<'_, AppState>) {
    for j in state.media.list_jobs() {
        if j.is_file && j.can_resume && j.status == "failed" {
            file_downloads::cancel(&app, &j.id);
        }
    }
    state.media.clear_finished_jobs();
    emit_downloads(&app);
}

#[tauri::command]
fn open_download_folder(state: tauri::State<'_, AppState>, job_id: Option<String>) -> Result<(), String> {
    let target = job_id
        .and_then(|id| {
            state
                .media
                .list_jobs()
                .into_iter()
                .find(|j| j.id == id)
                .map(|j| j.output_path)
        })
        .unwrap_or_else(|| state.config.lock().unwrap_or_else(|e| e.into_inner()).download_dir.clone());

    #[cfg(target_os = "windows")]
    {
        let p = PathBuf::from(&target);
        if p.is_file() {
            // Explorer wants only the path quoted, not the whole argument.
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("explorer")
                .raw_arg(format!("/select,\"{}\"", p.display()))
                .spawn();
        } else {
            let _ = std::process::Command::new("explorer")
                .arg(&target)
                .spawn();
        }
    }
    Ok(())
}

#[tauri::command]
async fn play_media_in_libmpv(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    media_id: String,
    variant_url: Option<String>,
) -> Result<Tab, String> {
    let media = state
        .media
        .find_media(&media_id)
        .ok_or_else(|| "Media item no longer available".to_string())?;
    let (raw_play_url, raw_audio_url) = media::resolve_media_stream_pair(&media, variant_url);
    let relay_token = state.relay.register_session(media.headers);
    let play_url = state.relay.proxy_url(&relay_token, &raw_play_url);
    let audio_url = raw_audio_url.map(|au| state.relay.proxy_url(&relay_token, &au));
    let spec = MpvLaunchSpec {
        url: play_url,
        title: media.title.clone(),
        headers: HashMap::new(),
        audio_url,
        relay_token: Some(relay_token),
        log_file: state.bin_dir.parent().map(|d| {
            let logs = d.join("logs");
            let _ = std::fs::create_dir_all(&logs);
            logs.join("mpv.log").to_string_lossy().to_string()
        }),
    };

    let tab = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let mut t = mgr.new_tab_record(
            "about:blank".into(),
            Some(format!("▶ {}", media.title)),
            None,
            None,
            None,
            false,
        );
        t.url = internal_mpv_player_url(&t.id);
        t.mpv_active = false;
        t.mpv_launch = Some(spec);
        mgr.tabs.push(t.clone());
        t
    };

    activate_tab_internal(&app, &tab.id)?;
    Ok(tab)
}

#[tauri::command]
fn get_mpv_tab_launch(state: tauri::State<'_, AppState>, tab_id: String) -> Option<MpvLaunchSpec> {
    let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
    mgr.find_tab(&tab_id).and_then(|t| t.mpv_launch.clone())
}

// TabPaladin commands
#[tauri::command]
fn tabpaladin_status(state: tauri::State<'_, AppState>) -> TabPaladinSnapshot {
    let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
    state
        .tabpaladin
        .snapshot(&cfg.active_tabpaladin_url(), &cfg.active_tabpaladin_token())
}

fn tabpaladin_candidate_urls(cfg: &BrowserConfig) -> Vec<String> {
    let mut urls = Vec::new();
    let active = cfg.active_tabpaladin_url();
    if !active.trim().is_empty() {
        urls.push(active.clone());
    }
    for extra in [&cfg.tabpaladin_local_url, &cfg.tabpaladin_https_url] {
        let trimmed = extra.trim();
        if !trimmed.is_empty() && !urls.iter().any(|u| u == trimmed) {
            urls.push(trimmed.to_string());
        }
    }
    urls
}

#[tauri::command]
async fn tabpaladin_login(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    username: String,
    password: String,
    local_url: Option<String>,
    https_url: Option<String>,
) -> Result<TabPaladinSnapshot, String> {
    if config::PUBLIC {
        return Err("Not in this edition of Vesper.".to_string());
    }
    if username.trim().is_empty() && password.is_empty() {
        return connect_tabpaladin_via_home_inner(&app, &state, None, local_url, https_url).await;
    }

    let candidates = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(u) = local_url {
            cfg.tabpaladin_local_url = normalize_optional_http_url(&u)?;
        }
        if let Some(u) = https_url {
            cfg.tabpaladin_https_url = normalize_optional_http_url(&u)?;
        }
        let urls = tabpaladin_candidate_urls(&cfg);
        if urls.is_empty() {
            return Err("Enter a TabPaladin Local URL or HTTPS URL first.".to_string());
        }
        save_config(&state.config_path, &cfg)?;
        urls
    };

    let mut used_url = String::new();
    let mut token = None;
    let mut last_err = String::from("Failed to reach TabPaladin.");
    for url in candidates {
        match state.tabpaladin.login_password(&url, &username, &password).await {
            Ok(tok) => {
                used_url = url;
                token = Some(tok);
                break;
            }
            Err(err) if err.to_ascii_lowercase().contains("sign in on home") => {
                return connect_tabpaladin_via_home_inner(&app, &state, None, None, None).await;
            }
            Err(err) if err.starts_with("Failed to reach TabPaladin:") => {
                last_err = err;
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    let Some(token) = token else {
        return Err(last_err);
    };

    {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.tabpaladin_token = token.clone();
        save_config(&state.config_path, &cfg)?;
    }
    let snap = state.tabpaladin.snapshot(&used_url, &token);
    let _ = app.emit("tabpaladin:updated", &snap);
    emit_browser_state(&app);
    Ok(snap)
}

#[tauri::command]
async fn tabpaladin_connect_via_home(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    local_url: Option<String>,
    https_url: Option<String>,
) -> Result<TabPaladinSnapshot, String> {
    if config::PUBLIC {
        return Err("Not in this edition of Vesper.".to_string());
    }
    connect_tabpaladin_via_home_inner(&app, &state, None, local_url, https_url).await
}

#[tauri::command]
async fn tabpaladin_set_token(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    token: String,
    local_url: Option<String>,
    https_url: Option<String>,
) -> Result<TabPaladinSnapshot, String> {
    if config::PUBLIC {
        return Err("Not in this edition of Vesper.".to_string());
    }
    let clean = token.trim().to_string();
    if clean.is_empty() {
        return Err("Enter a TabPaladin session token.".to_string());
    }
    let candidates = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(u) = local_url {
            cfg.tabpaladin_local_url = normalize_optional_http_url(&u)?;
        }
        if let Some(u) = https_url {
            cfg.tabpaladin_https_url = normalize_optional_http_url(&u)?;
        }
        let urls = tabpaladin_candidate_urls(&cfg);
        if urls.is_empty() {
            return Err("Enter a TabPaladin Local URL or HTTPS URL first.".to_string());
        }
        save_config(&state.config_path, &cfg)?;
        urls
    };

    let mut snap_opt = None;
    let mut last_err = String::from("Failed to reach TabPaladin.");
    for url in candidates {
        match state.tabpaladin.sync(&url, &clean).await {
            Ok(snap) => {
                snap_opt = Some(snap);
                break;
            }
            Err(err) if err.starts_with("Failed to reach TabPaladin:") => {
                last_err = err;
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    let Some(snap) = snap_opt else {
        return Err(last_err);
    };

    {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.tabpaladin_token = clean;
        save_config(&state.config_path, &cfg)?;
    }
    let _ = app.emit("tabpaladin:updated", &snap);
    emit_browser_state(&app);
    Ok(snap)
}

/// Start the built-in TabPaladin (tp_local.rs) if it is not running yet,
/// and keep the port and key it uses in the config.
fn start_builtin_tabpaladin(app: &AppHandle, state: &AppState) -> Result<(), String> {
    let (port, mut token) = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        (cfg.tabpaladin_builtin_port, cfg.tabpaladin_builtin_token.clone())
    };
    if token.is_empty() {
        token = tp_local::new_token();
    }
    let data_file = state.config_path.with_file_name("tabpaladin-local.json");
    let web_dir = app
        .path()
        .resource_dir()
        .ok()
        .map(|d| d.join("tabpaladin-web"))
        .filter(|d| d.join("index.html").exists());
    // Run straight from the source tree (a debug build): the copy there.
    #[cfg(debug_assertions)]
    let web_dir = web_dir.or_else(|| Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tabpaladin-web")));
    let web_dir = web_dir.ok_or_else(|| "The TabPaladin web app is missing from Vesper's files.".to_string())?;
    let server = tp_local::start(data_file, web_dir, token.clone(), port)?;
    let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
    if cfg.tabpaladin_builtin_port != server.port || cfg.tabpaladin_builtin_token != token {
        cfg.tabpaladin_builtin_port = server.port;
        cfg.tabpaladin_builtin_token = token;
        save_config(&state.config_path, &cfg)?;
    }
    Ok(())
}

/// Switch between TabPaladin on this computer and TabPaladin on a server.
/// Workflows that are open come from the other place: their tabs stay, as
/// ordinary groups.
#[tauri::command]
async fn tabpaladin_set_builtin(app: AppHandle, state: tauri::State<'_, AppState>, on: bool) -> Result<TabPaladinSnapshot, String> {
    if config::PUBLIC && !on {
        return Err("Not in this edition of Vesper.".to_string());
    }
    if on {
        start_builtin_tabpaladin(&app, &state)?;
    }
    let (tp_url, token, connected) = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        if cfg.tabpaladin_builtin == on {
            return Ok(state.tabpaladin.snapshot(&cfg.active_tabpaladin_url(), &cfg.active_tabpaladin_token()));
        }
        cfg.tabpaladin_builtin = on;
        save_config(&state.config_path, &cfg)?;
        (cfg.active_tabpaladin_url(), cfg.active_tabpaladin_token(), cfg.is_tabpaladin_connected())
    };
    state.tabpaladin.clear();
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.active_workflow_group_id = None;
        for g in &mut mgr.groups {
            g.workflow_id = None;
            g.workflow_root_id = None;
            g.dirty = false;
        }
        for t in &mut mgr.tabs {
            t.workflow_id = None;
            t.bookmark_id = None;
        }
        if mgr.sidebar_panel == "tabpaladin" && !connected {
            mgr.sidebar_panel = "settings".to_string();
        }
    }
    let snap = if connected {
        match state.tabpaladin.sync(&tp_url, &token).await {
            Ok(s) => s,
            Err(_) => state.tabpaladin.snapshot(&tp_url, &token),
        }
    } else {
        state.tabpaladin.snapshot(&tp_url, &token)
    };
    persist_session_now(&app);
    let _ = app.emit("tabpaladin:updated", &snap);
    emit_browser_state(&app);
    sync_visible(&app);
    Ok(snap)
}

#[tauri::command]
fn tabpaladin_disconnect(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<TabPaladinSnapshot, String> {
    let tp_url = {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.tabpaladin_token.clear();
        save_config(&state.config_path, &cfg)?;
        cfg.active_tabpaladin_url()
    };
    state.tabpaladin.clear();
    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if mgr.sidebar_panel == "tabpaladin" {
            mgr.sidebar_panel = "settings".to_string();
        }
    }
    let snap = state.tabpaladin.snapshot(&tp_url, "");
    let _ = app.emit("tabpaladin:updated", &snap);
    emit_browser_state(&app);
    Ok(snap)
}

#[tauri::command]
async fn tabpaladin_sync(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<TabPaladinSnapshot, String> {
    let (tp_url, token) = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        (cfg.active_tabpaladin_url(), cfg.active_tabpaladin_token())
    };
    let snap = state.tabpaladin.sync(&tp_url, &token).await?;
    let _ = app.emit("tabpaladin:updated", &snap);
    Ok(snap)
}

/// Put a workflow's tabs back the way they were arranged when it was saved.
/// Returns the tab in the first pane.
fn restore_workflow_layout(
    mgr: &mut TabManager,
    group: &mut TabGroup,
    created: &[tabs::Tab],
    saved_layout: Option<Value>,
) -> Option<String> {
    let view = saved_layout
        .and_then(|v| serde_json::from_value::<SplitNode>(v).ok())
        .and_then(|v| {
            v.tidy().map_ids(&|bid| {
                created.iter().find(|t| t.bookmark_id.as_deref() == Some(bid)).map(|t| t.id.clone())
            })
        })
        .filter(|v| v.cell_count() >= 2 && !v.leaf_ids().is_empty())?;
    let first_pane = view.leaf_ids().into_iter().next();
    if let Some(g) = mgr.groups.iter_mut().find(|g| g.id == group.id) {
        g.view = Some(view.clone());
        g.layout = Some("custom".to_string());
    }
    group.view = Some(view);
    group.layout = Some("custom".to_string());
    first_pane
}

#[tauri::command]
async fn tabpaladin_open_workflow(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    workflow_id: String,
    wake_first: Option<bool>,
) -> Result<TabGroup, String> {
    let wf = state
        .tabpaladin
        .get_workflow(&workflow_id)
        .ok_or_else(|| "Workflow not found in synced TabPaladin tree".to_string())?;
    let items: Vec<(String, String, String)> = wf
        .tabs
        .iter()
        .map(|t| (t.id.clone(), t.title.clone(), t.url.clone()))
        .collect();

    let saved_layout = state.tabpaladin.layout_for(&wf.id);
    let (group, created, first_pane) = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let (mut group, created) = mgr.open_lazy_workflow(wf.title, wf.id, wf.root_id, items);
        let first_pane = restore_workflow_layout(&mut mgr, &mut group, &created, saved_layout);
        note_workflow_views(&mut mgr);
        (group, created, first_pane)
    };

    for tab in &created {
        spawn_favicon_fetch(app.clone(), tab.id.clone(), tab.url.clone());
    }
    if wake_first.unwrap_or(false) {
        // With a saved layout, show the layout; otherwise the first tab.
        if let Some(first) = first_pane.or_else(|| created.first().map(|t| t.id.clone())) {
            let _ = activate_tab_internal(&app, &first);
            sync_visible(&app);
        }
    }
    persist_session_now(&app);
    emit_browser_state(&app);
    Ok(group)
}

#[tauri::command]
async fn tabpaladin_save_group_as_workflow(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    title: String,
    group_id: Option<String>,
) -> Result<TabPaladinSnapshot, String> {
    let (tp_url, token) = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        (cfg.active_tabpaladin_url(), cfg.active_tabpaladin_token())
    };

    let (target_gid, tp_tabs) = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let gid = match group_id {
            Some(g) => g,
            None => mgr.create_group_record(title.clone(), None, None, None).id,
        };
        let group_exists = mgr.groups.iter().any(|g| g.id == gid);
        let mut list = Vec::new();
        for t in &mut mgr.tabs {
            if (t.group_id.as_deref() == Some(gid.as_str()) || !group_exists)
                && (t.url.starts_with("http://") || t.url.starts_with("https://"))
                && !t.url.contains("tauri.localhost")
            {
                t.group_id = Some(gid.clone());
                let bid = t.bookmark_id.clone().unwrap_or_else(random_tp_id);
                t.bookmark_id = Some(bid.clone());
                list.push(TpWorkflowTab {
                    id: bid,
                    title: t.title.clone(),
                    url: t.url.clone(),
                });
            }
        }
        (gid, list)
    };

    if tp_tabs.is_empty() {
        return Err("No web (http/https) tabs in this group to save as a workflow.".to_string());
    }

    let (wf_id, root_id) = state
        .tabpaladin
        .save_new_workflow(&tp_url, &token, title.clone(), tp_tabs)
        .await?;
    let layout = {
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        workflow_layout_value(&mgr, &target_gid)
    };
    let layout_result = state.tabpaladin.save_layout(&tp_url, &token, &wf_id, layout).await;

    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(g) = mgr.groups.iter_mut().find(|g| g.id == target_gid) {
            g.title = title;
            g.workflow_id = Some(wf_id.clone());
            g.workflow_root_id = Some(root_id);
        }
        // What is saved now is the starting point for "changed since".
        note_workflow_views(&mut mgr);
        if let Some(g) = mgr.groups.iter_mut().find(|g| g.id == target_gid) {
            g.dirty = false;
        }
        for t in &mut mgr.tabs {
            if t.group_id.as_deref() == Some(target_gid.as_str()) {
                t.workflow_id = Some(wf_id.clone());
            }
        }
    }
    persist_session_now(&app);
    emit_browser_state(&app);
    let snap = state.tabpaladin.snapshot(&tp_url, &token);
    let _ = app.emit("tabpaladin:updated", &snap);
    layout_result.map_err(|e| format!("The workflow is saved, but its layout is not: {e}"))?;
    Ok(snap)
}

#[tauri::command]
async fn tabpaladin_update_workflow(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    group_id: String,
) -> Result<TabPaladinSnapshot, String> {
    let (tp_url, token) = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        (cfg.active_tabpaladin_url(), cfg.active_tabpaladin_token())
    };

    let (wf_id, tp_tabs) = {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let g = mgr
            .groups
            .iter()
            .find(|g| g.id == group_id)
            .ok_or_else(|| "Group not found".to_string())?;
        let wf_id = g
            .workflow_id
            .clone()
            .ok_or_else(|| "This group is not linked to a TabPaladin workflow yet.".to_string())?;
        let mut tabs_out = Vec::new();
        for t in &mut mgr.tabs {
            if t.group_id.as_deref() == Some(group_id.as_str())
                && (t.url.starts_with("http://") || t.url.starts_with("https://"))
                && !t.url.contains("tauri.localhost")
            {
                let bid = t.bookmark_id.clone().unwrap_or_else(random_tp_id);
                t.bookmark_id = Some(bid.clone());
                t.workflow_id = Some(wf_id.clone());
                tabs_out.push(TpWorkflowTab {
                    id: bid,
                    title: t.title.clone(),
                    url: t.url.clone(),
                });
            }
        }
        (wf_id, tabs_out)
    };

    let snap = state
        .tabpaladin
        .update_workflow(&tp_url, &token, &wf_id, tp_tabs)
        .await?;
    let layout = {
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        workflow_layout_value(&mgr, &group_id)
    };
    let layout_result = state.tabpaladin.save_layout(&tp_url, &token, &wf_id, layout).await;

    {
        let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        note_workflow_views(&mut mgr);
        if let Some(g) = mgr.groups.iter_mut().find(|g| g.id == group_id) {
            g.dirty = layout_result.is_err();
        }
    }
    persist_session_now(&app);
    emit_browser_state(&app);
    let _ = app.emit("tabpaladin:updated", &snap);
    layout_result.map_err(|e| format!("The tabs are synced, but the layout is not: {e}"))?;
    Ok(snap)
}

#[tauri::command]
async fn tabpaladin_save_tab_bookmark(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    tab_id: Option<String>,
) -> Result<TabPaladinSnapshot, String> {
    let (tp_url, token) = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        (cfg.active_tabpaladin_url(), cfg.active_tabpaladin_token())
    };
    let (title, url) = {
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        let tid = tab_id.or_else(|| mgr.active_tab_id.clone()).ok_or_else(|| "No active tab".to_string())?;
        let t = mgr.find_tab(&tid).ok_or_else(|| "Tab not found".to_string())?;
        (t.title.clone(), t.url.clone())
    };
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err("Only http/https web pages can be bookmarked.".into());
    }
    let snap = state
        .tabpaladin
        .save_single_bookmark(&tp_url, &token, title, url)
        .await?;
    let _ = app.emit("tabpaladin:updated", &snap);
    Ok(snap)
}

#[tauri::command]
async fn tp_bridge_request(
    webview: tauri::Webview,
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    op: String,
    body: Value,
) -> Result<Value, String> {
    let caller_label = webview.label().to_string();
    let cfg_tp_url = state
        .config
        .lock()
        .map(|c| c.active_tabpaladin_url())
        .unwrap_or_default();
    // Any program can serve a page on this computer: only Vesper's own
    // TabPaladin (or the one set up in Settings) gets to see the tabs.
    if let Ok(at) = webview.url() {
        if matches!(at.host_str(), Some("127.0.0.1")) && !same_origin(at.as_str(), &cfg_tp_url) {
            return Err("This page is not Vesper's TabPaladin.".to_string());
        }
    }
    let caller_origin = body
        .get("origin")
        .and_then(|v| v.as_str())
        .or_else(|| body.get("_callerOrigin").and_then(|v| v.as_str()))
        .and_then(origin_of)
        .or_else(|| origin_of(&cfg_tp_url))
        .ok_or_else(|| "Missing TabPaladin server origin".to_string())?;

    let build_list = |mgr: &TabManager| -> Vec<TpSnapshotTab> {
        let mut out = Vec::new();
        for (idx, t) in mgr.tabs.iter().enumerate() {
            if !url_allowed(&t.url) {
                continue;
            }
            if webview_label(&t.id) == caller_label {
                continue;
            }
            if same_origin(&t.url, &caller_origin) {
                continue;
            }
            out.push(TpSnapshotTab {
                tab_id: t.numeric_id,
                url: t.url.clone(),
                title: t.title.clone(),
                pinned: t.pinned,
                active: mgr.active_tab_id.as_deref() == Some(&t.id),
                index: idx,
                saveable: true,
            });
        }
        out
    };

    match op.as_str() {
        "cs.attach" => {
            let server_id = state.tp_bridge.fetch_or_cached_server_id(&caller_origin).await;
            let caller_num_id = {
                let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                mgr.tabs
                    .iter()
                    .find(|t| webview_label(&t.id) == caller_label)
                    .map(|t| t.numeric_id)
                    .unwrap_or(999_999)
            };
            let removals_count = state.tp_bridge.pending_removals_count(&caller_origin);
            Ok(json!({
                "protocol": { "min": 1, "max": 1 },
                "helperId": "vesper-native",
                "helperVersion": "1.15.2",
                "browser": "Vesper",
                "ops": [
                    "session.report",
                    "options.open",
                    "videoSeek.status",
                    "tabs.listWindow",
                    "windows.list",
                    "tabs.active",
                    "tabs.snapshot",
                    "tabs.closeSnapshot",
                    "windows.openWorkflow",
                    "windows.openUrls",
                    "removals.take",
                    "removals.ack",
                    "track.untrack",
                    "youtube.playlist",
                    "feed.open"
                ],
                "self": { "tabId": caller_num_id, "windowId": 1, "windowType": "normal" },
                "serverOrigin": caller_origin,
                "serverId": server_id,
                "perms": { "bookmarks": true, "allSites": true },
                "pending": { "removals": removals_count, "actions": 0, "bookmarksStaged": false }
            }))
        }
        "tabs.listWindow" => {
            let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            let list = build_list(&mgr);
            Ok(json!({ "windowId": 1, "type": "normal", "tabs": list }))
        }
        "windows.list" => {
            let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            let list = build_list(&mgr);
            let title = list
                .iter()
                .find(|t| t.active)
                .or_else(|| list.first())
                .map(|t| t.title.clone())
                .unwrap_or_else(|| "Vesper".to_string());
            Ok(json!([{
                "windowId": 1,
                "type": "normal",
                "tabCount": list.len(),
                "title": title
            }]))
        }
        "tabs.active" => {
            let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
            let active_allowed = mgr.active_tab_id.as_deref().and_then(|id| mgr.find_tab(id)).filter(|t| {
                url_allowed(&t.url)
                    && webview_label(&t.id) != caller_label
                    && !same_origin(&t.url, &caller_origin)
            });
            let fallback = active_allowed.or_else(|| {
                mgr.last_non_tp_tab_id
                    .as_deref()
                    .and_then(|id| mgr.find_tab(id))
                    .filter(|t| url_allowed(&t.url) && !same_origin(&t.url, &caller_origin))
            });
            if let Some(t) = fallback {
                Ok(json!({
                    "tabId": t.numeric_id,
                    "url": t.url,
                    "title": t.title,
                    "pinned": t.pinned,
                    "active": true,
                    "index": 0,
                    "saveable": true
                }))
            } else {
                Ok(Value::Null)
            }
        }
        "tabs.snapshot" => {
            let purpose = body
                .get("purpose")
                .and_then(|v| v.as_str())
                .unwrap_or("file")
                .to_string();
            if purpose != "save-window" && purpose != "file" {
                return Err("Invalid snapshot purpose.".to_string());
            }
            let tabs = {
                let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                build_list(&mgr)
            };
            let snap = state.tp_bridge.store_snapshot(purpose, tabs);
            Ok(json!({
                "snapshotId": snap.snapshot_id,
                "windowId": snap.window_id,
                "tabs": snap.tabs
            }))
        }
        "tabs.closeSnapshot" => {
            let snapshot_id = body
                .get("snapshotId")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing snapshotId".to_string())?;
            let tab_ids: Vec<u32> = body
                .get("tabIds")
                .and_then(|v| v.as_array())
                .ok_or_else(|| "Missing tabIds".to_string())?
                .iter()
                .filter_map(|v| v.as_u64().map(|n| n as u32))
                .collect();
            let expected = body
                .get("expectedCount")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .unwrap_or(tab_ids.len());
            if expected != tab_ids.len() || tab_ids.len() > 500 {
                return Err("Saved tab count does not match; all tabs were kept.".to_string());
            }

            let snap = state.tp_bridge.take_snapshot_if_valid(snapshot_id)?;
            let mut to_close: Vec<(u32, String)> = Vec::new();
            let mut kept: Vec<Value> = Vec::new();
            {
                let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                for num_id in &tab_ids {
                    let Some(saved) = snap.tabs.iter().find(|t| t.tab_id == *num_id) else {
                        kept.push(json!({ "tabId": num_id, "reason": "gone" }));
                        continue;
                    };
                    let Some(cur) = mgr.tabs.iter().find(|t| t.numeric_id == *num_id) else {
                        kept.push(json!({ "tabId": num_id, "reason": "gone" }));
                        continue;
                    };
                    let is_active = mgr.active_tab_id.as_deref() == Some(&cur.id);
                    if webview_label(&cur.id) == caller_label {
                        kept.push(json!({ "tabId": num_id, "reason": "caller" }));
                    } else if same_origin(&cur.url, &caller_origin) {
                        kept.push(json!({ "tabId": num_id, "reason": "server" }));
                    } else if !url_allowed(&cur.url) {
                        kept.push(json!({ "tabId": num_id, "reason": "privileged" }));
                    } else if !same_page(&cur.url, &saved.url) {
                        kept.push(json!({ "tabId": num_id, "reason": "navigated" }));
                    } else if snap.purpose == "file" && cur.pinned {
                        kept.push(json!({ "tabId": num_id, "reason": "pinned" }));
                    } else if snap.purpose == "file" && is_active {
                        kept.push(json!({ "tabId": num_id, "reason": "active" }));
                    } else {
                        to_close.push((*num_id, cur.id.clone()));
                    }
                }
            }

            let mut closed: Vec<u32> = Vec::new();
            for (num_id, uuid) in to_close {
                if close_tab_internal(&app, &uuid).is_ok() {
                    closed.push(num_id);
                } else {
                    kept.push(json!({ "tabId": num_id, "reason": "gone" }));
                }
            }
            state.tp_bridge.remove_snapshot(snapshot_id);
            Ok(json!({ "closed": closed, "kept": kept }))
        }
        "windows.openWorkflow" => {
            let wf_id = body
                .get("workflowId")
                .and_then(|v| v.as_str())
                .unwrap_or("wf")
                .to_string();
            let title = body
                .get("title")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| state.tabpaladin.get_workflow(&wf_id).map(|w| w.title))
                .unwrap_or_else(|| "Workflow".to_string());
            let items: Vec<(String, String, String)> = body
                .get("items")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|i| {
                            let u = i.get("url")?.as_str()?;
                            if !url_allowed(u) {
                                return None;
                            }
                            Some((
                                i.get("bookmarkId")?.as_str()?.to_string(),
                                i.get("title").and_then(|v| v.as_str()).unwrap_or("Tab").to_string(),
                                u.to_string(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();

            let saved_layout = state.tabpaladin.layout_for(&wf_id);
            let (group, created) = {
                let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                let (mut group, created) = mgr.open_lazy_workflow(title, wf_id.clone(), None, items);
                restore_workflow_layout(&mut mgr, &mut group, &created, saved_layout);
                note_workflow_views(&mut mgr);
                (group, created)
            };
            if let Some(account) = body.get("account").filter(|a| !a.is_null()) {
                let tracked: Vec<(String, TrackedWebTab)> = created
                    .iter()
                    .filter_map(|t| {
                        Some((
                            t.id.clone(),
                            TrackedWebTab {
                                workflow_id: wf_id.clone(),
                                bookmark_id: t.bookmark_id.clone()?,
                                url: t.url.clone(),
                                origin: caller_origin.clone(),
                                account: account.clone(),
                            },
                        ))
                    })
                    .collect();
                state.tp_bridge.track_workflow_tabs(tracked);
            }
            for t in &created {
                spawn_favicon_fetch(app.clone(), t.id.clone(), t.url.clone());
            }
            persist_session_now(&app);
            emit_browser_state(&app);
            Ok(json!({
                "windowId": 1,
                "groupId": group.id,
                "opened": created.iter().map(|t| json!({ "tabId": t.numeric_id, "bookmarkId": t.bookmark_id })).collect::<Vec<_>>(),
                "failed": []
            }))
        }
        "windows.openUrls" => {
            let mode = body
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("new-window");
            let urls: Vec<String> = body
                .get("urls")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .take(500)
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .filter(|u| url_allowed(u))
                        .collect()
                })
                .unwrap_or_default();
            if urls.is_empty() {
                return Err("No valid http/https URLs provided.".to_string());
            }
            let mut opened = Vec::new();
            let mut failed = Vec::new();
            for (idx, u) in urls.into_iter().enumerate() {
                let lazy = !(mode == "new-window" && idx == 0);
                match create_and_maybe_activate_tab(&app, Some(u.clone()), None, lazy, None) {
                    Ok(t) => opened.push(json!({ "tabId": t.numeric_id })),
                    Err(e) => failed.push(json!({ "url": u, "error": e })),
                }
            }
            Ok(json!({ "windowId": 1, "opened": opened, "failed": failed }))
        }
        "removals.take" => {
            let account = body
                .get("account")
                .cloned()
                .ok_or_else(|| "Missing account".to_string())?;
            let entries = state.tp_bridge.take_removals(&caller_origin, &account);
            Ok(serde_json::to_value(entries).unwrap_or_else(|_| json!([])))
        }
        "removals.ack" => {
            let qids: Vec<String> = body
                .get("qids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let count = state.tp_bridge.ack_removals(&caller_origin, &qids);
            Ok(json!({ "acknowledged": count }))
        }
        "track.untrack" => {
            let account = body
                .get("account")
                .cloned()
                .ok_or_else(|| "Missing account".to_string())?;
            let wf_id = body
                .get("workflowId")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing workflowId".to_string())?;
            let count = state
                .tp_bridge
                .untrack_workflow(&caller_origin, wf_id, &account);
            Ok(json!({ "untracked": count }))
        }
        "youtube.playlist" => {
            let mut ids: Vec<String> = Vec::new();
            let mut shorts: Vec<bool> = Vec::new();
            if let Some(videos) = body.get("videos").and_then(|v| v.as_array()) {
                for v in videos {
                    if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
                        let yt_url = format!("https://www.youtube.com/watch?v={id}");
                        if extract_youtube_video_id(&yt_url).is_some() && !ids.iter().any(|x| x == id) {
                            ids.push(id.to_string());
                            shorts.push(v.get("short").and_then(|b| b.as_bool()).unwrap_or(true));
                        }
                    }
                    if ids.len() >= 5000 {
                        break;
                    }
                }
            } else if let Some(id_arr) = body.get("ids").and_then(|v| v.as_array()) {
                for v in id_arr {
                    if let Some(id) = v.as_str() {
                        let yt_url = format!("https://www.youtube.com/shorts/{id}");
                        if extract_youtube_video_id(&yt_url).is_some() && !ids.iter().any(|x| x == id) {
                            ids.push(id.to_string());
                            shorts.push(true);
                        }
                    }
                    if ids.len() >= 5000 {
                        break;
                    }
                }
            }
            if ids.is_empty() {
                return Err("No YouTube videos in this folder.".to_string());
            }
            let title = body
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("YouTube")
                .chars()
                .take(200)
                .collect::<String>();
            let first_url = youtube_watch_url(&ids, &shorts, 0);
            let tab = create_and_maybe_activate_tab(&app, Some(first_url), None, false, None)?;
            let count = ids.len();
            state
                .tp_bridge
                .set_youtube_playlist(webview_label(&tab.id), title, ids, shorts);
            {
                let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                mgr.tp_panel_open = false;
            }
            relayout(&app);
            emit_browser_state(&app);
            Ok(json!({ "tabId": tab.numeric_id, "count": count }))
        }
        "feed.open" => {
            let mut keys: Vec<String> = Vec::new();
            if let Some(urls) = body.get("urls").and_then(|v| v.as_array()) {
                for u in urls {
                    if let Some(raw) = u.as_str().filter(|s| s.len() <= 2048) {
                        if let Some(k) = extract_feed_post_key(raw) {
                            if !keys.iter().any(|existing| tp_bridge::same_feed_key(existing, &k)) {
                                keys.push(k);
                            }
                        }
                    }
                    if keys.len() >= 5000 {
                        break;
                    }
                }
            }
            if keys.is_empty() {
                return Err("No X or Instagram posts in this folder.".to_string());
            }
            let title = body
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Feed")
                .chars()
                .take(200)
                .collect::<String>();
            let first_url = feed_url_for(&keys[0]);
            let tab = create_and_maybe_activate_tab(&app, Some(first_url), None, false, None)?;
            let count = keys.len();
            state
                .tp_bridge
                .set_feed(webview_label(&tab.id), title, keys);
            {
                let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                mgr.tp_panel_open = false;
            }
            relayout(&app);
            emit_browser_state(&app);
            Ok(json!({ "tabId": tab.numeric_id, "count": count }))
        }
        "options.open" => {
            {
                let mut mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
                mgr.tp_panel_open = false;
                mgr.sidebar_panel = "settings".to_string();
                mgr.sidebar_open = true;
            }
            relayout(&app);
            emit_browser_state(&app);
            Ok(json!({ "opened": true }))
        }
        "videoSeek.status" => Ok(json!({ "enabled": true })),
        "session.report" => Ok(json!({ "reported": true })),
        _ => Ok(json!({ "ok": true })),
    }
}

#[tauri::command]
async fn tp_open_save(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    url: String,
    title: Option<String>,
) -> Result<Value, String> {
    let trimmed = url.trim();
    if (!trimmed.starts_with("http://") && !trimmed.starts_with("https://")) || trimmed.len() > 4096 {
        return Err("Only web pages can be saved.".to_string());
    }
    let tp_url = {
        let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.active_tabpaladin_url()
    };
    if tp_url.trim().is_empty() {
        return Err("Configure TabPaladin URL in Settings first.".to_string());
    }
    let clean_title: String = title.unwrap_or_default().chars().take(500).collect();
    let mut target_url = url::Url::parse(tp_url.trim_end_matches('/'))
        .map_err(|e| format!("Invalid TabPaladin URL: {e}"))?;
    target_url
        .query_pairs_mut()
        .append_pair("share", "1")
        .append_pair("url", trimmed)
        .append_pair("title", &clean_title);

    if let Some(existing) = app.get_webview_window("tp-save") {
        let _ = existing.close();
    }

    let (x_pos, y_pos) = if let Some(main_win) = app.get_window("main") {
        let scale = main_win.scale_factor().unwrap_or(1.0).max(0.5);
        let pos = main_win.outer_position().unwrap_or(PhysicalPosition::new(80, 80));
        let size = main_win.outer_size().unwrap_or(PhysicalSize::new(1280, 800));
        let left = (pos.x as f64 / scale) + ((size.width as f64 / scale) - 520.0).max(0.0);
        let top = (pos.y as f64 / scale) + 80.0;
        (Some(left.max(0.0)), Some(top.max(0.0)))
    } else {
        (None, None)
    };

    let mut builder = WebviewWindowBuilder::new(&app, "tp-save", WebviewUrl::External(target_url))
        .title("Save to TabPaladin")
        .inner_size(480.0, 720.0)
        .initialization_script(CONTENT_TAB_INIT_JS);
    if let (Some(lx), Some(ty)) = (x_pos, y_pos) {
        builder = builder.position(lx, ty);
    }
    #[cfg(target_os = "windows")]
    {
        builder = builder.browser_extensions_enabled(true);
    }
    let _popup = builder
        .build()
        .map_err(|e| format!("Failed to open Save to TabPaladin popup: {e}"))?;

    Ok(json!({ "ok": true }))
}

#[tauri::command]
fn tp_youtube_playlist_msg(
    webview: tauri::Webview,
    state: tauri::State<'_, AppState>,
    op: String,
    url: String,
    dir: Option<i32>,
    to: Option<usize>,
) -> Value {
    state
        .tp_bridge
        .youtube_playlist_msg(webview.label(), &op, &url, dir, to)
}

#[tauri::command]
fn tp_feed_msg(
    webview: tauri::Webview,
    state: tauri::State<'_, AppState>,
    op: String,
    url: String,
    dir: Option<i32>,
    to: Option<usize>,
) -> Value {
    state
        .tp_bridge
        .feed_msg(webview.label(), &op, &url, dir, to)
}

// Bitwarden commands
#[tauri::command]
fn bitwarden_status(state: tauri::State<'_, AppState>) -> BitwardenStatus {
    let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
    state
        .bitwarden
        .status(&cfg.bitwarden_server_url, &cfg.bitwarden_email)
}

#[tauri::command]
async fn bitwarden_login(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    server_url: String,
    email: String,
    master_password: String,
    two_factor_provider: Option<String>,
    two_factor_token: Option<String>,
) -> Result<BitwardenStatus, String> {
    let status = state
        .bitwarden
        .login(
            server_url.clone(),
            email.clone(),
            master_password,
            two_factor_provider,
            two_factor_token,
        )
        .await?;
    {
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.bitwarden_server_url = bitwarden::normalize_bw_server(&server_url);
        cfg.bitwarden_email = email.trim().to_string();
        save_config(&state.config_path, &cfg)?;
    }
    let _ = app.emit("bitwarden:updated", &status);
    Ok(status)
}

#[tauri::command]
fn bitwarden_unlock(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    master_password: String,
) -> Result<BitwardenStatus, String> {
    let st = state.bitwarden.unlock(&master_password)?;
    let _ = app.emit("bitwarden:updated", &st);
    Ok(st)
}

#[tauri::command]
fn bitwarden_lock(app: AppHandle, state: tauri::State<'_, AppState>) -> BitwardenStatus {
    state.bitwarden.lock();
    let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
    let st = state
        .bitwarden
        .status(&cfg.bitwarden_server_url, &cfg.bitwarden_email);
    let _ = app.emit("bitwarden:updated", &st);
    st
}

#[tauri::command]
fn bitwarden_logout(app: AppHandle, state: tauri::State<'_, AppState>) -> BitwardenStatus {
    state.bitwarden.logout();
    let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
    let st = state
        .bitwarden
        .status(&cfg.bitwarden_server_url, &cfg.bitwarden_email);
    let _ = app.emit("bitwarden:updated", &st);
    st
}

#[tauri::command]
async fn bitwarden_sync(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<BitwardenStatus, String> {
    let st = state.bitwarden.sync().await?;
    let _ = app.emit("bitwarden:updated", &st);
    Ok(st)
}

#[tauri::command]
fn bitwarden_list_matches(state: tauri::State<'_, AppState>, url: Option<String>) -> Vec<BitwardenCipherSummary> {
    let target_url = url.unwrap_or_else(|| {
        let mgr = state.tabs.lock().unwrap_or_else(|e| e.into_inner());
        mgr.active_tab_id
            .as_deref()
            .and_then(|id| mgr.find_tab(id))
            .map(|t| t.url.clone())
            .unwrap_or_default()
    });
    state.bitwarden.list_matches(&target_url)
}

#[tauri::command]
fn bitwarden_search(state: tauri::State<'_, AppState>, query: String) -> Vec<BitwardenCipherSummary> {
    state.bitwarden.search(&query)
}

#[tauri::command]
fn bitwarden_get_totp(state: tauri::State<'_, AppState>, cipher_id: String) -> Result<TotpCode, String> {
    state.bitwarden.get_totp(&cipher_id)
}

#[tauri::command]
fn bitwarden_copy_field(
    state: tauri::State<'_, AppState>,
    cipher_id: String,
    field: String,
) -> Result<String, String> {
    if field == "totp" {
        return Ok(state.bitwarden.get_totp(&cipher_id)?.code);
    }
    let (user, pass) = state.bitwarden.get_credentials(&cipher_id)?;
    Ok(if field == "username" { user } else { pass })
}

#[tauri::command]
async fn bitwarden_autofill_active_tab(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    cipher_id: String,
) -> Result<(), String> {
    let tid = state
        .tabs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .active_tab_id
        .clone()
        .ok_or_else(|| "No active tab".to_string())?;
    let (username, password) = state.bitwarden.get_credentials(&cipher_id)?;
    let wv = app
        .get_webview(&webview_label(&tid))
        .ok_or_else(|| "Active tab is not awake".to_string())?;
    let script = bitwarden::build_autofill_script(&username, &password);
    wv.eval(script)
        .map_err(|e| format!("Autofill injection failed: {e}"))?;
    let _ = wv.set_focus();
    Ok(())
}

#[tauri::command]
fn bitwarden_generate_password(
    length: Option<usize>,
    upper: Option<bool>,
    lower: Option<bool>,
    digits: Option<bool>,
    symbols: Option<bool>,
) -> String {
    bitwarden::generate_password(
        length.unwrap_or(20),
        upper.unwrap_or(true),
        lower.unwrap_or(true),
        digits.unwrap_or(true),
        symbols.unwrap_or(true),
    )
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut builder = tauri::Builder::default().plugin(tauri_plugin_libmpv::init());
    if config::PUBLIC {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }
    builder
        .on_menu_event(|app, event| {
            let id = event.id().as_ref().to_string();
            if id.starts_with("split-") {
                handle_split_menu(app, &id);
            } else if id.starts_with("pane-") {
                handle_pane_menu(app, &id);
            } else if id.starts_with("ctx:") {
                let _ = app.emit("ctx-menu:choice", id);
            }
        })
        .setup(|app| {
            let base_dir = app.path().app_data_dir()?;
            // VESPER_PROFILE=<name> runs a separate instance with its own
            // tabs, groups and settings (profiles/<name>), for trying things
            // out without touching the real session.
            let profile = std::env::var("VESPER_PROFILE")
                .ok()
                .map(|p| p.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect::<String>())
                .filter(|p| !p.is_empty());
            let data_dir = match &profile {
                Some(p) => base_dir.join("profiles").join(p),
                None => base_dir.clone(),
            };
            let _ = fs::create_dir_all(&data_dir);
            let config_path = data_dir.join("browser-config.json");
            let session_path = data_dir.join("session.json");
            history::init(data_dir.join("history.json"));
            let favicon_dir = data_dir.join("favicons");
            if let Ok(res) = app.path().resource_dir() {
                media::set_bundled_tools_dir(res.join("tools"));
            }
            let bin_dir = base_dir.join("bin");
            let _ = fs::create_dir_all(&favicon_dir);
            let _ = fs::create_dir_all(&bin_dir);

            let cfg = load_config(&config_path);
            let adblock = AdblockService::new(&data_dir);
            let media = Arc::new(MediaService::new());
            let tabpaladin = TabPaladinService::new();
            let tp_bridge = Arc::new(TpBridgeState::new());
            let bitwarden = BitwardenService::new(&data_dir);
            let relay = stream_relay::MediaRelay::start();

            let (media_tx, mut media_rx) = mpsc::unbounded_channel::<MediaCandidate>();
            let (state_dirty_tx, mut state_dirty_rx) = mpsc::unbounded_channel::<()>();
            let (focus_tx, mut focus_rx) = mpsc::unbounded_channel::<String>();

            let mut tab_mgr = TabManager::new();
            if let Some(snap) = TabManager::load_session(&session_path) {
                tab_mgr.restore_from_snapshot(snap);
            } else {
                let first = tab_mgr.new_tab_record(
                    internal_newtab_url(),
                    Some("New Tab".to_string()),
                    None,
                    None,
                    None,
                    false,
                );
                tab_mgr.active_tab_id = Some(first.id.clone());
                tab_mgr.tabs.push(first);
            }

            let initial_active = tab_mgr.active_tab_id.clone();
            let restored_tabs = tab_mgr.tabs.clone();

            app.manage(AppState {
                config: Arc::new(Mutex::new(cfg)),
                config_path,
                session_path,
                favicon_dir,
                bin_dir,
                tabs: Arc::new(Mutex::new(tab_mgr)),
                adblock: adblock.clone(),
                media: Arc::clone(&media),
                tabpaladin,
                tp_bridge,
                bitwarden,
                hdr: hdr::HdrController::new(),
                relay: Arc::clone(&relay),
                media_tx,
                focus_tx,
                last_visible: Mutex::new(Vec::new()),
                state_dirty_tx,
                pending_favicons: Mutex::new(HashSet::new()),
                last_bg_open_ms: AtomicI64::new(0),
                last_stack_open_ms: AtomicI64::new(0),
                popover_hover_gen: AtomicU64::new(0),
                popover_hovered: AtomicBool::new(false),
                popover_group_id: Mutex::new(None),
                detached_windows: Mutex::new(HashMap::new()),
            });

            let main_win = WindowBuilder::new(app, "main")
                .title("Vesper")
                .inner_size(1480.0, 920.0)
                .min_inner_size(960.0, 620.0)
                .decorations(false)
                .transparent(true)
                .build()?;

            let scale = main_win.scale_factor().unwrap_or(1.0).max(0.5);
            let phys = main_win.inner_size()?;
            let win_w = phys.width.max(320);
            let win_h = phys.height.max(240);
            let chrome_h_px = (CHROME_HEIGHT * scale).round().max(48.0) as u32;
            let sidebar_w_px = (SIDEBAR_WIDTH * scale).round() as u32;
            let content_h_px = win_h.saturating_sub(chrome_h_px).max(120);

            // Bottom-most solid backdrop webview prevents desktop see-through between frames or during switches
            let mut backdrop_builder =
                WebviewBuilder::new("backdrop", WebviewUrl::App("backdrop.html".into()))
                    .transparent(false)
                    .background_color(Color(13, 16, 22, 255));
            #[cfg(target_os = "windows")]
            {
                backdrop_builder = backdrop_builder.browser_extensions_enabled(true);
            }
            main_win.add_child(
                backdrop_builder,
                PhysicalPosition::new(0, 0),
                PhysicalSize::new(win_w, win_h),
            )?;

            let mut chrome_builder = WebviewBuilder::new("chrome", WebviewUrl::App("chrome.html".into()))
                .transparent(false)
                .background_color(Color(13, 16, 22, 255));
            #[cfg(target_os = "windows")]
            {
                chrome_builder = chrome_builder.browser_extensions_enabled(true);
            }
            main_win.add_child(
                chrome_builder,
                PhysicalPosition::new(0, 0),
                PhysicalSize::new(win_w, chrome_h_px),
            )?;

            let mut sidebar_builder =
                WebviewBuilder::new("sidebar", WebviewUrl::App("sidebar.html".into()))
                    .transparent(false)
                    .background_color(Color(17, 21, 32, 255));
            #[cfg(target_os = "windows")]
            {
                sidebar_builder = sidebar_builder.browser_extensions_enabled(true);
            }
            let sidebar_wv = main_win.add_child(
                sidebar_builder,
                PhysicalPosition::new(0, chrome_h_px as i32),
                PhysicalSize::new(sidebar_w_px, content_h_px),
            )?;
            let _ = sidebar_wv.hide();

            // A click inside a split pane makes that pane's tab the active one.
            let app_focus = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                while let Some(id) = focus_rx.recv().await {
                    let st = app_focus.state::<AppState>();
                    let shown = st
                        .last_visible
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains(&id);
                    if !shown {
                        continue;
                    }
                    let changed = {
                        let mut mgr = st.tabs.lock().unwrap_or_else(|e| e.into_inner());
                        if mgr.active_tab_id.as_deref() == Some(id.as_str()) {
                            false
                        } else if mgr.find_tab(&id).is_some() {
                            mgr.active_tab_id = Some(id.clone());
                            if let Some(t) = mgr.find_tab_mut(&id) {
                                t.last_active_ms = now_ms();
                            }
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        emit_browser_state(&app_focus);
                    }
                }
            });

            // Coalesced browser:state emitter so WebResourceRequested never floods or stalls UI
            let app_dirty = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                while state_dirty_rx.recv().await.is_some() {
                    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
                    while state_dirty_rx.try_recv().is_ok() {}
                    emit_browser_state(&app_dirty);
                }
            });

            // Fetch favicons for restored sleeping tabs
            for t in &restored_tabs {
                if t.favicon.is_none() {
                    spawn_favicon_fetch(app.handle().clone(), t.id.clone(), t.url.clone());
                }
            }

            if let Some(active_id) = initial_active {
                if let Err(e) = activate_tab_internal(app.handle(), &active_id) {
                    eprintln!("[HomeBrowser] Initial tab activation failed: {e}");
                }
            }

            // TabPaladin kept on this computer: its little server starts first.
            {
                let st = app.state::<AppState>();
                let builtin = st.config.lock().map(|c| c.tabpaladin_builtin).unwrap_or(false);
                if builtin {
                    if let Err(e) = start_builtin_tabpaladin(app.handle(), &st) {
                        eprintln!("[Vesper] Built-in TabPaladin did not start: {e}");
                    }
                }
            }

            // Sync TabPaladin in background on startup when previously signed in, or
            // auto-connect via Home SSO when Home is already signed in.
            {
                let cfg_snap = app
                    .state::<AppState>()
                    .config
                    .lock()
                    .map(|c| {
                        (
                            c.is_tabpaladin_connected(),
                            c.is_home_connected() && !c.tabpaladin_builtin,
                            c.active_tabpaladin_url(),
                            c.active_tabpaladin_token(),
                        )
                    })
                    .unwrap_or((false, false, String::new(), String::new()));
                if cfg_snap.0 {
                    let app_tp = app.handle().clone();
                    let tp_url = cfg_snap.2;
                    let tp_token = cfg_snap.3;
                    tauri::async_runtime::spawn(async move {
                        let st = app_tp.state::<AppState>();
                        if let Ok(snap) = st.tabpaladin.sync(&tp_url, &tp_token).await {
                            let _ = app_tp.emit("tabpaladin:updated", &snap);
                        }
                    });
                } else if cfg_snap.1 {
                    let app_tp = app.handle().clone();
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                        let st = app_tp.state::<AppState>();
                        let _ = connect_tabpaladin_via_home_inner(&app_tp, &st, None, None, None).await;
                    });
                }
            }

            let app_win = app.handle().clone();
            main_win.on_window_event(move |event| match event {
                WindowEvent::Moved(_) => {
                    let app_c = app_win.clone();
                    let _ = app_win.run_on_main_thread(move || {
                        hide_workflow_popover_internal(&app_c);
                    });
                }
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                    let app_c = app_win.clone();
                    let _ = app_win.run_on_main_thread(move || {
                        hide_workflow_popover_internal(&app_c);
                        relayout(&app_c);
                        let maximized = app_c
                            .get_window("main")
                            .and_then(|w| w.is_maximized().ok())
                            .unwrap_or(false);
                        let _ = app_c.emit("window:maximized", maximized);
                    });
                }
                WindowEvent::CloseRequested { api, .. } => {
                    if CLOSING.swap(true, Ordering::SeqCst) {
                        // Second click on close while shutting down: leave now.
                        hard_exit();
                    }
                    api.prevent_close();
                    hide_workflow_popover_internal(&app_win);
                    let st = app_win.state::<AppState>();
                    st.hdr.restore();
                    st.bitwarden.lock();
                    persist_session_now(&app_win);
                    if let Some(w) = app_win.get_window("main") {
                        let _ = w.hide();
                    }
                    let app_exit = app_win.clone();
                    std::thread::spawn(move || {
                        // Hard stop in case anything below hangs: never leave a zombie process.
                        std::thread::spawn(|| {
                            std::thread::sleep(std::time::Duration::from_secs(15));
                            hard_exit();
                        });
                        let st = app_exit.state::<AppState>();
                        // Live recordings: stop ffmpeg cleanly so the files are finalised.
                        st.media.stop_all_live_and_wait(std::time::Duration::from_secs(10));
                        let done = destroy_mpv_in_background(&app_exit);
                        let _ = done.recv_timeout(std::time::Duration::from_secs(2));
                        // Everything worth saving is saved by now. Ask for a normal
                        // exit, and end the process if that has not happened shortly.
                        app_exit.exit(0);
                        std::thread::sleep(std::time::Duration::from_secs(3));
                        hard_exit();
                    });
                }
                WindowEvent::Destroyed => {
                    let st = app_win.state::<AppState>();
                    st.hdr.restore();
                    st.bitwarden.lock();
                    persist_session_now(&app_win);
                }
                _ => {}
            });

            // Background media sniffer + HLS manifest variant parser
            let app_media = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                while let Some(mut cand) = media_rx.recv().await {
                    let tab_id = cand.tab_id.clone();
                    if !cand.headers.keys().any(|k| k.eq_ignore_ascii_case("cookie")) {
                        if let Ok(parsed) = url::Url::parse(&cand.url) {
                            if let Some(wv) = app_media
                                .get_webview(&webview_label(&tab_id))
                                .or_else(|| app_media.get_webview(&tab_id))
                            {
                                if let Ok(list) = wv.cookies_for_url(parsed) {
                                    let cookie_str: String = list
                                        .into_iter()
                                        .map(|c| format!("{}={}", c.name(), c.value()))
                                        .collect::<Vec<_>>()
                                        .join("; ");
                                    if !cookie_str.is_empty() {
                                        cand.headers.insert("Cookie".to_string(), cookie_str);
                                    }
                                }
                            }
                        }
                    }
                    let state = app_media.state::<AppState>();
                    state.media.offer_resume(&cand.tab_id, &cand.url, &cand.media_kind, &cand.headers);
                    if let Some(added) = state.media.record_candidate(cand) {
                        emit_media(&app_media, &tab_id);
                        if added.media_kind == "hls" && (added.variants.is_empty() || !added.is_live) {
                            let app_var = app_media.clone();
                            let mid = added.id.clone();
                            let murl = added.url.clone();
                            let headers = added.headers.clone();
                            let tid = tab_id.clone();
                            tauri::async_runtime::spawn(async move {
                                let probe = probe_hls_playlist(&murl, &headers).await;
                                if probe.is_master || probe.is_live || probe.duration_secs.is_some() {
                                    let st = app_var.state::<AppState>();
                                    st.media.set_hls_probe(&mid, probe);
                                    emit_media(&app_var, &tid);
                                }
                            });
                        }
                    }
                }
            });

            // Failsafe: an mpv player with no player tab left (tab closed mid-start, a teardown that
            // never ran) keeps drawing over the window. Find it and tear it down.
            let app_mpv = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(3));
                let mut orphan_ticks = 0u32;
                loop {
                    interval.tick().await;
                    if CLOSING.load(Ordering::SeqCst) {
                        break;
                    }
                    let running = !app_mpv
                        .mpv()
                        .instances
                        .lock()
                        .map(|m| m.is_empty())
                        .unwrap_or(true);
                    if running && !mpv_has_owner(&app_mpv) {
                        orphan_ticks += 1;
                        // Two ticks in a row, so a player tab that is just starting is never hit.
                        if orphan_ticks >= 2 {
                            orphan_ticks = 0;
                            app_mpv.state::<AppState>().hdr.restore();
                            destroy_mpv_in_background(&app_mpv);
                            let app_c = app_mpv.clone();
                            let _ = app_mpv.run_on_main_thread(move || relayout(&app_c));
                        }
                    } else {
                        orphan_ticks = 0;
                    }
                }
            });

            // Background Adblock list initial fetch (non-blocking)
            if adblock.needs_initial_download() {
                let app_ab = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let st = app_ab.state::<AppState>();
                    if let Ok(stats) = st.adblock.update_lists().await {
                        let _ = app_ab.emit("adblock:updated", stats);
                    }
                });
            }

            // PC-idle pause: when nobody has touched the PC for a while, the tab
            // in view is paused too, after a one-minute countdown on the page.
            let app_ip = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                // Have the drop-options window ready before the first drag.
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                let _ = ensure_drag_overlay_window(&app_ip);
                // Also the hover list, so its first use already has a loaded page.
                let _ = ensure_workflow_popover_window(&app_ip);
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
                let mut warned: Option<String> = None;
                let mut idle_paused: Option<String> = None;
                loop {
                    interval.tick().await;
                    if CLOSING.load(Ordering::SeqCst) {
                        break;
                    }
                    let idle = system_idle_secs();
                    if idle < 15 {
                        if let Some(id) = warned.take() {
                            if let Some(wv) = app_ip.get_webview(&webview_label(&id)) {
                                let _ = wv.eval("window.__vesperMedia&&window.__vesperMedia.clearNotice()");
                            }
                        }
                        if let Some(id) = idle_paused.take() {
                            // Sound comes back; the video stays paused until asked.
                            if let Some(wv) = app_ip.get_webview(&webview_label(&id)) {
                                set_media_hold(&wv, "release");
                            }
                        }
                        continue;
                    }
                    let st = app_ip.state::<AppState>();
                    let mins = st.config.lock().map(|c| c.idle_pause_minutes).unwrap_or(0) as u64;
                    if mins == 0 || idle_paused.is_some() {
                        continue;
                    }
                    let limit = mins * 60;
                    let active = {
                        let mgr = st.tabs.lock().unwrap_or_else(|e| e.into_inner());
                        mgr.active_tab_id
                            .clone()
                            .filter(|id| mgr.find_tab(id).map(|t| !t.pinned && !t.sleeping).unwrap_or(false))
                    };
                    match warned.clone() {
                        None => {
                            if idle + 60 >= limit && idle < limit + 30 {
                                if let Some(id) = active {
                                    if let Some(wv) = app_ip.get_webview(&webview_label(&id)) {
                                        let left = limit.saturating_sub(idle).clamp(5, 60);
                                        let _ = wv.eval(format!(
                                            "window.__vesperMedia&&window.__vesperMedia.warn({left})"
                                        ));
                                        warned = Some(id);
                                    }
                                }
                            }
                        }
                        Some(id) => {
                            if idle >= limit {
                                warned = None;
                                if active.as_deref() == Some(id.as_str()) {
                                    if let Some(wv) = app_ip.get_webview(&webview_label(&id)) {
                                        let _ = wv.eval(format!(
                                            "(function(){{var m=window.__vesperMedia;if(m&&m.playing())m.notice('Paused: nobody used this PC for {mins} min');}})()"
                                        ));
                                        set_media_hold(&wv, "pause");
                                    }
                                    idle_paused = Some(id);
                                }
                            }
                        }
                    }
                }
            });

            // Background idle tab unloader + Bitwarden auto-lock timer
            let app_idle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
                loop {
                    interval.tick().await;
                    let (unload_ids, locked_changed) = {
                        let st = app_idle.state::<AppState>();
                        let (idle_mins, bw_mins) = {
                            let cfg = st.config.lock().unwrap_or_else(|e| e.into_inner());
                            (cfg.idle_unload_minutes, cfg.bitwarden_auto_lock_minutes)
                        };
                        let locked = st.bitwarden.check_auto_lock(bw_mins);
                        let ids = if idle_mins > 0 {
                            let cutoff = now_ms() - (idle_mins as i64) * 60_000;
                            let dl_tabs = st.media.active_download_tab_ids();
                            let shown = st.last_visible.lock().unwrap_or_else(|e| e.into_inner()).clone();
                            let mgr = st.tabs.lock().unwrap_or_else(|e| e.into_inner());
                            let mut ids = mgr.idle_unload_candidates(cutoff, &dl_tabs);
                            ids.retain(|id| !shown.contains(id));
                            ids
                        } else {
                            Vec::new()
                        };
                        (ids, locked)
                    };

                    if locked_changed {
                        let st = app_idle.state::<AppState>();
                        let cfg = st.config.lock().unwrap_or_else(|e| e.into_inner());
                        let _ = app_idle.emit(
                            "bitwarden:updated",
                            st.bitwarden
                                .status(&cfg.bitwarden_server_url, &cfg.bitwarden_email),
                        );
                    }

                    if !unload_ids.is_empty() {
                        let app_c = app_idle.clone();
                        let _ = app_idle.run_on_main_thread(move || {
                            for id in unload_ids {
                                let _ = unload_tab_internal(&app_c, &id);
                            }
                        });
                    }
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            updater::update_check,
            updater::update_install,
            updater::update_info,
            updater::update_show,
            page_video::scan_page_videos,
            page_video::pick_page_video,
            get_browser_state,
            get_browser_config,
            set_browser_config,
            get_server_config,
            set_server_config,
            switch_connection_mode,
            go_home,
            home_login,
            home_logout,
            create_tab,
            activate_tab,
            close_tab,
            unload_tab,
            reload_tab,
            navigate_tab,
            go_back,
            go_forward,
            pin_tab,
            duplicate_tab,
            reopen_closed_tab,
            create_group,
            assign_tab_group,
            toggle_group_collapse,
            unload_group,
            close_group,
            enter_workflow_view,
            exit_workflow_view,
            open_workflow_tab_from_popover,
            pull_tab_out_of_workflow,
            reorder_tab,
            reorder_group,
            show_workflow_popover,
            workflow_popover_hover,
            hide_workflow_popover,
            detach_tab_to_window,
            detached_get_state,
            detached_navigate,
            detached_nav_action,
            detached_dock_to_main,
            mark_background_open,
            set_sidebar,
            toggle_tp_panel,
            open_tabpaladin_tab,
            focus_chrome_omnibox,
            get_display_hdr_status,
            set_display_hdr,
            get_main_window_wid,
            set_active_tab_mpv_mode,
            adblock_get_stats,
            adblock_toggle_site,
            adblock_toggle_global,
            adblock_update_lists,
            popup_allow_site,
            popup_open_blocked,
            popup_toggle_global,
            load_unpacked_extension,
            list_extensions,
            get_tab_media,
            get_downloads,
            start_media_download,
            download_with_ytdlp,
            probe_tab_media,
            get_media_tools_status,
            install_ytdlp,
            cancel_download,
            stop_and_save_download,
            pause_download,
            resume_download,
            confirm_download,
            open_downloaded_file,
            open_download_folder,
            play_media_in_libmpv,
            clear_finished_downloads,
            tabpaladin_status,
            tabpaladin_login,
            tabpaladin_connect_via_home,
            tabpaladin_set_token,
            tabpaladin_disconnect,
            tabpaladin_set_builtin,
            tabpaladin_sync,
            tabpaladin_open_workflow,
            tabpaladin_save_group_as_workflow,
            tabpaladin_update_workflow,
            tabpaladin_save_tab_bookmark,
            tp_bridge_request,
            tp_open_save,
            get_service_icons,
            set_group_layout,
            split_drop,
            pane_in_view,
            pane_split_off,
            divider_menu,
            pane_menu,
            pane_stack_menu,
            pane_select,
            set_tab_mobile,
            mark_stack_open,
            open_history,
            history_query,
            history_delete,
            history_clear,
            drag_restore,
            copy_text,
            list_layouts,
            save_layout,
            apply_layout,
            split_equalize,
            toggle_split_borders,
            show_context_menu,
            view_remove,
            set_split_ratio,
            get_split_info,
            show_drag_overlay,
            hide_drag_overlay,
            tp_youtube_playlist_msg,
            tp_feed_msg,
            bitwarden_status,
            bitwarden_login,
            bitwarden_unlock,
            bitwarden_lock,
            bitwarden_logout,
            bitwarden_sync,
            bitwarden_list_matches,
            bitwarden_search,
            bitwarden_get_totp,
            bitwarden_copy_field,
            bitwarden_autofill_active_tab,
            bitwarden_generate_password,
            get_mpv_tab_launch,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Vesper")
        .run(|app_handle, event| {
            if matches!(event, RunEvent::Exit | RunEvent::ExitRequested { .. }) {
                let st = app_handle.state::<AppState>();
                st.hdr.restore();
                st.bitwarden.lock();
                persist_session_now(app_handle);
            }
        });
}

#[cfg(test)]
mod sign_in_popup_tests {
    use super::is_sign_in_popup;

    #[test]
    fn sign_in_popups_are_known_and_others_are_not() {
        let yes = |u: &str| is_sign_in_popup(&url::Url::parse(u).unwrap());
        for u in [
            "https://accounts.google.com/o/oauth2/v2/auth?client_id=x",
            "https://kling-ai.firebaseapp.com/__/auth/handler?apiKey=x",
            "https://appleid.apple.com/auth/authorize?x",
            "https://github.com/login/oauth/authorize?x",
            "https://www.facebook.com/v19.0/dialog/oauth?x",
            "https://discord.com/oauth2/authorize?x",
            "https://example.com/oauth/authorize",
        ] {
            assert!(!u.contains("example.com") || !yes(u), "{u}");
            if !u.contains("example.com") {
                assert!(yes(u), "{u}");
            }
        }
        for u in ["https://github.com/someone", "https://www.facebook.com/ads", "https://adserver.example/popunder", "https://x.com/home"] {
            assert!(!yes(u), "{u}");
        }
    }
}
