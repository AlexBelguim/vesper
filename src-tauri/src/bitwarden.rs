use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use aes::Aes256;
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD}, Engine as _};
use data_encoding::BASE32_NOPAD;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

type Aes256CbcDec = cbc::Decryptor<Aes256>;
type HmacSha256 = Hmac<Sha256>;
type HmacSha1 = Hmac<Sha1>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BitwardenCipherSummary {
    pub id: String,
    pub name: String,
    pub username: String,
    pub uris: Vec<String>,
    pub has_totp: bool,
    pub folder_id: Option<String>,
}

#[derive(Debug, Clone)]
struct DecryptedCipher {
    pub summary: BitwardenCipherSummary,
    pub password: String,
    pub totp_secret: Option<String>,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BitwardenStatus {
    pub logged_in: bool,
    pub unlocked: bool,
    pub server_url: String,
    pub email: String,
    pub cipher_count: usize,
    pub two_factor_required: bool,
    pub two_factor_providers: Vec<String>,
    pub last_synced: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TotpCode {
    pub code: String,
    pub seconds_remaining: u64,
    pub period: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedVault {
    pub server_url: String,
    pub email: String,
    pub device_id: String,
    pub kdf: u32,
    pub kdf_iterations: u32,
    pub kdf_memory: Option<u32>,
    pub kdf_parallelism: Option<u32>,
    pub encrypted_user_key: String,
    pub refresh_token: Option<String>,
    pub access_token: Option<String>,
    pub sync_json: Value,
    pub last_synced: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct PreloginResp {
    #[serde(alias = "Kdf", default)]
    kdf: u32,
    #[serde(alias = "KdfIterations", default = "default_iters")]
    kdf_iterations: u32,
    #[serde(alias = "KdfMemory", default)]
    kdf_memory: Option<u32>,
    #[serde(alias = "KdfParallelism", default)]
    kdf_parallelism: Option<u32>,
}

fn default_iters() -> u32 {
    600_000
}

struct VaultInner {
    persisted: Option<PersistedVault>,
    sym_enc_key: Option<[u8; 32]>,
    sym_mac_key: Option<[u8; 32]>,
    ciphers: Vec<DecryptedCipher>,
    two_factor_required: bool,
    two_factor_providers: Vec<String>,
    last_activity_ms: i64,
}

pub struct BitwardenService {
    inner: Mutex<VaultInner>,
    vault_path: PathBuf,
    device_id: String,
    client: reqwest::Client,
}

fn load_or_create_device_id(app_data_dir: &Path, persisted: Option<&PersistedVault>) -> String {
    let device_id_path = app_data_dir.join("bitwarden-device-id");
    if let Some(p) = persisted {
        let existing = p.device_id.trim();
        if !existing.is_empty() {
            let _ = fs::write(&device_id_path, existing);
            return existing.to_string();
        }
    }
    if let Ok(saved) = fs::read_to_string(&device_id_path) {
        let trimmed = saved.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let created = uuid::Uuid::new_v4().to_string();
    let _ = fs::create_dir_all(app_data_dir);
    let _ = fs::write(&device_id_path, &created);
    created
}

impl BitwardenService {
    pub fn new(app_data_dir: &Path) -> Self {
        let vault_path = app_data_dir.join("bitwarden-vault.json");
        let persisted = fs::read_to_string(&vault_path)
            .ok()
            .and_then(|s| serde_json::from_str::<PersistedVault>(&s).ok());
        let device_id = load_or_create_device_id(app_data_dir, persisted.as_ref());

        let mut default_headers = reqwest::header::HeaderMap::new();
        default_headers.insert(
            "Bitwarden-Client-Name",
            reqwest::header::HeaderValue::from_static("desktop"),
        );
        default_headers.insert(
            "Bitwarden-Client-Version",
            reqwest::header::HeaderValue::from_static("2026.2.0"),
        );
        default_headers.insert(
            "Device-Type",
            reqwest::header::HeaderValue::from_static("6"),
        );
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .default_headers(default_headers)
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) HomeBrowser/0.1 Bitwarden/2026.2.0")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            inner: Mutex::new(VaultInner {
                persisted,
                sym_enc_key: None,
                sym_mac_key: None,
                ciphers: Vec::new(),
                two_factor_required: false,
                two_factor_providers: Vec::new(),
                last_activity_ms: chrono::Utc::now().timestamp_millis(),
            }),
            vault_path,
            device_id,
            client,
        }
    }

    pub fn status(&self, default_server: &str, default_email: &str) -> BitwardenStatus {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (logged_in, server_url, email, last_synced) = match &guard.persisted {
            Some(p) => (
                true,
                p.server_url.clone(),
                p.email.clone(),
                p.last_synced.clone(),
            ),
            None => (
                false,
                default_server.to_string(),
                default_email.to_string(),
                None,
            ),
        };
        BitwardenStatus {
            logged_in,
            unlocked: guard.sym_enc_key.is_some(),
            server_url,
            email,
            cipher_count: guard.ciphers.len(),
            two_factor_required: guard.two_factor_required,
            two_factor_providers: guard.two_factor_providers.clone(),
            last_synced,
        }
    }

    pub fn lock(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut k) = guard.sym_enc_key.take() {
            k.fill(0);
        }
        if let Some(mut k) = guard.sym_mac_key.take() {
            k.fill(0);
        }
        for c in &mut guard.ciphers {
            c.password.clear();
            c.notes.clear();
            c.totp_secret = None;
        }
        guard.ciphers.clear();
    }

    pub fn logout(&self) {
        self.lock();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.persisted = None;
        guard.two_factor_required = false;
        guard.two_factor_providers.clear();
        let _ = fs::remove_file(&self.vault_path);
    }

    pub fn check_auto_lock(&self, minutes: u32) -> bool {
        if minutes == 0 {
            return false;
        }
        let should_lock = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.sym_enc_key.is_none() {
                return false;
            }
            let elapsed = chrono::Utc::now().timestamp_millis() - guard.last_activity_ms;
            elapsed > (minutes as i64) * 60_000
        };
        if should_lock {
            self.lock();
        }
        should_lock
    }

    pub async fn login(
        &self,
        server_url: String,
        email: String,
        master_password: String,
        two_factor_provider: Option<String>,
        two_factor_token: Option<String>,
    ) -> Result<BitwardenStatus, String> {
        let base = normalize_bw_server(&server_url);
        let clean_email = email.trim().to_ascii_lowercase();
        if clean_email.is_empty() || master_password.is_empty() {
            return Err("Email and Master Password are required.".to_string());
        }

        let prelogin = self.fetch_prelogin(&base, &clean_email).await?;
        let master_key = derive_master_key(
            &master_password,
            &clean_email,
            prelogin.kdf,
            prelogin.kdf_iterations,
            prelogin.kdf_memory,
            prelogin.kdf_parallelism,
        )?;
        let password_hash = make_master_password_hash(&master_key, &master_password);

        let device_id = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .persisted
                .as_ref()
                .map(|p| p.device_id.clone())
                .filter(|id| !id.trim().is_empty())
                .unwrap_or_else(|| self.device_id.clone())
        };

        let mut form = vec![
            ("grant_type", "password".to_string()),
            ("username", clean_email.clone()),
            ("password", password_hash),
            ("scope", "api offline_access".to_string()),
            ("client_id", "desktop".to_string()),
            ("deviceType", "6".to_string()),
            ("deviceIdentifier", device_id.clone()),
            ("deviceName", "HomeBrowser".to_string()),
        ];

        let submitted_code = two_factor_token
            .as_ref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if let Some(ref code) = submitted_code {
            let provider = two_factor_provider.unwrap_or_else(|| "0".to_string());
            if provider == "new_device" {
                form.push(("newDeviceOtp", code.clone()));
            } else {
                form.push(("twoFactorToken", code.clone()));
                form.push(("twoFactorProvider", provider));
                form.push(("twoFactorRemember", "1".to_string()));
            }
        }

        let auth_email_hdr = URL_SAFE_NO_PAD.encode(clean_email.as_bytes());
        let token_url = format!("{base}/identity/connect/token");
        let resp = self
            .client
            .post(&token_url)
            .header("Auth-Email", auth_email_hdr)
            .form(&form)
            .send()
            .await
            .map_err(|e| format!("Bitwarden connection error: {e}"))?;

        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("Invalid Bitwarden token response: {e}"))?;

        if !status.is_success() {
            let err_desc = body
                .get("error_description")
                .or_else(|| body.get("ErrorModel").and_then(|m| m.get("Message")))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if err_desc.to_ascii_lowercase().contains("new device") {
                if submitted_code.is_some() {
                    return Err(format!(
                        "{err_desc} (check the latest email code and your master password)"
                    ));
                }
                let p_list = vec!["new_device".to_string()];
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.two_factor_required = true;
                guard.two_factor_providers = p_list.clone();
                return Ok(BitwardenStatus {
                    logged_in: false,
                    unlocked: false,
                    server_url: base,
                    email: clean_email,
                    cipher_count: 0,
                    two_factor_required: true,
                    two_factor_providers: p_list,
                    last_synced: None,
                });
            }
            if submitted_code.is_none() {
                if let Some(providers) = body.get("TwoFactorProviders").and_then(|v| v.as_array()) {
                    let p_list: Vec<String> = providers
                        .iter()
                        .filter_map(|v| {
                            v.as_i64()
                                .map(|n| n.to_string())
                                .or_else(|| v.as_str().map(|s| s.to_string()))
                        })
                        .collect();
                    let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    guard.two_factor_required = true;
                    guard.two_factor_providers = p_list.clone();
                    return Ok(BitwardenStatus {
                        logged_in: false,
                        unlocked: false,
                        server_url: base,
                        email: clean_email,
                        cipher_count: 0,
                        two_factor_required: true,
                        two_factor_providers: p_list,
                        last_synced: None,
                    });
                }
                if let Some(obj) = body.get("TwoFactorProviders2").and_then(|v| v.as_object()) {
                    let p_list: Vec<String> = obj.keys().cloned().collect();
                    if !p_list.is_empty() {
                        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.two_factor_required = true;
                        guard.two_factor_providers = p_list.clone();
                        return Ok(BitwardenStatus {
                            logged_in: false,
                            unlocked: false,
                            server_url: base,
                            email: clean_email,
                            cipher_count: 0,
                            two_factor_required: true,
                            two_factor_providers: p_list,
                            last_synced: None,
                        });
                    }
                }
            }
            let err_msg = if !err_desc.is_empty() {
                err_desc
            } else {
                "Invalid email, master password, or 2FA code."
            };
            return Err(err_msg.to_string());
        }

        let access_token = body
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Bitwarden did not return an access_token".to_string())?
            .to_string();
        let refresh_token = body
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let encrypted_key = body
            .get("Key")
            .or_else(|| body.get("key"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let sync_json = self.fetch_sync(&base, &access_token).await?;
        let profile_key = sync_json
            .get("profile")
            .or_else(|| sync_json.get("Profile"))
            .and_then(|p| p.get("key").or_else(|| p.get("Key")))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let user_key_cs = encrypted_key
            .or(profile_key)
            .ok_or_else(|| "Encrypted vault symmetric key missing from Bitwarden response.".to_string())?;

        let (sym_enc, sym_mac) = unlock_symmetric_key(&master_key, &user_key_cs)?;
        let ciphers = decrypt_sync_ciphers(&sync_json, &sym_enc, &sym_mac);
        let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();

        let persisted = PersistedVault {
            server_url: base.clone(),
            email: clean_email.clone(),
            device_id,
            kdf: prelogin.kdf,
            kdf_iterations: prelogin.kdf_iterations,
            kdf_memory: prelogin.kdf_memory,
            kdf_parallelism: prelogin.kdf_parallelism,
            encrypted_user_key: user_key_cs,
            refresh_token,
            access_token: Some(access_token),
            sync_json,
            last_synced: Some(stamp),
        };
        self.save_persisted(&persisted)?;

        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.persisted = Some(persisted);
            guard.sym_enc_key = Some(sym_enc);
            guard.sym_mac_key = Some(sym_mac);
            guard.ciphers = ciphers;
            guard.two_factor_required = false;
            guard.two_factor_providers.clear();
            guard.last_activity_ms = chrono::Utc::now().timestamp_millis();
        }

        Ok(self.status(&base, &clean_email))
    }

    pub fn unlock(&self, master_password: &str) -> Result<BitwardenStatus, String> {
        let persisted = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .persisted
                .clone()
                .ok_or_else(|| "Not logged into Bitwarden yet.".to_string())?
        };
        let master_key = derive_master_key(
            master_password,
            &persisted.email,
            persisted.kdf,
            persisted.kdf_iterations,
            persisted.kdf_memory,
            persisted.kdf_parallelism,
        )?;
        let (sym_enc, sym_mac) =
            unlock_symmetric_key(&master_key, &persisted.encrypted_user_key)?;
        let ciphers = decrypt_sync_ciphers(&persisted.sync_json, &sym_enc, &sym_mac);

        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.sym_enc_key = Some(sym_enc);
            guard.sym_mac_key = Some(sym_mac);
            guard.ciphers = ciphers;
            guard.last_activity_ms = chrono::Utc::now().timestamp_millis();
        }
        Ok(self.status(&persisted.server_url, &persisted.email))
    }

    pub async fn sync(&self) -> Result<BitwardenStatus, String> {
        let (mut persisted, enc, mac) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let p = guard
                .persisted
                .clone()
                .ok_or_else(|| "Sign into Bitwarden first.".to_string())?;
            let enc = guard
                .sym_enc_key
                .ok_or_else(|| "Unlock vault first.".to_string())?;
            let mac = guard
                .sym_mac_key
                .ok_or_else(|| "Unlock vault first.".to_string())?;
            (p, enc, mac)
        };

        let mut token = persisted.access_token.clone().unwrap_or_default();
        let sync_res = if !token.is_empty() {
            self.fetch_sync(&persisted.server_url, &token).await
        } else {
            Err("No access token".to_string())
        };

        let sync_json = match sync_res {
            Ok(v) => v,
            Err(_) => {
                let refresh = persisted
                    .refresh_token
                    .clone()
                    .ok_or_else(|| "Session expired. Please sign into Bitwarden again.".to_string())?;
                let (new_access, new_refresh) =
                    self.refresh_access_token(&persisted.server_url, &refresh).await?;
                token = new_access.clone();
                persisted.access_token = Some(new_access);
                if new_refresh.is_some() {
                    persisted.refresh_token = new_refresh;
                }
                self.fetch_sync(&persisted.server_url, &token).await?
            }
        };

        let ciphers = decrypt_sync_ciphers(&sync_json, &enc, &mac);
        let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
        persisted.sync_json = sync_json;
        persisted.last_synced = Some(stamp);
        self.save_persisted(&persisted)?;

        let server = persisted.server_url.clone();
        let email = persisted.email.clone();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.persisted = Some(persisted);
            guard.ciphers = ciphers;
            guard.last_activity_ms = chrono::Utc::now().timestamp_millis();
        }
        Ok(self.status(&server, &email))
    }

    pub fn list_matches(&self, page_url: &str) -> Vec<BitwardenCipherSummary> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.last_activity_ms = chrono::Utc::now().timestamp_millis();
        let target_host = extract_host(page_url);
        let target_base = base_domain(&target_host);

        let mut out: Vec<(u8, &DecryptedCipher)> = guard
            .ciphers
            .iter()
            .filter_map(|c| {
                let score = match_score(&c.summary.uris, &target_host, &target_base);
                if score > 0 {
                    Some((score, c))
                } else {
                    None
                }
            })
            .collect();
        out.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.summary.name.cmp(&b.1.summary.name))
        });
        out.into_iter().map(|(_, c)| c.summary.clone()).collect()
    }

    pub fn search(&self, query: &str) -> Vec<BitwardenCipherSummary> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.last_activity_ms = chrono::Utc::now().timestamp_millis();
        let q = query.trim().to_ascii_lowercase();
        guard
            .ciphers
            .iter()
            .filter(|c| {
                if q.is_empty() {
                    return true;
                }
                c.summary.name.to_ascii_lowercase().contains(&q)
                    || c.summary.username.to_ascii_lowercase().contains(&q)
                    || c.summary
                        .uris
                        .iter()
                        .any(|u| u.to_ascii_lowercase().contains(&q))
            })
            .take(80)
            .map(|c| c.summary.clone())
            .collect()
    }

    pub fn get_credentials(&self, cipher_id: &str) -> Result<(String, String), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.last_activity_ms = chrono::Utc::now().timestamp_millis();
        let item = guard
            .ciphers
            .iter()
            .find(|c| c.summary.id == cipher_id)
            .ok_or_else(|| "Vault item not found (vault may be locked).".to_string())?;
        Ok((item.summary.username.clone(), item.password.clone()))
    }

    pub fn get_totp(&self, cipher_id: &str) -> Result<TotpCode, String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.last_activity_ms = chrono::Utc::now().timestamp_millis();
        let item = guard
            .ciphers
            .iter()
            .find(|c| c.summary.id == cipher_id)
            .ok_or_else(|| "Vault item not found".to_string())?;
        let raw = item
            .totp_secret
            .as_deref()
            .ok_or_else(|| "No TOTP secret on this entry".to_string())?;
        compute_totp_now(raw)
    }

    async fn fetch_prelogin(&self, base: &str, email: &str) -> Result<PreloginResp, String> {
        let url1 = format!("{base}/identity/accounts/prelogin");
        let resp = self
            .client
            .post(&url1)
            .json(&json!({ "email": email }))
            .send()
            .await
            .map_err(|e| format!("Prelogin failed: {e}"))?;
        if resp.status().is_success() {
            return resp
                .json::<PreloginResp>()
                .await
                .map_err(|e| format!("Invalid prelogin JSON: {e}"));
        }
        let url2 = format!("{base}/api/accounts/prelogin");
        let resp2 = self
            .client
            .post(&url2)
            .json(&json!({ "email": email }))
            .send()
            .await
            .map_err(|e| format!("Prelogin failed: {e}"))?;
        if !resp2.status().is_success() {
            return Err(format!("Prelogin failed with status {}", resp2.status()));
        }
        resp2
            .json::<PreloginResp>()
            .await
            .map_err(|e| format!("Invalid prelogin JSON: {e}"))
    }

    async fn refresh_access_token(
        &self,
        base: &str,
        refresh_token: &str,
    ) -> Result<(String, Option<String>), String> {
        let url = format!("{base}/identity/connect/token");
        let resp = self
            .client
            .post(&url)
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", "desktop"),
                ("refresh_token", refresh_token),
            ])
            .send()
            .await
            .map_err(|e| format!("Token refresh failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Token refresh returned {}", resp.status()));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("Invalid refresh JSON: {e}"))?;
        let access = body
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "No access_token in refresh response".to_string())?
            .to_string();
        let next_refresh = body
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        Ok((access, next_refresh))
    }

    async fn fetch_sync(&self, base: &str, access_token: &str) -> Result<Value, String> {
        let url = format!("{base}/api/sync?excludeDomains=true");
        let resp = self
            .client
            .get(&url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| format!("Sync request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Sync returned HTTP {}", resp.status()));
        }
        resp.json::<Value>()
            .await
            .map_err(|e| format!("Invalid sync JSON: {e}"))
    }

    fn save_persisted(&self, persisted: &PersistedVault) -> Result<(), String> {
        if let Some(parent) = self.vault_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let json = serde_json::to_string(persisted)
            .map_err(|e| format!("Failed to serialize vault cache: {e}"))?;
        fs::write(&self.vault_path, json).map_err(|e| format!("Failed to write vault cache: {e}"))
    }
}

pub fn normalize_bw_server(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "https://vault.bitwarden.com".to_string();
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    }
}

pub fn derive_master_key(
    password: &str,
    email_lower: &str,
    kdf: u32,
    iterations: u32,
    memory_mb: Option<u32>,
    parallelism: Option<u32>,
) -> Result<[u8; 32], String> {
    let mut out = [0u8; 32];
    let clean_email = email_lower.trim().to_ascii_lowercase();
    if kdf == 1 {
        let mut salt = Sha256::new();
        salt.update(clean_email.as_bytes());
        let salt_bytes = salt.finalize();
        let mem_kib = memory_mb.unwrap_or(64).saturating_mul(1024);
        let par = parallelism.unwrap_or(4).max(1);
        let iters = iterations.max(1);
        let params = Params::new(mem_kib, iters, par, Some(32))
            .map_err(|e| format!("Invalid Argon2 parameters: {e}"))?;
        let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        argon
            .hash_password_into(password.as_bytes(), &salt_bytes, &mut out)
            .map_err(|e| format!("Argon2 derivation failed: {e}"))?;
    } else {
        let iters = iterations.max(1);
        pbkdf2_hmac::<Sha256>(password.as_bytes(), clean_email.as_bytes(), iters, &mut out);
    }
    Ok(out)
}

pub fn make_master_password_hash(master_key: &[u8; 32], password: &str) -> String {
    let mut hash = [0u8; 32];
    pbkdf2_hmac::<Sha256>(master_key, password.as_bytes(), 1, &mut hash);
    B64.encode(hash)
}

pub fn stretch_key(key32: &[u8; 32]) -> Result<([u8; 32], [u8; 32]), String> {
    let hk = Hkdf::<Sha256>::from_prk(key32).map_err(|_| "Invalid HKDF PRK".to_string())?;
    let mut enc = [0u8; 32];
    let mut mac = [0u8; 32];
    hk.expand(b"enc", &mut enc)
        .map_err(|_| "HKDF enc failed".to_string())?;
    hk.expand(b"mac", &mut mac)
        .map_err(|_| "HKDF mac failed".to_string())?;
    Ok((enc, mac))
}

pub fn unlock_symmetric_key(
    master_key: &[u8; 32],
    encrypted_user_key: &str,
) -> Result<([u8; 32], [u8; 32]), String> {
    let (s_enc, s_mac) = stretch_key(master_key)?;
    let raw = decrypt_cipher_bytes(encrypted_user_key, &s_enc, Some(&s_mac))?;
    if raw.len() == 64 {
        let mut enc = [0u8; 32];
        let mut mac = [0u8; 32];
        enc.copy_from_slice(&raw[..32]);
        mac.copy_from_slice(&raw[32..64]);
        Ok((enc, mac))
    } else if raw.len() == 32 {
        let mut key = [0u8; 32];
        key.copy_from_slice(&raw);
        stretch_key(&key)
    } else {
        Err(format!("Unexpected symmetric key length: {}", raw.len()))
    }
}

pub fn decrypt_cipher_string(
    cs: &str,
    enc_key: &[u8; 32],
    mac_key: Option<&[u8; 32]>,
) -> Result<String, String> {
    let bytes = decrypt_cipher_bytes(cs, enc_key, mac_key)?;
    String::from_utf8(bytes).map_err(|e| format!("Invalid UTF-8 in decrypted secret: {e}"))
}

pub fn decrypt_cipher_bytes(
    cs: &str,
    enc_key: &[u8; 32],
    mac_key: Option<&[u8; 32]>,
) -> Result<Vec<u8>, String> {
    let (ctype_str, rest) = cs
        .split_once('.')
        .ok_or_else(|| "Malformed Bitwarden CipherString".to_string())?;
    let ctype: u8 = ctype_str
        .parse()
        .map_err(|_| "Invalid Bitwarden CipherString type".to_string())?;
    let parts: Vec<&str> = rest.split('|').collect();
    if parts.len() < 2 {
        return Err("CipherString missing IV/ciphertext".to_string());
    }
    let iv = B64
        .decode(parts[0])
        .map_err(|_| "Invalid base64 IV".to_string())?;
    let mut ct = B64
        .decode(parts[1])
        .map_err(|_| "Invalid base64 ciphertext".to_string())?;

    if ctype == 2 {
        if parts.len() < 3 {
            return Err("Type 2 CipherString missing MAC".to_string());
        }
        let mac_bytes = B64
            .decode(parts[2])
            .map_err(|_| "Invalid base64 MAC".to_string())?;
        let mk = mac_key.ok_or_else(|| "MAC key required for Type 2 CipherString".to_string())?;
        let mut verifier =
            <HmacSha256 as Mac>::new_from_slice(mk).map_err(|_| "HMAC init failed".to_string())?;
        verifier.update(&iv);
        verifier.update(&ct);
        verifier
            .verify_slice(&mac_bytes)
            .map_err(|_| "MAC verification failed (wrong password or corrupted data)".to_string())?;
    } else if ctype != 0 {
        return Err(format!("Unsupported CipherString type {ctype}"));
    }

    if iv.len() != 16 {
        return Err("Invalid AES-CBC IV length".to_string());
    }
    let dec = Aes256CbcDec::new_from_slices(enc_key, &iv)
        .map_err(|_| "AES-256-CBC key/IV init failed".to_string())?;
    let pt = dec
        .decrypt_padded_mut::<Pkcs7>(&mut ct)
        .map_err(|_| "AES decryption padding failed".to_string())?;
    Ok(pt.to_vec())
}

fn decrypt_opt_str(val: Option<&Value>, enc: &[u8; 32], mac: &[u8; 32]) -> String {
    let Some(s) = val.and_then(|v| v.as_str()) else {
        return String::new();
    };
    if s.is_empty() {
        return String::new();
    }
    decrypt_cipher_string(s, enc, Some(mac)).unwrap_or_default()
}

fn get_field<'a>(obj: &'a Value, lower: &str, pascal: &str) -> Option<&'a Value> {
    obj.get(lower).or_else(|| obj.get(pascal))
}

fn decrypt_sync_ciphers(sync: &Value, enc: &[u8; 32], mac: &[u8; 32]) -> Vec<DecryptedCipher> {
    let Some(list) = get_field(sync, "ciphers", "Ciphers").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in list {
        let deleted = get_field(item, "deletedDate", "DeletedDate")
            .map(|v| !v.is_null())
            .unwrap_or(false);
        if deleted {
            continue;
        }
        let ctype = get_field(item, "type", "Type")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        if ctype != 1 {
            // Only Login entries (type 1)
            continue;
        }
        let Some(id) = get_field(item, "id", "Id").and_then(|v| v.as_str()) else {
            continue;
        };
        let name = decrypt_opt_str(get_field(item, "name", "Name"), enc, mac);
        let notes = decrypt_opt_str(get_field(item, "notes", "Notes"), enc, mac);
        let folder_id = get_field(item, "folderId", "FolderId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let login = get_field(item, "login", "Login");
        let username = login
            .map(|l| decrypt_opt_str(get_field(l, "username", "Username"), enc, mac))
            .unwrap_or_default();
        let password = login
            .map(|l| decrypt_opt_str(get_field(l, "password", "Password"), enc, mac))
            .unwrap_or_default();
        let totp_raw = login
            .map(|l| decrypt_opt_str(get_field(l, "totp", "Totp"), enc, mac))
            .unwrap_or_default();
        let totp_secret = if totp_raw.is_empty() {
            None
        } else {
            Some(totp_raw)
        };

        let mut uris = Vec::new();
        if let Some(uri_list) = login
            .and_then(|l| get_field(l, "uris", "Uris"))
            .and_then(|v| v.as_array())
        {
            for u in uri_list {
                let dec_uri = decrypt_opt_str(get_field(u, "uri", "Uri"), enc, mac);
                if !dec_uri.is_empty() {
                    uris.push(dec_uri);
                }
            }
        }

        out.push(DecryptedCipher {
            summary: BitwardenCipherSummary {
                id: id.to_string(),
                name: if name.is_empty() {
                    uris.first().cloned().unwrap_or_else(|| "Login".to_string())
                } else {
                    name
                },
                username,
                uris,
                has_totp: totp_secret.is_some(),
                folder_id,
            },
            password,
            totp_secret,
            notes,
        });
    }
    out
}

pub fn compute_totp_at(raw: &str, unix_secs: u64) -> Result<TotpCode, String> {
    let mut secret_str = raw.trim().to_string();
    let mut period: u64 = 30;
    let mut digits: u32 = 6;

    if secret_str.starts_with("otpauth://") {
        let u = url::Url::parse(&secret_str).map_err(|_| "Invalid otpauth URI".to_string())?;
        for (k, v) in u.query_pairs() {
            if k == "secret" {
                secret_str = v.to_string();
            } else if k == "period" {
                if let Ok(p) = v.parse::<u64>() {
                    period = p.max(1);
                }
            } else if k == "digits" {
                if let Ok(d) = v.parse::<u32>() {
                    digits = d.clamp(6, 8);
                }
            }
        }
    }

    let cleaned: String = secret_str
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '=')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let key = BASE32_NOPAD
        .decode(cleaned.as_bytes())
        .map_err(|_| "Invalid Base32 TOTP secret".to_string())?;

    let counter = unix_secs / period;
    let msg = counter.to_be_bytes();
    let mut mac = <HmacSha1 as Mac>::new_from_slice(&key).map_err(|_| "TOTP HMAC error".to_string())?;
    mac.update(&msg);
    let digest = mac.finalize().into_bytes();

    let offset = (digest[digest.len() - 1] & 0x0f) as usize;
    let bin_code: u32 = (((digest[offset] & 0x7f) as u32) << 24)
        | ((digest[offset + 1] as u32) << 16)
        | ((digest[offset + 2] as u32) << 8)
        | (digest[offset + 3] as u32);
    let modulo = 10u32.pow(digits);
    let code = format!("{:0width$}", bin_code % modulo, width = digits as usize);
    let seconds_remaining = period - (unix_secs % period);
    Ok(TotpCode {
        code,
        seconds_remaining,
        period,
    })
}

pub fn compute_totp_now(raw: &str) -> Result<TotpCode, String> {
    let now = chrono::Utc::now().timestamp().max(0) as u64;
    compute_totp_at(raw, now)
}

pub fn generate_password(
    length: usize,
    upper: bool,
    lower: bool,
    digits: bool,
    symbols: bool,
) -> String {
    let mut charset = String::new();
    if upper {
        charset.push_str("ABCDEFGHJKLMNPQRSTUVWXYZ");
    }
    if lower {
        charset.push_str("abcdefghijkmnopqrstuvwxyz");
    }
    if digits {
        charset.push_str("23456789");
    }
    if symbols {
        charset.push_str("!@#$%^&*-_=+");
    }
    if charset.is_empty() {
        charset.push_str("ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789");
    }
    let bytes: Vec<char> = charset.chars().collect();
    let len = length.clamp(8, 64);
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| bytes[rng.gen_range(0..bytes.len())])
        .collect()
}

pub fn build_autofill_script(username: &str, password: &str) -> String {
    let user_json = serde_json::to_string(username).unwrap_or_else(|_| "\"\"".into());
    let pass_json = serde_json::to_string(password).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function () {{
  var username = {user_json};
  var password = {pass_json};

  function collectInputs(root, acc) {{
    var nodes = root.querySelectorAll ? root.querySelectorAll('input, *') : [];
    for (var i = 0; i < nodes.length; i++) {{
      var el = nodes[i];
      if (el.tagName === 'INPUT') acc.push(el);
      if (el.shadowRoot) collectInputs(el.shadowRoot, acc);
    }}
    return acc;
  }}

  function isVisible(el) {{
    if (!el || el.disabled || el.readOnly) return false;
    var type = (el.type || 'text').toLowerCase();
    if (type === 'hidden') return false;
    var r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  }}

  function setNativeValue(el, value) {{
    if (!el || value == null) return false;
    try {{ el.focus(); }} catch (_) {{}}
    var setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value');
    if (setter && setter.set) {{
      setter.set.call(el, value);
    }} else {{
      el.value = value;
    }}
    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
    el.dispatchEvent(new Event('blur', {{ bubbles: true }}));
    return true;
  }}

  var all = collectInputs(document, []).filter(isVisible);
  var pwInput = all.find(function (el) {{ return (el.type || '').toLowerCase() === 'password'; }});
  var userInput = null;
  var scope = pwInput && pwInput.form ? Array.from(pwInput.form.querySelectorAll('input')).filter(isVisible) : all;

  userInput = scope.find(function (el) {{
    var t = (el.type || 'text').toLowerCase();
    if (t === 'password' || t === 'checkbox' || t === 'radio' || t === 'submit' || t === 'button') return false;
    var hint = ((el.name || '') + ' ' + (el.id || '') + ' ' + (el.autocomplete || '') + ' ' + (el.placeholder || '')).toLowerCase();
    return t === 'email' || /user|email|login|account|identifier/.test(hint);
  }}) || scope.find(function (el) {{
    var t = (el.type || 'text').toLowerCase();
    return t === 'text' || t === 'email' || t === 'tel';
  }});

  if (userInput && username) setNativeValue(userInput, username);
  if (pwInput && password) setNativeValue(pwInput, password);
}})();"#,
        user_json = user_json,
        pass_json = pass_json
    )
}

fn extract_host(raw: &str) -> String {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn base_domain(host: &str) -> String {
    let parts: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else {
        host.to_string()
    }
}

fn match_score(uris: &[String], target_host: &str, target_base: &str) -> u8 {
    if target_host.is_empty() {
        return 0;
    }
    let mut best = 0u8;
    for uri in uris {
        let u_host = extract_host(uri);
        if u_host.is_empty() {
            continue;
        }
        if u_host == target_host {
            best = best.max(3);
        } else if !target_base.is_empty() && base_domain(&u_host) == target_base {
            best = best.max(2);
        } else if u_host.contains(target_host) || target_host.contains(&u_host) {
            best = best.max(1);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{block_padding::Pkcs7 as EncPkcs7, BlockEncryptMut};
    type Aes256CbcEnc = cbc::Encryptor<Aes256>;

    fn encrypt_type2(pt: &[u8], enc_key: &[u8; 32], mac_key: &[u8; 32]) -> String {
        let iv = [7u8; 16];
        let mut buf = vec![0u8; pt.len() + 16];
        buf[..pt.len()].copy_from_slice(pt);
        let ct = Aes256CbcEnc::new_from_slices(enc_key, &iv)
            .unwrap()
            .encrypt_padded_mut::<EncPkcs7>(&mut buf, pt.len())
            .unwrap()
            .to_vec();
        let mut mac = <HmacSha256 as Mac>::new_from_slice(mac_key).unwrap();
        mac.update(&iv);
        mac.update(&ct);
        let tag = mac.finalize().into_bytes();
        format!("2.{}|{}|{}", B64.encode(iv), B64.encode(ct), B64.encode(tag))
    }

    #[test]
    fn bitwarden_cipherstring_and_key_unlock_round_trip() {
        let master = derive_master_key("correct horse battery", "Alex@Example.com", 0, 10_000, None, None).unwrap();
        let (s_enc, s_mac) = stretch_key(&master).unwrap();

        let mut sym_raw = [0u8; 64];
        sym_raw[..32].fill(0x11);
        sym_raw[32..64].fill(0x22);
        let protected_key = encrypt_type2(&sym_raw, &s_enc, &s_mac);

        let (dec_enc, dec_mac) = unlock_symmetric_key(&master, &protected_key).unwrap();
        assert_eq!(dec_enc, [0x11u8; 32]);
        assert_eq!(dec_mac, [0x22u8; 32]);

        let secret = encrypt_type2(b"super-secret-pw", &dec_enc, &dec_mac);
        let plain = decrypt_cipher_string(&secret, &dec_enc, Some(&dec_mac)).unwrap();
        assert_eq!(plain, "super-secret-pw");
    }

    #[test]
    fn rfc_6238_totp_sha1_vector() {
        // Base32 of ASCII "12345678901234567890" = GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ
        // RFC 6238 (for 6 digits, SHA1, T=59 => 287082)
        let code = compute_totp_at("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", 59).unwrap();
        assert_eq!(code.code, "287082");
        assert_eq!(code.seconds_remaining, 1);
    }

    #[test]
    fn matches_domains_by_specificity() {
        let uris = vec![
            "https://sub.example.org".to_string(),
            "https://other.example.org".to_string(),
        ];
        assert_eq!(match_score(&uris, "sub.example.org", "example.org"), 3);
        assert_eq!(match_score(&uris, "tori.example.org", "example.org"), 2);
        assert_eq!(match_score(&uris, "unrelated.com", "unrelated.com"), 0);
    }
}
