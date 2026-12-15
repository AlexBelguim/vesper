use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TpWorkflowTab {
    pub id: String,
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TpWorkflowSummary {
    pub id: String,
    pub root_id: Option<String>,
    pub title: String,
    pub created_at: Option<String>,
    pub tabs: Vec<TpWorkflowTab>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TpBookmarkItem {
    pub id: String,
    pub title: String,
    pub url: String,
    pub folder_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabPaladinSnapshot {
    pub connected: bool,
    pub server_url: String,
    pub username: Option<String>,
    pub user_id: Option<i64>,
    pub server_id: Option<String>,
    pub version: Option<i64>,
    pub workflows_root_id: Option<String>,
    pub workflows: Vec<TpWorkflowSummary>,
    pub bookmarks: Vec<TpBookmarkItem>,
    pub last_synced: Option<String>,
    pub last_error: Option<String>,
}

struct TpStateInner {
    version: Option<i64>,
    user_id: Option<i64>,
    username: Option<String>,
    server_id: Option<String>,
    roots: Vec<Value>,
    workflows_root_id: Option<String>,
    workflows: Vec<TpWorkflowSummary>,
    bookmarks: Vec<TpBookmarkItem>,
    last_synced: Option<String>,
    last_error: Option<String>,
    /// Vesper's split-view layout per workflow id, as stored on the server.
    layouts: serde_json::Map<String, Value>,
}

pub struct TabPaladinService {
    inner: Mutex<TpStateInner>,
    client: reqwest::Client,
}

pub fn random_tp_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..16].to_string()
}

fn find_workflows_root(nodes: &[Value]) -> Option<&Value> {
    for node in nodes {
        let kind = node.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let role = node.get("role").and_then(|v| v.as_str()).unwrap_or("");
        let title = node.get("title").and_then(|v| v.as_str()).unwrap_or("");
        if kind == "folder" && (role == "workflows" || title == "TabPaladin Workflows") {
            return Some(node);
        }
        if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
            if let Some(hit) = find_workflows_root(children) {
                return Some(hit);
            }
        }
    }
    None
}

fn collect_bookmarks(nodes: &[Value], prefix: &str, out: &mut Vec<TpBookmarkItem>) {
    for node in nodes {
        let kind = node.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let title = node
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if kind == "bookmark" {
            if let (Some(id), Some(url)) = (
                node.get("id").and_then(|v| v.as_str()),
                node.get("url").and_then(|v| v.as_str()),
            ) {
                out.push(TpBookmarkItem {
                    id: id.to_string(),
                    title: if title.is_empty() { url.to_string() } else { title },
                    url: url.to_string(),
                    folder_path: prefix.to_string(),
                });
            }
        } else if kind == "folder" {
            let role = node.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if role == "workflows" || role == "notes" {
                continue;
            }
            let next_prefix = if prefix.is_empty() {
                title
            } else {
                format!("{prefix} / {title}")
            };
            if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
                collect_bookmarks(children, &next_prefix, out);
            }
        }
    }
}

fn extract_workflows(root: Option<&Value>) -> (Option<String>, Vec<TpWorkflowSummary>) {
    let Some(wf_root) = root else {
        return (None, Vec::new());
    };
    let root_id = wf_root
        .get("id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let mut workflows = Vec::new();
    if let Some(children) = wf_root.get("children").and_then(|c| c.as_array()) {
        for child in children {
            let kind = child.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            if kind != "folder" {
                continue;
            }
            let Some(id) = child.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let title = child
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Workflow")
                .to_string();
            let created_at = child
                .get("createdAt")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let mut tabs = Vec::new();
            if let Some(items) = child.get("children").and_then(|c| c.as_array()) {
                for item in items {
                    if item.get("kind").and_then(|v| v.as_str()) == Some("bookmark") {
                        if let (Some(bid), Some(url)) = (
                            item.get("id").and_then(|v| v.as_str()),
                            item.get("url").and_then(|v| v.as_str()),
                        ) {
                            let btitle = item
                                .get("title")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .unwrap_or(url)
                                .to_string();
                            tabs.push(TpWorkflowTab {
                                id: bid.to_string(),
                                title: btitle,
                                url: url.to_string(),
                            });
                        }
                    }
                }
            }
            workflows.push(TpWorkflowSummary {
                id: id.to_string(),
                root_id: root_id.clone(),
                title,
                created_at,
                tabs,
            });
        }
    }
    (root_id, workflows)
}

fn replace_workflow_children_mut(
    nodes: &mut [Value],
    workflow_id: &str,
    new_children: Vec<Value>,
) -> bool {
    for node in nodes {
        let kind = node.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let id = node.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if kind == "folder" && id == workflow_id {
            if let Some(obj) = node.as_object_mut() {
                obj.insert("children".to_string(), Value::Array(new_children));
                return true;
            }
        }
        if let Some(children) = node.get_mut("children").and_then(|c| c.as_array_mut()) {
            if replace_workflow_children_mut(children, workflow_id, new_children.clone()) {
                return true;
            }
        }
    }
    false
}

fn find_bookmarks_root_id(nodes: &[Value]) -> Option<String> {
    for node in nodes {
        let kind = node.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let role = node.get("role").and_then(|v| v.as_str()).unwrap_or("");
        if kind == "folder" && role == "bookmarks" {
            if let Some(id) = node.get("id").and_then(|v| v.as_str()) {
                return Some(id.to_string());
            }
        }
    }
    nodes
        .iter()
        .find(|n| n.get("kind").and_then(|v| v.as_str()) == Some("folder"))
        .and_then(|n| n.get("id").and_then(|v| v.as_str()))
        .map(|s| s.to_string())
}

impl TabPaladinService {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            inner: Mutex::new(TpStateInner {
                version: None,
                user_id: None,
                username: None,
                server_id: None,
                roots: Vec::new(),
                workflows_root_id: None,
                workflows: Vec::new(),
                bookmarks: Vec::new(),
                last_synced: None,
                last_error: None,
                layouts: serde_json::Map::new(),
            }),
            client,
        }
    }

    pub fn snapshot(&self, server_url: &str, token: &str) -> TabPaladinSnapshot {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        TabPaladinSnapshot {
            connected: !token.trim().is_empty() && guard.version.is_some(),
            server_url: server_url.to_string(),
            username: guard.username.clone(),
            user_id: guard.user_id,
            server_id: guard.server_id.clone(),
            version: guard.version,
            workflows_root_id: guard.workflows_root_id.clone(),
            workflows: guard.workflows.clone(),
            bookmarks: guard.bookmarks.clone(),
            last_synced: guard.last_synced.clone(),
            last_error: guard.last_error.clone(),
        }
    }

    pub fn clear(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.version = None;
        guard.user_id = None;
        guard.username = None;
        guard.server_id = None;
        guard.roots.clear();
        guard.workflows_root_id = None;
        guard.workflows.clear();
        guard.bookmarks.clear();
        guard.last_synced = None;
        guard.last_error = None;
        guard.layouts.clear();
    }

    pub fn get_workflow(&self, workflow_id: &str) -> Option<TpWorkflowSummary> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .workflows
            .iter()
            .find(|w| w.id == workflow_id)
            .cloned()
    }

    pub async fn login_password(
        &self,
        server_url: &str,
        username: &str,
        password: &str,
    ) -> Result<String, String> {
        let url = format!("{}/api/login", server_url.trim_end_matches('/'));
        let resp = self
            .client
            .post(&url)
            .json(&json!({ "username": username, "password": password }))
            .send()
            .await
            .map_err(|e| format!("Failed to reach TabPaladin: {e}"))?;
        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("Invalid response from TabPaladin: {e}"))?;
        if !status.is_success() {
            let msg = body
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Sign in failed");
            return Err(msg.to_string());
        }
        let token = body
            .get("token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "TabPaladin login response did not include a token".to_string())?
            .to_string();
        if let Some(uname) = body.get("username").and_then(|v| v.as_str()) {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.username = Some(uname.to_string());
        }
        self.sync(server_url, &token).await?;
        Ok(token)
    }

    pub async fn login_via_home(
        &self,
        server_url: &str,
        home_sid: &str,
    ) -> Result<String, String> {
        let base = server_url.trim_end_matches('/');
        let url = format!("{base}/api/login/home");
        let resp = self
            .client
            .post(&url)
            .header("Cookie", format!("home_sid={home_sid}"))
            .json(&json!({}))
            .send()
            .await
            .map_err(|e| format!("Failed to reach TabPaladin: {e}"))?;
        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("Invalid response from TabPaladin: {e}"))?;
        if !status.is_success() {
            let msg = body
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("TabPaladin Home SSO failed");
            return Err(msg.to_string());
        }
        let token = body
            .get("token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "TabPaladin Home SSO response did not include a token".to_string())?
            .to_string();
        if let Some(uname) = body.get("username").and_then(|v| v.as_str()) {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.username = Some(uname.to_string());
        }
        self.sync(server_url, &token).await?;
        Ok(token)
    }

    pub async fn sync(&self, server_url: &str, token: &str) -> Result<TabPaladinSnapshot, String> {
        if token.trim().is_empty() {
            return Err("Connect TabPaladin with your session token or sign in first.".to_string());
        }
        let base = server_url.trim_end_matches('/');

        // Best-effort /api/auth/me for username
        if let Ok(me_resp) = self
            .client
            .get(format!("{base}/api/auth/me"))
            .bearer_auth(token)
            .send()
            .await
        {
            if me_resp.status().is_success() {
                if let Ok(me) = me_resp.json::<Value>().await {
                    if let Some(uname) = me
                        .get("user")
                        .and_then(|u| u.get("username"))
                        .and_then(|v| v.as_str())
                    {
                        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.username = Some(uname.to_string());
                    }
                }
            }
        }

        let resp = self
            .client
            .get(format!("{base}/api/tree"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| {
                let msg = format!("Failed to reach TabPaladin: {e}");
                self.inner.lock().unwrap_or_else(|e2| e2.into_inner()).last_error = Some(msg.clone());
                msg
            })?;

        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("Invalid tree JSON from TabPaladin: {e}"))?;

        if !status.is_success() {
            let msg = body
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("TabPaladin auth error")
                .to_string();
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).last_error = Some(msg.clone());
            return Err(msg);
        }

        let version = body.get("version").and_then(|v| v.as_i64());
        let user_id = body.get("userId").and_then(|v| v.as_i64());
        let server_id = body
            .get("serverId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let roots = body
            .get("roots")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let (wf_root_id, workflows) = extract_workflows(find_workflows_root(&roots));
        let mut bookmarks = Vec::new();
        collect_bookmarks(&roots, "", &mut bookmarks);
        let stamp = chrono::Local::now().format("%H:%M:%S").to_string();

        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.version = version;
            guard.user_id = user_id;
            guard.server_id = server_id;
            guard.roots = roots;
            guard.workflows_root_id = wf_root_id;
            guard.workflows = workflows;
            guard.bookmarks = bookmarks;
            guard.last_synced = Some(stamp);
            guard.last_error = None;
        }
        // Layouts are an extra: a failure here must not fail the sync.
        if let Ok(Some(map)) = self.fetch_layouts(server_url, token).await {
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).layouts = map;
        }

        Ok(self.snapshot(server_url, token))
    }

    /// Vesper keeps how a workflow's tabs are arranged (its split view) in
    /// TabPaladin's per-account preferences, under this key:
    /// `{ v: 1, workflows: { <workflow id>: <split tree with bookmark ids> } }`.
    /// Other TabPaladin clients never read it.
    const LAYOUTS_KEY: &'static str = "vesper.layouts";

    /// Ok(None): the server has no such preference yet.
    async fn fetch_layouts(&self, server_url: &str, token: &str) -> Result<Option<serde_json::Map<String, Value>>, String> {
        let base = server_url.trim_end_matches('/');
        let resp = self
            .client
            .get(format!("{base}/api/prefs/{}", Self::LAYOUTS_KEY))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| format!("Failed to reach TabPaladin: {e}"))?;
        if resp.status().as_u16() == 404 {
            return Ok(Some(serde_json::Map::new()));
        }
        if !resp.status().is_success() {
            return Err(format!("TabPaladin answered {} for the layouts", resp.status()));
        }
        let body: Value = resp.json().await.map_err(|e| format!("Invalid layouts JSON: {e}"))?;
        Ok(body
            .get("value")
            .and_then(|v| v.get("workflows"))
            .and_then(|w| w.as_object())
            .cloned()
            .or_else(|| Some(serde_json::Map::new())))
    }

    /// The saved layout of a workflow, from the last sync.
    pub fn layout_for(&self, workflow_id: &str) -> Option<Value> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).layouts.get(workflow_id).cloned()
    }

    /// Store (or with None remove) the layout of one workflow. Layouts of
    /// workflows that no longer exist are dropped on the way.
    pub async fn save_layout(&self, server_url: &str, token: &str, workflow_id: &str, layout: Option<Value>) -> Result<(), String> {
        let mut map = self.fetch_layouts(server_url, token).await?.unwrap_or_default();
        let known: Vec<String> = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.workflows.iter().map(|w| w.id.clone()).collect()
        };
        map.retain(|id, _| id == workflow_id || known.contains(id));
        let had = map.contains_key(workflow_id);
        match layout {
            Some(l) => {
                map.insert(workflow_id.to_string(), l);
            }
            None => {
                map.remove(workflow_id);
                if !had {
                    self.inner.lock().unwrap_or_else(|e| e.into_inner()).layouts = map;
                    return Ok(());
                }
            }
        }
        let base = server_url.trim_end_matches('/');
        let resp = self
            .client
            .put(format!("{base}/api/prefs/{}", Self::LAYOUTS_KEY))
            .bearer_auth(token)
            .json(&json!({ "value": { "v": 1, "workflows": map } }))
            .send()
            .await
            .map_err(|e| format!("Failed to reach TabPaladin: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let msg = resp
                .json::<Value>()
                .await
                .ok()
                .and_then(|b| b.get("error").and_then(|v| v.as_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| format!("TabPaladin answered {status}"));
            return Err(msg);
        }
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).layouts = map;
        Ok(())
    }

    pub async fn save_new_workflow(
        &self,
        server_url: &str,
        token: &str,
        title: String,
        tabs: Vec<TpWorkflowTab>,
    ) -> Result<(String, String), String> {
        // Ensure we know workflows_root_id
        let mut snap = self.snapshot(server_url, token);
        if snap.workflows_root_id.is_none() {
            snap = self.sync(server_url, token).await?;
        }
        let root_id = snap
            .workflows_root_id
            .ok_or_else(|| "No 'TabPaladin Workflows' folder exists in your tree yet. Open TabPaladin once to initialize it.".to_string())?;

        let wf_id = random_tp_id();
        let created_at = chrono::Utc::now().to_rfc3339();
        let base = server_url.trim_end_matches('/');

        let payload = json!({
            "rootId": root_id,
            "workflow": {
                "id": wf_id,
                "title": title,
                "createdAt": created_at,
                "tabs": tabs.iter().map(|t| json!({
                    "id": t.id,
                    "title": t.title,
                    "url": t.url
                })).collect::<Vec<_>>()
            },
            "expectUserId": snap.user_id,
            "expectServerId": snap.server_id,
        });

        let resp = self
            .client
            .post(format!("{base}/api/workflows"))
            .bearer_auth(token)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("Failed to save workflow: {e}"))?;

        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let msg = body
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Saving workflow failed");
            return Err(msg.to_string());
        }

        let _ = self.sync(server_url, token).await;
        Ok((wf_id, root_id))
    }

    pub async fn update_workflow(
        &self,
        server_url: &str,
        token: &str,
        workflow_id: &str,
        tabs: Vec<TpWorkflowTab>,
    ) -> Result<TabPaladinSnapshot, String> {
        // Always pull latest before updating to avoid stale baseVersion conflicts
        let _ = self.sync(server_url, token).await?;

        let (mut roots, base_version, base_user_id, base_server_id) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                guard.roots.clone(),
                guard.version.ok_or_else(|| "Missing tree version".to_string())?,
                guard.user_id,
                guard.server_id.clone(),
            )
        };

        let new_children: Vec<Value> = tabs
            .into_iter()
            .map(|t| {
                json!({
                    "id": t.id,
                    "kind": "bookmark",
                    "title": t.title,
                    "url": t.url
                })
            })
            .collect();

        if !replace_workflow_children_mut(&mut roots, workflow_id, new_children) {
            return Err("This workflow folder was deleted or moved on TabPaladin.".to_string());
        }

        let base = server_url.trim_end_matches('/');
        let resp = self
            .client
            .put(format!("{base}/api/tree"))
            .bearer_auth(token)
            .json(&json!({
                "roots": roots,
                "baseVersion": base_version,
                "baseUserId": base_user_id,
                "baseServerId": base_server_id,
                "deviceId": "vesper"
            }))
            .send()
            .await
            .map_err(|e| format!("Failed to update workflow: {e}"))?;

        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let msg = body
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Failed to update workflow");
            return Err(msg.to_string());
        }

        self.sync(server_url, token).await
    }

    pub async fn append_workflow_tab(
        &self,
        server_url: &str,
        token: &str,
        workflow_id: &str,
        tab: TpWorkflowTab,
    ) -> Result<TabPaladinSnapshot, String> {
        let _ = self.sync(server_url, token).await?;

        let (mut roots, base_version, base_user_id, base_server_id) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                guard.roots.clone(),
                guard.version.ok_or_else(|| "Missing tree version".to_string())?,
                guard.user_id,
                guard.server_id.clone(),
            )
        };

        fn append_or_update_in_workflow(
            nodes: &mut [Value],
            workflow_id: &str,
            tab: &TpWorkflowTab,
        ) -> bool {
            for node in nodes {
                let kind = node.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                let id = node.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if kind == "folder" && id == workflow_id {
                    if let Some(obj) = node.as_object_mut() {
                        let arr = obj
                            .entry("children")
                            .or_insert_with(|| Value::Array(Vec::new()));
                        if let Some(children) = arr.as_array_mut() {
                            if let Some(existing) = children.iter_mut().find(|c| {
                                c.get("kind").and_then(|v| v.as_str()) == Some("bookmark")
                                    && c.get("id").and_then(|v| v.as_str()) == Some(tab.id.as_str())
                            }) {
                                if let Some(cobj) = existing.as_object_mut() {
                                    cobj.insert("title".into(), Value::String(tab.title.clone()));
                                    cobj.insert("url".into(), Value::String(tab.url.clone()));
                                }
                            } else {
                                children.push(json!({
                                    "id": tab.id,
                                    "kind": "bookmark",
                                    "title": tab.title,
                                    "url": tab.url
                                }));
                            }
                            return true;
                        }
                    }
                }
                if let Some(children) = node.get_mut("children").and_then(|c| c.as_array_mut()) {
                    if append_or_update_in_workflow(children, workflow_id, tab) {
                        return true;
                    }
                }
            }
            false
        }

        if !append_or_update_in_workflow(&mut roots, workflow_id, &tab) {
            return Err("This workflow folder was deleted or moved on TabPaladin.".to_string());
        }

        let base = server_url.trim_end_matches('/');
        let resp = self
            .client
            .put(format!("{base}/api/tree"))
            .bearer_auth(token)
            .json(&json!({
                "roots": roots,
                "baseVersion": base_version,
                "baseUserId": base_user_id,
                "baseServerId": base_server_id,
                "deviceId": "vesper"
            }))
            .send()
            .await
            .map_err(|e| format!("Failed to add tab to workflow: {e}"))?;

        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let msg = body
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Failed to update workflow");
            return Err(msg.to_string());
        }

        self.sync(server_url, token).await
    }

    pub async fn remove_bookmark_items(
        &self,
        server_url: &str,
        token: &str,
        items: Vec<(String, String)>, // (id, url)
    ) -> Result<(), String> {
        if items.is_empty() || token.trim().is_empty() {
            return Ok(());
        }
        let base = server_url.trim_end_matches('/');
        let payload = json!({
            "items": items.into_iter().map(|(id, url)| json!({ "id": id, "url": url })).collect::<Vec<_>>()
        });
        let resp = self
            .client
            .post(format!("{base}/api/items/remove-bookmarks"))
            .bearer_auth(token)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("Failed to remove bookmark from workflow: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("TabPaladin returned {}", resp.status()));
        }
        let _ = self.sync(server_url, token).await;
        Ok(())
    }

    pub async fn save_single_bookmark(
        &self,
        server_url: &str,
        token: &str,
        title: String,
        url: String,
    ) -> Result<TabPaladinSnapshot, String> {
        let _ = self.sync(server_url, token).await?;
        let (mut roots, base_version, base_user_id, base_server_id) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                guard.roots.clone(),
                guard.version.ok_or_else(|| "Missing tree version".to_string())?,
                guard.user_id,
                guard.server_id.clone(),
            )
        };
        let target_folder_id = find_bookmarks_root_id(&roots)
            .ok_or_else(|| "No Bookmarks folder found in TabPaladin tree".to_string())?;
        let new_node = json!({
            "id": random_tp_id(),
            "kind": "bookmark",
            "title": if title.trim().is_empty() { url.clone() } else { title },
            "url": url
        });

        fn append_to_folder(nodes: &mut [Value], folder_id: &str, node: Value) -> bool {
            for n in nodes {
                if n.get("kind").and_then(|v| v.as_str()) == Some("folder")
                    && n.get("id").and_then(|v| v.as_str()) == Some(folder_id)
                {
                    if let Some(obj) = n.as_object_mut() {
                        let arr = obj
                            .entry("children")
                            .or_insert_with(|| Value::Array(Vec::new()));
                        if let Some(children) = arr.as_array_mut() {
                            children.insert(0, node);
                            return true;
                        }
                    }
                }
                if let Some(children) = n.get_mut("children").and_then(|c| c.as_array_mut()) {
                    if append_to_folder(children, folder_id, node.clone()) {
                        return true;
                    }
                }
            }
            false
        }

        if !append_to_folder(&mut roots, &target_folder_id, new_node) {
            return Err("Could not locate Bookmarks folder".to_string());
        }

        let base = server_url.trim_end_matches('/');
        let resp = self
            .client
            .put(format!("{base}/api/tree"))
            .bearer_auth(token)
            .json(&json!({
                "roots": roots,
                "baseVersion": base_version,
                "baseUserId": base_user_id,
                "baseServerId": base_server_id,
                "deviceId": "vesper"
            }))
            .send()
            .await
            .map_err(|e| format!("Failed to save bookmark: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("TabPaladin returned {}", resp.status()));
        }
        self.sync(server_url, token).await
    }
}
