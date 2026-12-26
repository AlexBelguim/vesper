use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::AppHandle;
use tokio::sync::mpsc;

use crate::adblock_engine::AdblockService;
use crate::config::BrowserConfig;
use crate::media::{
    classify_candidate_from_content_type, classify_candidate_from_url, is_segment_or_noise_url,
    MediaCandidate,
};
use crate::tabs::TabManager;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedExtensionInfo {
    pub id: String,
    pub name: String,
    pub enabled: bool,
}

#[derive(Clone)]
pub struct HookServices {
    pub adblock: AdblockService,
    pub config: Arc<Mutex<BrowserConfig>>,
    pub tabs: Arc<Mutex<TabManager>>,
    pub media_tx: mpsc::UnboundedSender<MediaCandidate>,
    pub state_dirty_tx: mpsc::UnboundedSender<()>,
    /// Tab ids whose page just took keyboard focus (a click in a split pane).
    pub focus_tx: mpsc::UnboundedSender<String>,
}

#[cfg(target_os = "windows")]
mod imp {
    use super::*;
    use std::path::Path;
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2Controller};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Controller2, ICoreWebView2Environment,
        ICoreWebView2HttpHeadersCollectionIterator, ICoreWebView2Profile7, ICoreWebView2_13,
        ICoreWebView2_2, ICoreWebView2_8, COREWEBVIEW2_COLOR, COREWEBVIEW2_WEB_RESOURCE_CONTEXT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_OTHER, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST,
    };
    use webview2_com::{
        take_pwstr, ExecuteScriptCompletedHandler, FocusChangedEventHandler, ProfileAddBrowserExtensionCompletedHandler,
        ProfileGetBrowserExtensionsCompletedHandler, WebResourceRequestedEventHandler,
        WebResourceResponseReceivedEventHandler,
        WebResourceResponseViewGetContentCompletedHandler,
    };
    use windows::Win32::System::Com::IStream;
    use windows_core::{w, Interface, BOOL, HSTRING, PWSTR};

    const DEFAULT_BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36 Edg/134.0.0.0";

    unsafe fn read_istream_utf8(stream: &IStream, max_bytes: usize) -> Option<String> {
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut read = 0u32;
            let hr = stream.Read(buf.as_mut_ptr() as *mut _, buf.len() as u32, Some(&mut read));
            if hr.is_err() || read == 0 {
                break;
            }
            let take = (read as usize).min(max_bytes.saturating_sub(out.len()));
            out.extend_from_slice(&buf[..take]);
            if out.len() >= max_bytes {
                break;
            }
        }
        if out.is_empty() {
            return None;
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    pub fn enrich_browser_headers(headers: &mut HashMap<String, String>, page_url: &str) {
        if !headers.keys().any(|k| k.eq_ignore_ascii_case("user-agent")) {
            headers.insert("User-Agent".to_string(), DEFAULT_BROWSER_UA.to_string());
        }
        if page_url.starts_with("http://") || page_url.starts_with("https://") {
            if !headers.keys().any(|k| k.eq_ignore_ascii_case("referer")) {
                headers.insert("Referer".to_string(), page_url.to_string());
            }
            if !headers.keys().any(|k| k.eq_ignore_ascii_case("origin")) {
                if let Ok(u) = url::Url::parse(page_url) {
                    if let Some(host) = u.host_str() {
                        let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
                        headers.insert(
                            "Origin".to_string(),
                            format!("{}://{}{}", u.scheme(), host, port),
                        );
                    }
                }
            }
        }
    }

    fn map_resource_context(ctx: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> &'static str {
        if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
            "document"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET {
            "stylesheet"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE {
            "image"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA {
            "media"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT {
            "font"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT {
            "script"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST {
            "xmlhttprequest"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH {
            "fetch"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_OTHER {
            "other"
        } else {
            "other"
        }
    }

    unsafe fn collect_headers(iter: ICoreWebView2HttpHeadersCollectionIterator) -> HashMap<String, String> {
        let mut out = HashMap::new();
        let mut has_cur = BOOL(0);
        if iter.HasCurrentHeader(&mut has_cur).is_err() {
            return out;
        }
        while has_cur.as_bool() {
            let mut name_ptr = PWSTR::null();
            let mut val_ptr = PWSTR::null();
            if iter.GetCurrentHeader(&mut name_ptr, &mut val_ptr).is_ok() {
                let name = take_pwstr(name_ptr);
                let val = take_pwstr(val_ptr);
                if !name.is_empty() {
                    out.insert(name, val);
                }
            }
            let mut has_next = BOOL(0);
            if iter.MoveNext(&mut has_next).is_err() || !has_next.as_bool() {
                break;
            }
        }
        out
    }

    pub fn attach_tab_webview_hooks(
        app: &AppHandle,
        tab_id: &str,
        webview: &tauri::Webview,
        services: HookServices,
    ) {
        let app_menu = app.clone();
        let tid_menu = tab_id.to_string();
        let tid_req = tab_id.to_string();
        let tid_resp = tab_id.to_string();
        let tid_focus = tab_id.to_string();
        let focus_tx = services.focus_tx.clone();
        let svc_req = services.clone();
        let svc_resp = services;

        let _ = webview.with_webview(move |wv| unsafe {
            let controller = wv.controller();
            let Ok(core) = controller.CoreWebView2() else {
                return;
            };
            let Ok(core2) = core.cast::<ICoreWebView2_2>() else {
                return;
            };
            let env: Option<ICoreWebView2Environment> = core2.Environment().ok();

            let _ = core.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);

            let req_handler = WebResourceRequestedEventHandler::create(Box::new(
                move |sender, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    let Ok(request) = args.Request() else {
                        return Ok(());
                    };
                    let mut uri_ptr = PWSTR::null();
                    if request.Uri(&mut uri_ptr).is_err() {
                        return Ok(());
                    }
                    let url = take_pwstr(uri_ptr);
                    if !url.starts_with("http://") && !url.starts_with("https://") {
                        return Ok(());
                    }

                    let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
                    let _ = args.ResourceContext(&mut ctx);
                    let rtype = map_resource_context(ctx);

                    let mut source_url = sender
                        .and_then(|wv2| {
                            let mut src = PWSTR::null();
                            wv2.Source(&mut src).ok()?;
                            Some(take_pwstr(src))
                        })
                        .unwrap_or_default();
                    if source_url.is_empty() {
                        if let Ok(mgr) = svc_req.tabs.try_lock() {
                            if let Some(t) = mgr.find_tab(&tid_req) {
                                source_url = t.url.clone();
                            }
                        }
                    }

                    let (adblock_enabled, allowlist) = match svc_req.config.try_lock() {
                        Ok(cfg) => (cfg.adblock_enabled, cfg.adblock_allowlist.clone()),
                        Err(_) => (true, Vec::new()),
                    };

                    if svc_req
                        .adblock
                        .check_network(&url, &source_url, rtype, adblock_enabled, &allowlist)
                    {
                        if let Some(env_ref) = &env {
                            if let Ok(resp) = env_ref.CreateWebResourceResponse(
                                Option::<&IStream>::None,
                                403,
                                w!("Blocked by Vesper"),
                                w!("Content-Type: text/plain"),
                            ) {
                                let _ = args.SetResponse(&resp);
                                if let Ok(mut mgr) = svc_req.tabs.try_lock() {
                                    if let Some(t) = mgr.find_tab_mut(&tid_req) {
                                        t.blocked_ads = t.blocked_ads.saturating_add(1);
                                    }
                                }
                                let _ = svc_req.state_dirty_tx.send(());
                            }
                        }
                        return Ok(());
                    }

                    Ok(())
                },
            ));

            let mut req_token: i64 = 0;
            let _ = core.add_WebResourceRequested(&req_handler, &mut req_token);

            // Vesper's own entries at the top of the page's right-click menu.
            {
                use webview2_com::Microsoft::Web::WebView2::Win32::{
                    ICoreWebView2ContextMenuItem, ICoreWebView2ContextMenuRequestedEventArgs, ICoreWebView2Environment9,
                    ICoreWebView2_11, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
                    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR,
                };
                let env9 = core
                    .cast::<ICoreWebView2_2>()
                    .and_then(|c| c.Environment())
                    .and_then(|e| e.cast::<ICoreWebView2Environment9>());
                if let (Ok(core11), Ok(env9)) = (core.cast::<ICoreWebView2_11>(), env9) {
                    let handler = webview2_com::ContextMenuRequestedEventHandler::create(Box::new(
                        move |sender: Option<ICoreWebView2>, args: Option<ICoreWebView2ContextMenuRequestedEventArgs>| {
                            let Some(args) = args else {
                                return Ok(());
                            };
                            let items = args.MenuItems()?;
                            let (mobile, in_view, locked) = crate::page_menu_info(&app_menu, &tid_menu);
                            let mut list: Vec<(&str, &str)> = vec![
                                ("copy", "Copy page address"),
                                ("mobile", if mobile { "Show the desktop page" } else { "Show the mobile page" }),
                            ];
                            if in_view {
                                list.push(("off", "Split off from this view"));
                                list.push(("lock", if locked { "Unlock this pane's size" } else { "Lock this pane's size" }));
                                list.push(("more", "More for this pane\u{2026}"));
                            }
                            // What "Save page" and "Save link" would save: (address, title).
                            let mut page = (String::new(), String::new());
                            let mut link = (String::new(), String::new());
                            if crate::tabpaladin_ready(&app_menu) {
                                let mut text = PWSTR::null();
                                if let Some(core) = &sender {
                                    if core.Source(&mut text).is_ok() {
                                        page.0 = take_pwstr(text);
                                    }
                                    text = PWSTR::null();
                                    if core.DocumentTitle(&mut text).is_ok() {
                                        page.1 = take_pwstr(text);
                                    }
                                }
                                if let Ok(target) = args.ContextMenuTarget() {
                                    let mut has = BOOL(0);
                                    text = PWSTR::null();
                                    if target.HasLinkUri(&mut has).is_ok() && has.as_bool() && target.LinkUri(&mut text).is_ok() {
                                        link.0 = take_pwstr(text);
                                    }
                                    text = PWSTR::null();
                                    if target.HasLinkText(&mut has).is_ok() && has.as_bool() && target.LinkText(&mut text).is_ok() {
                                        link.1 = take_pwstr(text).trim().to_string();
                                    }
                                }
                                let web = |u: &str| u.starts_with("http://") || u.starts_with("https://");
                                if web(&page.0) {
                                    list.push(("save-page", "Save page to TabPaladin\u{2026}"));
                                }
                                if web(&link.0) {
                                    list.push(("save-link", "Save link to TabPaladin\u{2026}"));
                                }
                            }
                            let mut at = 0u32;
                            for (action, label) in list {
                                let item: ICoreWebView2ContextMenuItem = env9.CreateContextMenuItem(
                                    &HSTRING::from(label),
                                    None::<&windows::Win32::System::Com::IStream>,
                                    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
                                )?;
                                let app_pick = app_menu.clone();
                                let tid_pick = tid_menu.clone();
                                let save = match action {
                                    "save-page" => Some(page.clone()),
                                    "save-link" => Some(link.clone()),
                                    _ => None,
                                };
                                let picked = webview2_com::CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
                                    match &save {
                                        Some((url, title)) => crate::page_menu_save(&app_pick, url.clone(), title.clone()),
                                        None => crate::page_menu_pick(&app_pick, &tid_pick, action),
                                    }
                                    Ok(())
                                }));
                                let mut token: i64 = 0;
                                let _ = item.add_CustomItemSelected(&picked, &mut token);
                                items.InsertValueAtIndex(at, &item)?;
                                at += 1;
                            }
                            let sep = env9.CreateContextMenuItem(
                                &HSTRING::from(""),
                                None::<&windows::Win32::System::Com::IStream>,
                                COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR,
                            )?;
                            items.InsertValueAtIndex(at, &sep)?;
                            // Lets a test see that the entries were added.
                            if let Some(core) = sender {
                                let done = ExecuteScriptCompletedHandler::create(Box::new(|_e, _r: String| Ok(())));
                                let _ = core.ExecuteScript(&HSTRING::from(format!("window.__vesperMenuItems={at}")), &done);
                            }
                            Ok(())
                        },
                    ));
                    let mut token: i64 = 0;
                    let _ = core11.add_ContextMenuRequested(&handler, &mut token);
                }
            }

            let focus_handler = FocusChangedEventHandler::create(Box::new(move |_, _| {
                let _ = focus_tx.send(tid_focus.clone());
                Ok(())
            }));
            let mut focus_token: i64 = 0;
            let _ = controller.add_GotFocus(&focus_handler, &mut focus_token);

            // Tell the page its zoom, at every change and after every load
            // (the page shows the percentage and keeps its own overlays sized).
            let report_zoom = |core: &ICoreWebView2, factor: f64, show: bool| {
                let js = HSTRING::from(format!(
                    "(window.__vesperZoom&&window.__vesperZoom({factor},{show}))"
                ));
                let done = ExecuteScriptCompletedHandler::create(Box::new(|_e, _r: String| Ok(())));
                unsafe {
                    let _ = core.ExecuteScript(&js, &done);
                }
            };
            // The zoom a user sets with Ctrl+scroll is dropped by the engine on
            // a reload or when the page goes elsewhere. Remember it per tab and
            // put it back after every load.
            let wanted = std::rc::Rc::new(std::cell::Cell::new(1.0f64));
            let loading = std::rc::Rc::new(std::cell::Cell::new(false));
            let quiet = std::rc::Rc::new(std::cell::Cell::new(false));
            let core_zoom = core.clone();
            let (wanted_z, loading_z, quiet_z) = (wanted.clone(), loading.clone(), quiet.clone());
            let zoom_handler = webview2_com::ZoomFactorChangedEventHandler::create(Box::new(
                move |sender: Option<ICoreWebView2Controller>, _| {
                    if let Some(c) = sender {
                        let mut f = 1.0f64;
                        if c.ZoomFactor(&mut f).is_ok() {
                            if loading_z.get() {
                                // The engine resetting it during a load: not the user's choice.
                                return Ok(());
                            }
                            wanted_z.set(f);
                            report_zoom(&core_zoom, f, !quiet_z.replace(false));
                        }
                    }
                    Ok(())
                },
            ));
            let mut zoom_token: i64 = 0;
            let _ = controller.add_ZoomFactorChanged(&zoom_handler, &mut zoom_token);
            let loading_s = loading.clone();
            let start_handler = webview2_com::NavigationStartingEventHandler::create(Box::new(move |_, _| {
                loading_s.set(true);
                Ok(())
            }));
            let mut start_token: i64 = 0;
            let _ = core.add_NavigationStarting(&start_handler, &mut start_token);
            let ctl_nav = controller.clone();
            let nav_handler = webview2_com::NavigationCompletedEventHandler::create(Box::new(
                move |sender: Option<ICoreWebView2>, _| {
                    loading.set(false);
                    if let Some(core) = sender {
                        let want = wanted.get();
                        let mut f = 1.0f64;
                        if ctl_nav.ZoomFactor(&mut f).is_ok() && (f - want).abs() > 0.001 {
                            quiet.set(true);
                            if ctl_nav.SetZoomFactor(want).is_err() {
                                quiet.set(false);
                            }
                        }
                        if (want - 1.0).abs() > 0.001 {
                            report_zoom(&core, want, false);
                        }
                    }
                    Ok(())
                },
            ));
            let mut nav_token: i64 = 0;
            let _ = core.add_NavigationCompleted(&nav_handler, &mut nav_token);

            let resp_handler = WebResourceResponseReceivedEventHandler::create(Box::new(
                move |_sender, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    let Ok(request) = args.Request() else {
                        return Ok(());
                    };
                    let Ok(response) = args.Response() else {
                        return Ok(());
                    };
                    let mut uri_ptr = PWSTR::null();
                    if request.Uri(&mut uri_ptr).is_err() {
                        return Ok(());
                    }
                    let url = take_pwstr(uri_ptr);
                    if !url.starts_with("http://") && !url.starts_with("https://") {
                        return Ok(());
                    }

                    let mut status = 0i32;
                    let _ = response.StatusCode(&mut status);
                    if !(200..400).contains(&status) {
                        return Ok(());
                    }

                    let resp_headers = response
                        .Headers()
                        .ok()
                        .and_then(|h| h.GetIterator().ok())
                        .map(|it| collect_headers(it))
                        .unwrap_or_default();

                    let ct = resp_headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default();
                    let size_bytes = resp_headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse::<u64>().ok())
                        .filter(|sz| *sz > 32 * 1024);

                    if is_segment_or_noise_url(&url) {
                        return Ok(());
                    }
                    let kind = classify_candidate_from_content_type(&ct)
                        .or_else(|| classify_candidate_from_url(&url));

                    if let Some(kind_str) = kind {
                        // Skip tiny UI clips / notification sounds / autoplay probes unless HLS/DASH
                        if kind_str == "video" || kind_str == "audio" {
                            if let Some(sz) = size_bytes {
                                if sz < 512 * 1024 {
                                    return Ok(());
                                }
                            } else {
                                let lower_u = url.to_ascii_lowercase();
                                let lower_host = url::Url::parse(&url)
                                    .ok()
                                    .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
                                    .unwrap_or_default();
                                if kind_str == "audio"
                                    && (lower_host.contains("static.")
                                        || lower_u.ends_with(".mp3")
                                        || lower_u.ends_with(".wav")
                                        || lower_u.ends_with(".ogg"))
                                {
                                    return Ok(());
                                }
                            }
                        }
                        let mut req_headers = request
                            .Headers()
                            .ok()
                            .and_then(|h| h.GetIterator().ok())
                            .map(|it| collect_headers(it))
                            .unwrap_or_default();
                        let (page_title, page_url) = svc_resp
                            .tabs
                            .try_lock()
                            .ok()
                            .and_then(|mgr| mgr.find_tab(&tid_resp).map(|t| (t.title.clone(), t.url.clone())))
                            .unwrap_or_default();
                        enrich_browser_headers(&mut req_headers, &page_url);

                        if kind_str == "hls" {
                            let tx = svc_resp.media_tx.clone();
                            let tid_cb = tid_resp.clone();
                            let url_cb = url.clone();
                            let title_cb = page_title.clone();
                            let ct_cb = ct.clone();
                            let hdr_cb = req_headers.clone();
                            let handler = WebResourceResponseViewGetContentCompletedHandler::create(
                                Box::new(move |_hr, stream| {
                                    let manifest_body =
                                        stream.as_ref().and_then(|s| read_istream_utf8(s, 512 * 1024));
                                    let _ = tx.send(MediaCandidate {
                                        tab_id: tid_cb.clone(),
                                        url: url_cb.clone(),
                                        page_title: title_cb.clone(),
                                        media_kind: "hls".to_string(),
                                        content_type: ct_cb.clone(),
                                        size_bytes,
                                        headers: hdr_cb.clone(),
                                        manifest_body,
                                        by_hand: false,
                                    });
                                    Ok(())
                                }),
                            );
                            if response.GetContent(&handler).is_err() {
                                let _ = svc_resp.media_tx.send(MediaCandidate {
                                    tab_id: tid_resp.clone(),
                                    url,
                                    page_title,
                                    media_kind: kind_str.to_string(),
                                    content_type: ct,
                                    size_bytes,
                                    headers: req_headers,
                                    manifest_body: None,
                                    by_hand: false,
                                });
                            }
                        } else {
                            let _ = svc_resp.media_tx.send(MediaCandidate {
                                tab_id: tid_resp.clone(),
                                url,
                                page_title,
                                media_kind: kind_str.to_string(),
                                content_type: ct,
                                size_bytes,
                                headers: req_headers,
                                manifest_body: None,
                                by_hand: false,
                            });
                        }
                    }
                    Ok(())
                },
            ));

            let mut resp_token: i64 = 0;
            let _ = core2.add_WebResourceResponseReceived(&resp_handler, &mut resp_token);
        });
    }

    pub async fn load_unpacked_extension(
        webview: tauri::Webview,
        folder_path: String,
    ) -> Result<LoadedExtensionInfo, String> {
        let p = Path::new(&folder_path);
        if !p.join("manifest.json").exists() {
            return Err("Selected folder must contain a manifest.json (MV3 unpacked extension).".into());
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let path_h = HSTRING::from(folder_path);

        webview
            .with_webview(move |wv| unsafe {
                let tx_cb = Arc::clone(&tx);
                let tx_cb2 = Arc::clone(&tx);
                let send_err = move |msg: String| {
                    if let Some(s) = tx_cb.lock().unwrap_or_else(|e| e.into_inner()).take() {
                        let _ = s.send(Err(msg));
                    }
                };
                let controller = wv.controller();
                let Ok(core) = controller.CoreWebView2() else {
                    send_err("CoreWebView2 unavailable".into());
                    return;
                };
                let Ok(core13) = core.cast::<ICoreWebView2_13>() else {
                    send_err("ICoreWebView2_13 unavailable (update WebView2 Runtime)".into());
                    return;
                };
                let Ok(profile) = core13.Profile() else {
                    send_err("WebView2 Profile unavailable".into());
                    return;
                };
                let Ok(profile7) = profile.cast::<ICoreWebView2Profile7>() else {
                    send_err("ICoreWebView2Profile7 unavailable (update WebView2 Runtime)".into());
                    return;
                };

                let handler = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(
                    move |hr, ext| {
                        let res = if hr.is_err() {
                            Err(format!("AddBrowserExtension failed: {hr:?}"))
                        } else if let Some(ext) = ext {
                            let mut id_p = PWSTR::null();
                            let mut name_p = PWSTR::null();
                            let mut enabled = BOOL(0);
                            let _ = ext.Id(&mut id_p);
                            let _ = ext.Name(&mut name_p);
                            let _ = ext.IsEnabled(&mut enabled);
                            Ok(LoadedExtensionInfo {
                                id: take_pwstr(id_p),
                                name: take_pwstr(name_p),
                                enabled: enabled.as_bool(),
                            })
                        } else {
                            Err("No extension returned".into())
                        };
                        if let Some(s) = tx_cb2.lock().unwrap_or_else(|e| e.into_inner()).take() {
                            let _ = s.send(res);
                        }
                        Ok(())
                    },
                ));

                if let Err(e) = profile7.AddBrowserExtension(&path_h, &handler) {
                    send_err(format!("AddBrowserExtension call failed: {e}"));
                }
            })
            .map_err(|e| format!("with_webview failed: {e}"))?;

        rx.await.map_err(|_| "Extension load cancelled".to_string())?
    }

    pub async fn list_extensions(webview: tauri::Webview) -> Result<Vec<LoadedExtensionInfo>, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));

        webview
            .with_webview(move |wv| unsafe {
                let tx_cb = Arc::clone(&tx);
                let tx_cb2 = Arc::clone(&tx);
                let send_err = move |msg: String| {
                    if let Some(s) = tx_cb.lock().unwrap_or_else(|e| e.into_inner()).take() {
                        let _ = s.send(Err(msg));
                    }
                };
                let controller = wv.controller();
                let Ok(core) = controller.CoreWebView2() else {
                    send_err("CoreWebView2 unavailable".into());
                    return;
                };
                let Ok(core13) = core.cast::<ICoreWebView2_13>() else {
                    send_err("ICoreWebView2_13 unavailable".into());
                    return;
                };
                let Ok(profile) = core13.Profile() else {
                    send_err("WebView2 Profile unavailable".into());
                    return;
                };
                let Ok(profile7) = profile.cast::<ICoreWebView2Profile7>() else {
                    send_err("ICoreWebView2Profile7 unavailable".into());
                    return;
                };

                let handler = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(
                    move |hr, list| {
                        let res = if hr.is_err() {
                            Err(format!("GetBrowserExtensions failed: {hr:?}"))
                        } else if let Some(list) = list {
                            let mut count = 0u32;
                            let _ = list.Count(&mut count);
                            let mut out = Vec::new();
                            for idx in 0..count {
                                if let Ok(ext) = list.GetValueAtIndex(idx) {
                                    let mut id_p = PWSTR::null();
                                    let mut name_p = PWSTR::null();
                                    let mut enabled = BOOL(0);
                                    let _ = ext.Id(&mut id_p);
                                    let _ = ext.Name(&mut name_p);
                                    let _ = ext.IsEnabled(&mut enabled);
                                    out.push(LoadedExtensionInfo {
                                        id: take_pwstr(id_p),
                                        name: take_pwstr(name_p),
                                        enabled: enabled.as_bool(),
                                    });
                                }
                            }
                            Ok(out)
                        } else {
                            Ok(Vec::new())
                        };
                        if let Some(s) = tx_cb2.lock().unwrap_or_else(|e| e.into_inner()).take() {
                            let _ = s.send(res);
                        }
                        Ok(())
                    },
                ));

                if let Err(e) = profile7.GetBrowserExtensions(&handler) {
                    send_err(format!("GetBrowserExtensions call failed: {e}"));
                }
            })
            .map_err(|e| format!("with_webview failed: {e}"))?;

        rx.await.map_err(|_| "Extension listing cancelled".to_string())?
    }

    /// Pause/mute ("pause"), play again/unmute ("resume") or just unmute
    /// ("release") a tab's media. A tab in a call answers 'call' and is left alone.
    pub fn set_media_hold(webview: &tauri::Webview, mode: &'static str) {
        let _ = webview.with_webview(move |wv| unsafe {
            let controller = wv.controller();
            let Ok(core) = controller.CoreWebView2() else {
                return;
            };
            let core8 = core.cast::<ICoreWebView2_8>().ok();
            let js = HSTRING::from(format!(
                "(window.__vesperMedia?window.__vesperMedia.{mode}():'none')"
            ));
            if mode == "pause" {
                let handler = ExecuteScriptCompletedHandler::create(Box::new(
                    move |_err, result: String| {
                        if !result.contains("call") {
                            if let Some(c8) = &core8 {
                                let _ = c8.SetIsMuted(true);
                            }
                        }
                        Ok(())
                    },
                ));
                let _ = core.ExecuteScript(&js, &handler);
            } else {
                if let Some(c8) = &core8 {
                    let _ = c8.SetIsMuted(false);
                }
                let handler = ExecuteScriptCompletedHandler::create(Box::new(
                    move |_err, _result: String| Ok(()),
                ));
                let _ = core.ExecuteScript(&js, &handler);
            }
        });
    }

    #[link(name = "user32")]
    extern "system" {
        fn SetWindowPos(hwnd: *mut core::ffi::c_void, after: *mut core::ffi::c_void, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    }

    /// Run a script in the tab's top frame and hand back its value as JSON.
    pub fn eval_json(webview: &tauri::Webview, js: String) -> tokio::sync::oneshot::Receiver<String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _ = webview.with_webview(move |wv| unsafe {
            let Ok(core) = wv.controller().CoreWebView2() else {
                return;
            };
            let handler = ExecuteScriptCompletedHandler::create(Box::new(move |_err, result: String| {
                let _ = tx.send(result);
                Ok(())
            }));
            let _ = core.ExecuteScript(&HSTRING::from(js), &handler);
        });
        rx
    }

    /// Put this view above its sibling views (the floating sidebar).
    pub fn raise_webview(webview: &tauri::Webview) {
        let _ = webview.with_webview(move |wv| unsafe {
            let controller = wv.controller();
            let mut host = windows::Win32::Foundation::HWND::default();
            if controller.ParentWindow(&mut host).is_ok() {
                // HWND_TOP, SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE
                SetWindowPos(host.0 as *mut _, core::ptr::null_mut(), 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010);
            }
        });
    }

    /// Ask sites for their phone version (or the desktop one again) by
    /// changing this view's user agent, then load the page again.
    pub fn set_mobile(webview: &tauri::Webview, on: bool, reload: bool) {
        static DESKTOP_UA: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let _ = webview.with_webview(move |wv| unsafe {
            let Ok(core) = wv.controller().CoreWebView2() else {
                return;
            };
            let Ok(settings) = core.Settings().and_then(|s| s.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings2>()) else {
                return;
            };
            let mut cur = windows::core::PWSTR::null();
            let current = if settings.UserAgent(&mut cur).is_ok() && !cur.is_null() {
                let s = cur.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(cur.0 as *const _));
                s
            } else {
                String::new()
            };
            if !current.is_empty() && !current.contains(" Mobile ") {
                let _ = DESKTOP_UA.set(current.clone());
            }
            let desktop = DESKTOP_UA.get().cloned().unwrap_or(current);
            let ua = if on {
                let chrome = desktop
                    .split_whitespace()
                    .find(|p| p.starts_with("Chrome/"))
                    .unwrap_or("Chrome/131.0.0.0");
                format!("Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) {chrome} Mobile Safari/537.36")
            } else {
                desktop
            };
            if ua.is_empty() {
                return;
            }
            let _ = settings.SetUserAgent(&windows::core::HSTRING::from(ua));
            if reload {
                let _ = core.Reload();
            }
        });
    }

    pub fn set_webview_transparent(webview: &tauri::Webview, transparent: bool) {
        let _ = webview.with_webview(move |wv| unsafe {
            let controller = wv.controller();
            if let Ok(c2) = controller.cast::<ICoreWebView2Controller2>() {
                let color = if transparent {
                    COREWEBVIEW2_COLOR { R: 0, G: 0, B: 0, A: 0 }
                } else {
                    COREWEBVIEW2_COLOR { R: 13, G: 16, B: 22, A: 255 }
                };
                let _ = c2.SetDefaultBackgroundColor(color);
            }
        });
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::*;

    pub fn set_webview_transparent(_webview: &tauri::Webview, _transparent: bool) {}

    pub fn set_media_hold(_webview: &tauri::Webview, _mode: &'static str) {}

    pub fn raise_webview(_webview: &tauri::Webview) {}

    pub fn enrich_browser_headers(_headers: &mut std::collections::HashMap<String, String>, _page_url: &str) {}

    pub fn eval_json(_webview: &tauri::Webview, _js: String) -> tokio::sync::oneshot::Receiver<String> {
        tokio::sync::oneshot::channel().1
    }

    pub fn set_mobile(_webview: &tauri::Webview, _on: bool, _reload: bool) {}

    pub fn attach_tab_webview_hooks(
        _app: &AppHandle,
        _tab_id: &str,
        _webview: &tauri::Webview,
        _services: HookServices,
    ) {
    }

    pub async fn load_unpacked_extension(
        _webview: tauri::Webview,
        _folder_path: String,
    ) -> Result<LoadedExtensionInfo, String> {
        Err("Chrome MV3 extensions in Tauri are only supported on Windows WebView2.".into())
    }

    pub async fn list_extensions(_webview: tauri::Webview) -> Result<Vec<LoadedExtensionInfo>, String> {
        Ok(Vec::new())
    }
}

pub use imp::{
    attach_tab_webview_hooks, enrich_browser_headers, eval_json, list_extensions, load_unpacked_extension, raise_webview, set_media_hold, set_mobile, set_webview_transparent,
};
