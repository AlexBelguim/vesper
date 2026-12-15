//! The built-in TabPaladin: bookmarks, notes and workflows kept on this
//! computer only.
//!
//! A small stand-in for the TabPaladin server, listening on 127.0.0.1. It
//! serves the TabPaladin web app from Vesper's own files and answers the part
//! of the server's API that the web app and Vesper need: the tree, the
//! workflows, the preferences. Everything that needs a real server (accounts,
//! shared links from a phone, importers, AI links) answers "nothing here".
//!
//! The data is one JSON file in the profile folder. Nothing leaves the PC.
//!
//! Who may talk to it: every API call carries the token (Vesper's own calls
//! have it from the config; the web app gets it from POST /api/login/home,
//! which only answers a page of this server itself). A web page of another
//! site cannot read anything: its requests carry another Origin, and there are
//! no CORS headers.

use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MAX_HEADER: usize = 64 * 1024;
const MAX_BODY: usize = 64 * 1024 * 1024;
const MAX_PREF_BYTES: usize = 64 * 1024;
const MAX_PREFS: usize = 100;
const MAX_OPS: usize = 1000;
const USER_ID: i64 = 1;
const USER_NAME: &str = "This computer";

/// Put into the web app's page: this edition has no server to push to, so
/// changes are saved at once and everything about accounts and other devices
/// is taken out of sight.
const PAGE_EXTRA: &str = r##"<script>
(() => {
  try { localStorage.setItem('tp_push_after_change', '1'); } catch (e) {}
  const css = `
    #sync-chip, #pushBtn, #pullBtn, #helper-status, .helper-desktop, #inbox-fab, #clipBtn,
    #auth-change-password, #auth-signout, #cfg-save, #users-block, #mcp-block, #ai-share-link,
    #imports-list, #imports-add, #push-after-change-hint, #storage-persist,
    label:has(> #cfg-url), label:has(> #imports-show-removed), label:has(> #push-after-change),
    .home-action.a-clip, .home-action.a-pull, .home-action.a-push, #bottom-nav [data-nav="inbox"],
    #cfg-origin-notice, .desktop-nav-item[data-route="inbox"], .da-signout, .da-sub, .dn-badge-sync,
    .vesper-local-hide { display: none !important; }`;
  const style = document.createElement('style');
  style.textContent = css;
  document.documentElement.appendChild(style);
  const tidy = () => {
    // Whole blocks of the settings sheet that are about a server: the title,
    // its text, and the line above it.
    for (const t of document.querySelectorAll('.block-title')) {
      const name = (t.textContent || '').trim();
      if (name !== 'Imports' && name !== 'AI chats') continue;
      t.classList.add('vesper-local-hide');
      const before = t.previousElementSibling;
      if (before && before.matches('hr.sep')) before.classList.add('vesper-local-hide');
      for (let n = t.nextElementSibling; n && !n.matches('hr.sep, .block-title, div[id$="-block"]'); n = n.nextElementSibling) {
        if (n.matches('p.hint')) n.classList.add('vesper-local-hide');
      }
    }
    const url = document.getElementById('cfg-url');
    const hint = url && url.closest('label') && url.closest('label').nextElementSibling;
    if (hint && hint.matches('small.hint')) hint.textContent = 'Your bookmarks, notes and workflows are kept on this computer, by Vesper.';
    const who = document.querySelector('#auth-signed-in > p.hint');
    if (who) who.classList.add('vesper-local-hide');
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', tidy); else tidy();
  // Vesper saves workflows and links here too. When this page comes back
  // into view and the saved tree is newer than the page's, load it again
  // (never over something the page has not saved yet).
  let seen = null;
  const check = async () => {
    try {
      const token = localStorage.getItem('tp_pwa_token');
      if (!token || document.visibilityState !== 'visible') return;
      const r = await fetch('/api/tree/version', { headers: { Authorization: 'Bearer ' + token } });
      if (!r.ok) return;
      const v = Number((await r.json()).version);
      if (seen !== null && v !== seen) {
        const typing = document.activeElement && /^(INPUT|TEXTAREA)$/.test(document.activeElement.tagName);
        const editing = document.activeElement && document.activeElement.isContentEditable;
        if (!typing && !editing && !window.__vesperOwnWrite) { location.reload(); return; }
      }
      window.__vesperOwnWrite = false;
      seen = v;
    } catch (e) {}
  };
  // The page's own saves move the version too: those are not news.
  const realFetch = window.fetch;
  window.fetch = function (input, init) {
    const p = realFetch.apply(this, arguments);
    try {
      const url = typeof input === 'string' ? input : (input && input.url) || '';
      const method = ((init && init.method) || (input && input.method) || 'GET').toUpperCase();
      if (method !== 'GET' && /\/api\/(tree|workflows|items|apps)/.test(url)) {
        window.__vesperOwnWrite = true;
        p.then(async (res) => { try { const j = await res.clone().json(); if (j && typeof j.version === 'number') seen = j.version; } catch (e) {} window.__vesperOwnWrite = false; }, () => { window.__vesperOwnWrite = false; });
      }
    } catch (e) {}
    return p;
  };
  document.addEventListener('visibilitychange', check);
  window.addEventListener('focus', check);
  setTimeout(check, 3000);
})();
</script>"##;

/// The web app's service worker keeps the app's files for use without a
/// network. Here the files are on this computer already, so it does nothing.
const SW_STUB: &str = "self.addEventListener('install', () => self.skipWaiting());\nself.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));\n";

#[derive(Clone)]
pub struct LocalServer {
    pub origin: String,
    pub port: u16,
}

struct Store {
    path: PathBuf,
    data: Value,
}

struct Shared {
    token: String,
    port: u16,
    web_dir: PathBuf,
    store: Mutex<Store>,
}

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..16].to_string()
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn fresh_data() -> Value {
    json!({
        "format": 1,
        "serverId": format!("local-{}", new_id()),
        "version": 1,
        "opsFloor": 1,
        "ops": [],
        "prefs": {},
        "roots": [
            { "id": new_id(), "kind": "folder", "title": "Bookmarks", "role": "bookmarks", "children": [] },
            { "id": new_id(), "kind": "folder", "title": "TabPaladin Workflows", "role": "workflows", "children": [] },
            { "id": new_id(), "kind": "folder", "title": "TabPaladin Notes", "role": "notes", "children": [] },
            { "id": new_id(), "kind": "folder", "title": "TabPaladin Pinned", "role": "pins", "children": [] }
        ]
    })
}

impl Store {
    fn open(path: PathBuf) -> Store {
        let read = |p: &Path| -> Option<Value> {
            let text = std::fs::read_to_string(p).ok()?;
            let v: Value = serde_json::from_str(&text).ok()?;
            (v.get("roots").map(|r| r.is_array()).unwrap_or(false) && v.get("version").and_then(|x| x.as_i64()).is_some()).then_some(v)
        };
        let existed = path.exists();
        // A file that is there but cannot be read is never overwritten: it is
        // set aside, and the backup (yesterday's at most) takes its place.
        let data = read(&path).or_else(|| {
            if existed {
                let aside = path.with_extension(format!("broken-{}.json", chrono::Utc::now().format("%Y%m%d-%H%M%S")));
                let _ = std::fs::rename(&path, aside);
            }
            read(&path.with_extension("backup.json"))
        });
        let fresh = data.is_none();
        let mut store = Store { path, data: data.unwrap_or_else(fresh_data) };
        if fresh {
            let _ = store.save();
        }
        store
    }

    fn save(&mut self) -> Result<(), String> {
        let text = serde_json::to_string(&self.data).map_err(|e| e.to_string())?;
        // Once a day the file as it was goes to the backup first.
        let backup = self.path.with_extension("backup.json");
        let stale = std::fs::metadata(&backup)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|age| age.as_secs() > 24 * 3600)
            .unwrap_or(true);
        if stale && self.path.exists() {
            let _ = std::fs::copy(&self.path, &backup);
        }
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("Could not save the bookmarks: {e}"))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("Could not save the bookmarks: {e}"))
    }

    fn version(&self) -> i64 {
        self.data["version"].as_i64().unwrap_or(0)
    }
    fn server_id(&self) -> String {
        self.data["serverId"].as_str().unwrap_or("local").to_string()
    }
    fn roots(&self) -> &Vec<Value> {
        static EMPTY: Vec<Value> = Vec::new();
        self.data["roots"].as_array().unwrap_or(&EMPTY)
    }

    /// The next version. An append or unappend is logged, so a page that
    /// missed only that can fold it in; anything else makes older copies pull.
    fn bump(&mut self, kind: &str, payload: Value) -> i64 {
        let base = self.version();
        let next = base + 1;
        self.data["version"] = json!(next);
        if kind == "append" || kind == "unappend" {
            let ops = self.data["ops"].as_array_mut();
            if let Some(ops) = ops {
                ops.push(json!({ "version": next, "baseVersion": base, "kind": kind, "payload": payload }));
                let extra = ops.len().saturating_sub(MAX_OPS);
                if extra > 0 {
                    ops.drain(..extra);
                }
            }
        } else {
            self.data["opsFloor"] = json!(next);
            self.data["ops"] = json!([]);
        }
        next
    }

    fn ops_since(&self, since: Option<i64>) -> Value {
        let current = self.version();
        let floor = self.data["opsFloor"].as_i64().unwrap_or(current);
        let incomplete = json!({ "version": current, "floor": floor, "complete": false, "ops": [] });
        let Some(n) = since else { return incomplete };
        if n < 0 || n > current {
            return incomplete;
        }
        if n == current {
            return json!({ "version": current, "floor": floor, "complete": true, "ops": [] });
        }
        if n < floor {
            return incomplete;
        }
        let mut at = n;
        let mut out = Vec::new();
        for op in self.data["ops"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
            let v = op["version"].as_i64().unwrap_or(0);
            if v <= n {
                continue;
            }
            if op["baseVersion"].as_i64() != Some(at) {
                return incomplete;
            }
            out.push(json!({ "version": v, "kind": op["kind"], "payload": op["payload"] }));
            at = v;
        }
        if at != current {
            return incomplete;
        }
        json!({ "version": current, "floor": floor, "complete": true, "ops": out })
    }
}

// --- The tree -------------------------------------------------------------

/// The tree as the server would store it: known kinds, an id on everything,
/// no bookmark without an address, nothing of the server's read-only archive.
fn normalize_roots(roots: &[Value]) -> Vec<Value> {
    fn clean(node: &Value, seen: &mut HashSet<String>) -> Option<Value> {
        let obj = node.as_object()?;
        let given = obj.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if obj.get("virtual").map(|v| v.as_bool().unwrap_or(true)).unwrap_or(false) || given.starts_with("imp:") || given == "imports:root" {
            return None;
        }
        let url = obj.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let kind = match obj.get("kind").and_then(|v| v.as_str()).unwrap_or("") {
            "root" | "folder" => "folder",
            "bookmark" => "bookmark",
            "note" => "note",
            _ if !url.is_empty() => "bookmark",
            _ => "folder",
        };
        let mut id = if given.is_empty() { new_id() } else { given };
        if seen.contains(&id) {
            id = new_id();
        }
        seen.insert(id.clone());
        let mut out = Map::new();
        out.insert("id".into(), json!(id));
        out.insert("kind".into(), json!(kind));
        out.insert("title".into(), json!(obj.get("title").and_then(|v| v.as_str()).unwrap_or("")));
        if kind == "bookmark" {
            if url.is_empty() {
                return None;
            }
            out.insert("url".into(), json!(url));
        }
        if kind == "folder" {
            if let Some(role) = obj.get("role").and_then(|v| v.as_str()) {
                if matches!(role, "bookmarks" | "pins" | "notes" | "workflows") {
                    out.insert("role".into(), json!(role));
                }
            }
        }
        if let Some(p) = obj.get("payload").filter(|p| p.is_object()) {
            out.insert("payload".into(), p.clone());
        }
        if kind == "folder" {
            let kids: Vec<Value> = obj
                .get("children")
                .and_then(|c| c.as_array())
                .map(|c| c.iter().filter_map(|n| clean(n, seen)).collect())
                .unwrap_or_default();
            out.insert("children".into(), Value::Array(kids));
        }
        Some(Value::Object(out))
    }
    let mut seen = HashSet::new();
    let mut out: Vec<Value> = roots.iter().filter_map(|n| clean(n, &mut seen)).collect();
    // One folder per role, at the top: a second one's children join the first.
    let mut first: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut i = 0;
    while i < out.len() {
        let role = out[i].get("role").and_then(|r| r.as_str()).map(|s| s.to_string());
        if let Some(role) = role {
            if let Some(&keep) = first.get(&role) {
                let mut dup = out.remove(i);
                let kids = dup["children"].as_array_mut().map(std::mem::take).unwrap_or_default();
                if let Some(c) = out[keep]["children"].as_array_mut() {
                    c.extend(kids);
                }
                continue;
            }
            first.insert(role, i);
        }
        i += 1;
    }
    out
}

fn find_node<'a>(nodes: &'a [Value], id: &str) -> Option<&'a Value> {
    for n in nodes {
        if n["id"].as_str() == Some(id) {
            return Some(n);
        }
        if let Some(hit) = n["children"].as_array().and_then(|c| find_node(c, id)) {
            return Some(hit);
        }
    }
    None
}

fn find_node_mut<'a>(nodes: &'a mut [Value], id: &str) -> Option<&'a mut Value> {
    for n in nodes.iter_mut() {
        if n["id"].as_str() == Some(id) {
            return Some(n);
        }
        if let Some(c) = n.get_mut("children").and_then(|c| c.as_array_mut()) {
            if let Some(hit) = find_node_mut(c, id) {
                return Some(hit);
            }
        }
    }
    None
}

/// Whose child is `id`? Some("") for a top-level node.
fn parent_of(nodes: &[Value], id: &str, parent: &str) -> Option<String> {
    for n in nodes {
        if n["id"].as_str() == Some(id) {
            return Some(parent.to_string());
        }
        if let Some(c) = n["children"].as_array() {
            if let Some(hit) = parent_of(c, id, n["id"].as_str().unwrap_or("")) {
                return Some(hit);
            }
        }
    }
    None
}

fn remove_node(nodes: &mut Vec<Value>, id: &str) -> bool {
    if let Some(pos) = nodes.iter().position(|n| n["id"].as_str() == Some(id)) {
        nodes.remove(pos);
        return true;
    }
    for n in nodes.iter_mut() {
        if let Some(c) = n.get_mut("children").and_then(|c| c.as_array_mut()) {
            if remove_node(c, id) {
                return true;
            }
        }
    }
    false
}

// --- HTTP -----------------------------------------------------------------

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    fn query_value(&self, key: &str) -> Option<String> {
        self.query.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            (k == key).then(|| v.to_string())
        })
    }
}

struct Response {
    status: u16,
    content_type: String,
    body: Vec<u8>,
}

fn reply(status: u16, body: Value) -> Response {
    Response { status, content_type: "application/json; charset=utf-8".into(), body: body.to_string().into_bytes() }
}
fn fail(status: u16, message: &str) -> Response {
    reply(status, json!({ "error": message }))
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        501 => "Not Implemented",
        _ => "Error",
    }
}

async fn read_request(stream: &mut TcpStream, buf: &mut Vec<u8>) -> Option<Request> {
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEADER {
            return None;
        }
        let mut chunk = [0u8; 8192];
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let target = first.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    if length > MAX_BODY {
        return None;
    }
    let body_start = head_end + 4;
    while buf.len() < body_start + length {
        let mut chunk = vec![0u8; 64 * 1024];
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = buf[body_start..body_start + length].to_vec();
    buf.drain(..body_start + length);
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };
    Some(Request { method, path, query, headers, body })
}

async fn serve(mut stream: TcpStream, shared: Arc<Shared>) {
    let mut buf = Vec::new();
    while let Some(req) = read_request(&mut stream, &mut buf).await {
        let res = handle(&req, &shared);
        let head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\r\n",
            res.status,
            reason(res.status),
            res.content_type,
            res.body.len()
        );
        if stream.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        if req.method != "HEAD" && stream.write_all(&res.body).await.is_err() {
            return;
        }
    }
}

fn handle(req: &Request, shared: &Shared) -> Response {
    // Only by its own name: a page elsewhere that points a name of its own at
    // 127.0.0.1 gets nothing.
    let own_hosts = [format!("127.0.0.1:{}", shared.port), format!("localhost:{}", shared.port)];
    if !req.header("host").map(|h| own_hosts.iter().any(|o| o == h)).unwrap_or(false) {
        return fail(403, "Not from here.");
    }
    let own_origin = |o: &str| own_hosts.iter().any(|h| o == format!("http://{h}"));
    let foreign = req.header("origin").map(|o| !own_origin(o)).unwrap_or(false);
    if foreign {
        return fail(403, "Not from here.");
    }
    if req.method == "OPTIONS" {
        return fail(405, "Not allowed.");
    }
    if !req.path.starts_with("/api/") {
        return if req.method == "GET" || req.method == "HEAD" { static_file(&req.path, shared) } else { fail(405, "Not allowed.") };
    }
    api(req, shared, req.header("origin").is_some())
}

fn user() -> Value {
    json!({ "id": USER_ID, "username": USER_NAME, "role": "user", "tenancyOwner": true })
}

fn api(req: &Request, shared: &Shared, from_own_page: bool) -> Response {
    let m = req.method.as_str();
    let p = req.path.as_str();
    let mut store = shared.store.lock().unwrap_or_else(|e| e.into_inner());
    let sid = store.server_id();

    // Without a token: what a page needs before it has one.
    match (m, p) {
        ("GET", "/api/health") => {
            return reply(200, json!({ "ok": true, "version": 2, "configured": true, "app": "tabpaladin", "serverId": sid, "local": true }))
        }
        ("GET", "/api/auth/status") => {
            return reply(200, json!({ "ok": true, "hasAccount": true, "legacyTokenEnabled": false, "homeLogin": true, "local": true }))
        }
        // The web app's sign-in: there is nobody to ask for a password, so
        // this server's own page is simply given the key.
        ("POST", "/api/login/home") => {
            if !from_own_page {
                return fail(403, "Not from here.");
            }
            return reply(
                200,
                json!({ "ok": true, "username": USER_NAME, "user": user(), "serverId": sid, "home": false,
                        "token": shared.token, "expiresAt": "2999-01-01T00:00:00.000Z" }),
            );
        }
        _ => {}
    }

    let given = req
        .header("authorization")
        .and_then(|h| h.strip_prefix("Bearer "))
        .or_else(|| req.header("x-api-key"))
        .unwrap_or("");
    if given.is_empty() || given != shared.token {
        return fail(401, "Not signed in.");
    }

    let stamp = |mut v: Value| -> Value {
        v["userId"] = json!(USER_ID);
        v["serverId"] = json!(sid);
        v
    };
    let wrong_account = |b: &Value, user_key: &str, server_key: &str| -> Option<Response> {
        let other_server = b.get(server_key).filter(|v| !v.is_null()).map(|v| v.as_str() != Some(sid.as_str())).unwrap_or(false);
        let other_user = b.get(user_key).filter(|v| !v.is_null()).map(|v| v.as_i64() != Some(USER_ID)).unwrap_or(false);
        (other_server || other_user).then(|| {
            reply(412, stamp(json!({ "error": "This working copy belongs to another account.", "code": "wrong-account" })))
        })
    };

    match (m, p) {
        ("GET", "/api/auth/me") => reply(200, json!({ "ok": true, "user": user(), "serverId": sid })),
        ("POST", "/api/logout") => reply(200, json!({ "ok": true })),

        ("GET", "/api/tree") => reply(200, stamp(json!({ "ok": true, "version": store.version(), "roots": store.roots() }))),
        ("GET", "/api/tree/version") => reply(200, stamp(json!({ "ok": true, "version": store.version() }))),
        ("GET", "/api/tree/ops") => {
            let mut out = store.ops_since(req.query_value("since").and_then(|s| s.parse::<i64>().ok()));
            out["ok"] = json!(true);
            reply(200, stamp(out))
        }
        ("PUT", "/api/tree") => {
            let b = req.json();
            let Some(roots) = b.get("roots").and_then(|r| r.as_array()) else {
                return fail(400, "Missing roots (array of top-level nodes).");
            };
            if let Some(r) = wrong_account(&b, "baseUserId", "baseServerId") {
                return r;
            }
            let current = store.version();
            if !b.get("force").and_then(|f| f.as_bool()).unwrap_or(false) {
                match b.get("baseVersion").and_then(|v| v.as_i64()) {
                    None => return fail(400, "Missing baseVersion — pull first, or pass force:true to overwrite."),
                    Some(v) if v != current => {
                        return reply(409, json!({ "error": "The tree changed since your last pull. Pull, then push again.", "version": current }))
                    }
                    _ => {}
                }
            }
            let before = store.data["roots"].take();
            let before_version = store.data["version"].clone();
            let (floor, ops) = (store.data["opsFloor"].clone(), store.data["ops"].clone());
            store.data["roots"] = Value::Array(normalize_roots(roots));
            let version = store.bump("replace", Value::Null);
            if let Err(e) = store.save() {
                store.data["roots"] = before;
                store.data["version"] = before_version;
                store.data["opsFloor"] = floor;
                store.data["ops"] = ops;
                return fail(500, &e);
            }
            reply(200, stamp(json!({ "ok": true, "version": version })))
        }

        ("POST", "/api/workflows") => {
            let b = req.json();
            if let Some(r) = wrong_account(&b, "expectUserId", "expectServerId") {
                return r;
            }
            let root_id = b["rootId"].as_str().unwrap_or("").to_string();
            let w = &b["workflow"];
            let (wid, title) = (w["id"].as_str().unwrap_or("").to_string(), w["title"].as_str().unwrap_or("").to_string());
            let tabs: Vec<(String, String, String)> = w["tabs"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|t| {
                            let (id, url) = (t["id"].as_str()?, t["url"].as_str()?);
                            let title = t["title"].as_str().filter(|s| !s.is_empty()).unwrap_or(url);
                            (!id.is_empty() && !url.is_empty()).then(|| (id.to_string(), title.to_string(), url.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            if root_id.is_empty() || wid.is_empty() || title.is_empty() || tabs.len() != w["tabs"].as_array().map(|a| a.len()).unwrap_or(usize::MAX) {
                return fail(400, "Expected {rootId, workflow: {id, title, tabs: [{id, title, url}]}}.");
            }
            let created_at = w["createdAt"].as_str().map(|s| s.to_string()).unwrap_or_else(now_iso);
            let base = store.version();
            let real_root = store.roots().iter().find(|n| n["role"].as_str() == Some("workflows")).and_then(|n| n["id"].as_str()).map(|s| s.to_string());
            if real_root.as_deref() != Some(root_id.as_str()) {
                return reply(409, stamp(json!({ "error": "There is no such workflows folder. Nothing was saved.", "code": "no-root", "rootId": real_root })));
            }
            // Everything is checked before anything is written.
            let mut conflicts = Vec::new();
            let mut already = Vec::new();
            let folder_there = match find_node(store.roots(), &wid) {
                Some(n) => {
                    let same = n["kind"] == "folder" && n["title"].as_str() == Some(title.as_str()) && parent_of(store.roots(), &wid, "").as_deref() == Some(root_id.as_str());
                    if same { already.push(wid.clone()) } else { conflicts.push(wid.clone()) }
                    true
                }
                None => false,
            };
            let mut to_add = Vec::new();
            for (id, t, url) in &tabs {
                match find_node(store.roots(), id) {
                    Some(n) => {
                        let same = n["kind"] == "bookmark" && n["url"].as_str() == Some(url.as_str()) && parent_of(store.roots(), id, "").as_deref() == Some(wid.as_str());
                        if same { already.push(id.clone()) } else { conflicts.push(id.clone()) }
                    }
                    None => to_add.push((id.clone(), t.clone(), url.clone())),
                }
            }
            if !conflicts.is_empty() {
                return reply(409, stamp(json!({ "error": "Some of these ids are already something else here. Nothing was saved.", "code": "conflict", "ids": conflicts })));
            }
            let snapshot = store.data.clone();
            let mut created = Vec::new();
            let roots = store.data["roots"].as_array_mut().expect("roots");
            if !folder_there {
                let payload = json!({ "createdAt": created_at });
                if let Some(c) = find_node_mut(roots, &root_id).and_then(|r| r.get_mut("children")).and_then(|c| c.as_array_mut()) {
                    c.push(json!({ "id": wid, "kind": "folder", "title": title, "payload": payload, "children": [] }));
                }
                created.push(json!({ "id": wid, "parentId": root_id, "kind": "folder", "title": title, "payload": payload }));
            }
            for (id, t, url) in to_add {
                if let Some(c) = find_node_mut(roots, &wid).and_then(|r| r.get_mut("children")).and_then(|c| c.as_array_mut()) {
                    c.push(json!({ "id": id, "kind": "bookmark", "title": t, "url": url }));
                }
                created.push(json!({ "id": id, "parentId": wid, "kind": "bookmark", "title": t, "url": url }));
            }
            let version = if created.is_empty() { base } else { store.bump("append", json!({ "nodes": created })) };
            if !created.is_empty() {
                if let Err(e) = store.save() {
                    store.data = snapshot;
                    return fail(500, &e);
                }
            }
            reply(200, stamp(json!({ "ok": true, "baseVersion": base, "version": version, "created": created, "already": already })))
        }

        ("POST", "/api/items/remove-bookmarks") => {
            let b = req.json();
            let list: Vec<(String, String)> = b["items"]
                .as_array()
                .map(|a| a.iter().filter_map(|it| Some((it["id"].as_str()?.to_string(), it["url"].as_str()?.to_string()))).collect())
                .unwrap_or_default();
            if list.is_empty() || list.len() > 100 || list.len() != b["items"].as_array().map(|a| a.len()).unwrap_or(0) {
                return fail(400, "Expected up to 100 {id, url} bookmarks.");
            }
            let base = store.version();
            let snapshot = store.data.clone();
            let (mut removed, mut kept, mut gone) = (Vec::new(), Vec::new(), Vec::new());
            for (id, url) in list {
                let same = match find_node(store.roots(), &id) {
                    None => {
                        gone.push(id);
                        continue;
                    }
                    Some(n) => n["kind"] == "bookmark" && n["url"].as_str() == Some(url.as_str()),
                };
                if !same {
                    kept.push(id);
                    continue;
                }
                remove_node(store.data["roots"].as_array_mut().expect("roots"), &id);
                removed.push(json!({ "id": id, "kind": "bookmark", "url": url }));
            }
            let version = if removed.is_empty() { base } else { store.bump("unappend", json!({ "items": removed })) };
            if !removed.is_empty() {
                if let Err(e) = store.save() {
                    store.data = snapshot;
                    return fail(500, &e);
                }
            }
            reply(200, stamp(json!({ "ok": true, "baseVersion": base, "version": version, "removed": removed, "kept": kept, "gone": gone })))
        }

        // The folder YouTube's Save button files into: made when asked for.
        ("POST", "/api/apps/folder") => {
            let b = req.json();
            if b["app"].as_str() != Some("youtube") {
                return fail(400, "Unknown app.");
            }
            fn has_app(nodes: &[Value]) -> bool {
                nodes.iter().any(|n| n["payload"]["app"].as_str() == Some("youtube") || n["children"].as_array().map(|c| has_app(c)).unwrap_or(false))
            }
            if has_app(store.roots()) {
                return reply(200, stamp(json!({ "ok": true, "created": false })));
            }
            let snapshot = store.data.clone();
            let base = store.version();
            let id = new_id();
            let roots = store.data["roots"].as_array_mut().expect("roots");
            let host = roots.iter().position(|n| n["role"].as_str() == Some("bookmarks"));
            let parent_id = host.and_then(|i| roots[i]["id"].as_str().map(|s| s.to_string()));
            let node = json!({ "id": id, "kind": "folder", "title": "YouTube", "payload": { "app": "youtube" }, "children": [] });
            match host.and_then(|i| roots[i].get_mut("children")).and_then(|c| c.as_array_mut()) {
                Some(c) => c.push(node),
                None => roots.push(node),
            }
            let listed = json!({ "id": id, "parentId": parent_id, "kind": "folder", "title": "YouTube", "payload": { "app": "youtube" } });
            let version = store.bump("append", json!({ "nodes": [listed.clone()] }));
            if let Err(e) = store.save() {
                store.data = snapshot;
                return fail(500, &e);
            }
            reply(200, stamp(json!({ "ok": true, "created": true, "node": listed, "baseVersion": base, "version": version })))
        }

        ("GET", "/api/prefs") => reply(200, json!({ "ok": true, "prefs": store.data["prefs"] })),
        (_, key_path) if key_path.starts_with("/api/prefs/") => {
            let key = &key_path["/api/prefs/".len()..];
            let ok_key = !key.is_empty()
                && key.len() <= 64
                && key.chars().next().map(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).unwrap_or(false)
                && key.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
            if !ok_key {
                return fail(400, "Key: 1-64 letters, numbers, dots, dashes or underscores, starting with a letter or number.");
            }
            let current = store.data["prefs"].get(key).cloned();
            match m {
                "GET" => match current {
                    Some(c) => reply(200, json!({ "ok": true, "key": key, "value": c["value"], "updatedAt": c["updatedAt"] })),
                    None => fail(404, "No such preference."),
                },
                "PUT" => {
                    let b = req.json();
                    let Some(value) = b.get("value") else { return fail(400, "Missing value.") };
                    if value.to_string().len() > MAX_PREF_BYTES {
                        return fail(413, "A preference holds at most 64 KB.");
                    }
                    if let Some(base) = b.get("baseUpdatedAt") {
                        let have = current.as_ref().map(|c| c["updatedAt"].clone()).unwrap_or(Value::Null);
                        if &have != base {
                            return reply(409, json!({ "error": "Changed since you read it.", "current": current }));
                        }
                    }
                    if current.is_none() && store.data["prefs"].as_object().map(|o| o.len()).unwrap_or(0) >= MAX_PREFS {
                        return fail(429, "At most 100 preferences.");
                    }
                    // Strictly later than what it replaces.
                    let mut at = now_iso();
                    if current.as_ref().and_then(|c| c["updatedAt"].as_str()).map(|old| old >= at.as_str()).unwrap_or(false) {
                        at = (chrono::Utc::now() + chrono::Duration::milliseconds(2)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                    }
                    let snapshot = store.data.clone();
                    store.data["prefs"][key] = json!({ "value": value, "updatedAt": at });
                    if let Err(e) = store.save() {
                        store.data = snapshot;
                        return fail(500, &e);
                    }
                    reply(200, json!({ "ok": true, "key": key, "value": value, "updatedAt": at }))
                }
                "DELETE" => {
                    let deleted = store.data["prefs"].as_object_mut().map(|o| o.remove(key).is_some()).unwrap_or(false);
                    if deleted {
                        let _ = store.save();
                    }
                    reply(200, json!({ "ok": true, "deleted": deleted }))
                }
                _ => fail(405, "Not allowed."),
            }
        }

        // What needs a real server: there is none of it here.
        ("GET", "/api/shares") => reply(200, json!({ "ok": true, "shares": [] })),
        ("GET", "/api/shares/stats") => reply(200, json!({ "ok": true, "apps": {} })),
        ("GET", "/api/shared") => reply(200, json!({ "ok": true, "links": [] })),
        ("GET", "/api/proposals") | ("GET", "/api/proposals/review") => reply(200, json!({ "ok": true, "proposals": [] })),
        ("GET", "/api/imports") => reply(200, json!({ "ok": true, "sources": [] })),
        ("GET", "/api/mcp/tokens") => reply(200, json!({ "ok": true, "tokens": [], "endpoint": "" })),
        ("GET", "/api/users") => reply(200, json!({ "ok": true, "users": [] })),
        ("GET", "/api/history") => reply(200, json!({ "ok": true, "snapshots": [] })),
        ("POST", "/api/link-info") => reply(200, json!({ "ok": true, "info": {} })),
        _ => fail(501, "Not in this edition: TabPaladin runs on this computer only."),
    }
}

fn static_file(path: &str, shared: &Shared) -> Response {
    let rel = path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    let plain = |status: u16, text: &str| Response { status, content_type: "text/plain; charset=utf-8".into(), body: text.as_bytes().to_vec() };
    if rel.split('/').any(|part| part.is_empty() || part.starts_with('.') || part.contains('\\') || part.contains(':')) {
        return plain(404, "not found");
    }
    if rel == "sw.js" {
        return Response { status: 200, content_type: "text/javascript; charset=utf-8".into(), body: SW_STUB.as_bytes().to_vec() };
    }
    let file = shared.web_dir.join(rel);
    let Ok(mut bytes) = std::fs::read(&file) else { return plain(404, "not found") };
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let content_type = match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "webmanifest" => "application/json; charset=utf-8",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "jpg" | "jpeg" => "image/jpeg",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    };
    if rel == "index.html" {
        let html = String::from_utf8_lossy(&bytes).to_string();
        let html = match html.find("<head>") {
            Some(i) => format!("{}{}{}", &html[..i + 6], PAGE_EXTRA, &html[i + 6..]),
            None => format!("{PAGE_EXTRA}{html}"),
        };
        bytes = html.into_bytes();
    }
    Response { status: 200, content_type: content_type.into(), body: bytes }
}

static RUNNING: std::sync::OnceLock<LocalServer> = std::sync::OnceLock::new();

/// The built-in TabPaladin, when it has been started in this run.
pub fn running() -> Option<LocalServer> {
    RUNNING.get().cloned()
}

/// A new key for the built-in TabPaladin.
pub fn new_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

/// Start listening. `port` is the one used before (so the web app's own data
/// in the browser, which goes by address, stays with it); when it is taken,
/// or 0, another is picked.
pub fn start(data_file: PathBuf, web_dir: PathBuf, token: String, port: u16) -> Result<LocalServer, String> {
    if let Some(s) = running() {
        return Ok(s);
    }
    if !web_dir.join("index.html").exists() {
        return Err(format!("The TabPaladin web app is missing from {}", web_dir.display()));
    }
    let listener = std::net::TcpListener::bind(("127.0.0.1", port))
        .or_else(|_| std::net::TcpListener::bind(("127.0.0.1", 0)))
        .map_err(|e| format!("Could not start the built-in TabPaladin: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let shared = Arc::new(Shared { token, port, web_dir, store: Mutex::new(Store::open(data_file)) });
    tauri::async_runtime::spawn(async move {
        let Ok(listener) = TcpListener::from_std(listener) else { return };
        loop {
            let Ok((stream, _)) = listener.accept().await else { continue };
            let shared = shared.clone();
            tokio::spawn(serve(stream, shared));
        }
    });
    let server = LocalServer { origin: format!("http://127.0.0.1:{port}"), port };
    let _ = RUNNING.set(server.clone());
    Ok(server)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(dir: &Path) -> Shared {
        Shared { token: "key".into(), port: 4000, web_dir: dir.to_path_buf(), store: Mutex::new(Store::open(dir.join("tp.json"))) }
    }
    fn call(s: &Shared, method: &str, target: &str, body: Value, token: Option<&str>) -> (u16, Value) {
        let (path, query) = target.split_once('?').map(|(p, q)| (p.to_string(), q.to_string())).unwrap_or((target.to_string(), String::new()));
        let mut headers = vec![("Host".to_string(), "127.0.0.1:4000".to_string())];
        if let Some(t) = token {
            headers.push(("Authorization".into(), format!("Bearer {t}")));
        }
        let req = Request { method: method.into(), path, query, headers, body: body.to_string().into_bytes() };
        let res = handle(&req, s);
        (res.status, serde_json::from_slice(&res.body).unwrap_or(Value::Null))
    }
    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("vesper-tp-local-{}", new_id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn tree_workflows_prefs_and_restart() {
        let dir = temp();
        let s = shared(&dir);
        let k = Some("key");
        assert_eq!(call(&s, "GET", "/api/tree", Value::Null, None).0, 401);
        assert_eq!(call(&s, "GET", "/api/tree", Value::Null, Some("wrong")).0, 401);
        let (_, tree) = call(&s, "GET", "/api/tree", Value::Null, k);
        assert_eq!(tree["version"], 1);
        let roots = tree["roots"].as_array().unwrap().clone();
        let wf_root = roots.iter().find(|n| n["role"] == "workflows").unwrap()["id"].as_str().unwrap().to_string();

        // a push from an old base is refused, the right one goes in
        let mut mine = roots.clone();
        mine[0]["children"] = json!([{ "id": "bm1", "kind": "bookmark", "title": "Tea", "url": "https://example.org/tea" }, { "kind": "bookmark", "title": "no address" }]);
        assert_eq!(call(&s, "PUT", "/api/tree", json!({ "roots": mine, "baseVersion": 0 }), k).0, 409);
        let (st, out) = call(&s, "PUT", "/api/tree", json!({ "roots": mine, "baseVersion": 1, "baseUserId": 1 }), k);
        assert_eq!((st, out["version"].as_i64()), (200, Some(2)));
        assert_eq!(call(&s, "PUT", "/api/tree", json!({ "roots": mine, "baseVersion": 2, "baseServerId": "elsewhere" }), k).0, 412);

        // a workflow is appended and logged; saving it again adds nothing
        let wf = json!({ "rootId": wf_root, "workflow": { "id": "wf1", "title": "Reading", "tabs": [{ "id": "t1", "title": "", "url": "https://example.org/a" }] } });
        let (st, out) = call(&s, "POST", "/api/workflows", wf.clone(), k);
        assert_eq!((st, out["version"].as_i64(), out["created"].as_array().unwrap().len()), (200, Some(3), 2));
        let (_, again) = call(&s, "POST", "/api/workflows", wf, k);
        assert_eq!((again["version"].as_i64(), again["already"].as_array().unwrap().len()), (Some(3), 2));
        let (_, ops) = call(&s, "GET", "/api/tree/ops?since=2", Value::Null, k);
        assert_eq!((ops["complete"].as_bool(), ops["ops"].as_array().unwrap().len()), (Some(true), 1));
        let (_, old) = call(&s, "GET", "/api/tree/ops?since=1", Value::Null, k);
        assert_eq!(old["complete"], false);
        let bad = json!({ "rootId": "nope", "workflow": { "id": "wf2", "title": "X", "tabs": [] } });
        assert_eq!(call(&s, "POST", "/api/workflows", bad, k).0, 409);

        // a link is taken out only while it is still that link
        let (_, out) = call(&s, "POST", "/api/items/remove-bookmarks", json!({ "items": [{ "id": "bm1", "url": "https://other" }, { "id": "t1", "url": "https://example.org/a" }, { "id": "zz", "url": "x" }] }), k);
        assert_eq!((out["removed"].as_array().unwrap().len(), out["kept"][0].as_str(), out["gone"][0].as_str()), (1, Some("bm1"), Some("zz")));

        // preferences
        assert_eq!(call(&s, "GET", "/api/prefs/vesper.layouts", Value::Null, k).0, 404);
        let (st, put) = call(&s, "PUT", "/api/prefs/vesper.layouts", json!({ "value": { "v": 1 } }), k);
        assert_eq!(st, 200);
        assert_eq!(call(&s, "PUT", "/api/prefs/vesper.layouts", json!({ "value": 2, "baseUpdatedAt": "old" }), k).0, 409);
        assert_eq!(call(&s, "PUT", "/api/prefs/vesper.layouts", json!({ "value": 2, "baseUpdatedAt": put["updatedAt"] }), k).0, 200);
        assert_eq!(call(&s, "PUT", "/api/prefs/Bad Key", json!({ "value": 1 }), k).0, 400);

        // the YouTube folder is made once
        let (_, made) = call(&s, "POST", "/api/apps/folder", json!({ "app": "youtube" }), k);
        assert_eq!(made["created"], true);
        assert_eq!(call(&s, "POST", "/api/apps/folder", json!({ "app": "youtube" }), k).1["created"], false);

        // all of it is still there after a restart
        let version = call(&s, "GET", "/api/tree/version", Value::Null, k).1["version"].as_i64();
        drop(s);
        let s = shared(&dir);
        let (_, tree) = call(&s, "GET", "/api/tree", Value::Null, k);
        assert_eq!(tree["version"].as_i64(), version);
        assert!(find_node(tree["roots"].as_array().unwrap(), "wf1").is_some());
        assert!(find_node(tree["roots"].as_array().unwrap(), "bm1").is_some());
        assert!(find_node(tree["roots"].as_array().unwrap(), "t1").is_none());
        assert_eq!(call(&s, "GET", "/api/prefs/vesper.layouts", Value::Null, k).1["value"], 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_its_own_page_gets_the_key() {
        let dir = temp();
        let s = shared(&dir);
        let req = |host: &str, origin: Option<&str>| {
            let mut headers = vec![("Host".to_string(), host.to_string())];
            if let Some(o) = origin {
                headers.push(("Origin".into(), o.to_string()));
            }
            let r = Request { method: "POST".into(), path: "/api/login/home".into(), query: String::new(), headers, body: b"{}".to_vec() };
            let res = handle(&r, &s);
            (res.status, serde_json::from_slice::<Value>(&res.body).unwrap_or(Value::Null))
        };
        let (st, body) = req("127.0.0.1:4000", Some("http://127.0.0.1:4000"));
        assert_eq!((st, body["token"].as_str()), (200, Some("key")));
        assert_eq!(req("127.0.0.1:4000", Some("https://evil.example")).0, 403);
        assert_eq!(req("127.0.0.1:4000", None).0, 403);
        assert_eq!(req("evil.example:4000", Some("http://evil.example:4000")).0, 403);
        // files outside the web app's folder are not served
        assert_eq!(static_file("/../tp.json", &s).status, 404);
        assert_eq!(static_file("/tp.json", &s).status, 200); // inside the folder in this test
        assert_eq!(static_file("/sw.js", &s).status, 200);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_broken_file_is_set_aside_not_overwritten() {
        let dir = temp();
        std::fs::write(dir.join("tp.json"), "{ not json").unwrap();
        let s = shared(&dir);
        assert_eq!(call(&s, "GET", "/api/tree/version", Value::Null, Some("key")).1["version"], 1);
        let kept = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).any(|e| e.file_name().to_string_lossy().contains("broken-"));
        assert!(kept);
        let _ = std::fs::remove_dir_all(dir);
    }
}
