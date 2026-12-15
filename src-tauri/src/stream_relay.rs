use reqwest::StatusCode;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const DEFAULT_BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36 Edg/134.0.0.0";

#[derive(Clone)]
struct RelaySession {
    headers: HashMap<String, String>,
}

pub struct MediaRelay {
    pub base_url: String,
    sessions: Arc<Mutex<HashMap<String, RelaySession>>>,
    client: reqwest::Client,
}

impl MediaRelay {
    pub fn start() -> Arc<Self> {
        let std_listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("Failed to bind loopback media relay");
        let port = std_listener
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(0);
        let _ = std_listener.set_nonblocking(true);

        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            // A live upstream that goes silent must end the request, not hang the player/recorder.
            .read_timeout(std::time::Duration::from_secs(25))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let relay = Arc::new(Self {
            base_url: format!("http://127.0.0.1:{port}"),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            client,
        });

        let relay_srv = Arc::clone(&relay);
        tauri::async_runtime::spawn(async move {
            let Ok(listener) = TcpListener::from_std(std_listener) else {
                return;
            };
            loop {
                match listener.accept().await {
                    Ok((stream, _addr)) => {
                        let r = Arc::clone(&relay_srv);
                        tauri::async_runtime::spawn(async move {
                            let _ = handle_conn(r, stream).await;
                        });
                    }
                    Err(_) => {
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                }
            }
        });

        relay
    }

    pub fn register_session(&self, headers: HashMap<String, String>) -> String {
        let token = uuid::Uuid::new_v4().simple().to_string()[..24].to_string();
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.clone(), RelaySession { headers });
        token
    }

    pub fn unregister_session(&self, token: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token);
    }

    pub fn proxy_url(&self, token: &str, upstream_url: &str) -> String {
        make_proxy_url(&self.base_url, token, upstream_url)
    }
}

fn safe_hint_from_url(upstream_url: &str) -> String {
    let hint = url::Url::parse(upstream_url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|segs| segs.last().map(|s| s.to_string()))
        })
        .unwrap_or_default();
    let cleaned: String = hint
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "stream.bin".to_string()
    } else {
        cleaned
    }
}

pub fn make_proxy_url(relay_base: &str, token: &str, upstream_url: &str) -> String {
    let hint = safe_hint_from_url(upstream_url);
    let encoded: String =
        url::form_urlencoded::byte_serialize(upstream_url.as_bytes()).collect();
    format!("{relay_base}/r/{token}/{hint}?u={encoded}")
}

fn find_header_ci<'a>(headers: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.trim().is_empty())
}

async fn write_simple_error(stream: &mut TcpStream, code: u16, reason: &str, msg: &str) {
    let body = msg.as_bytes();
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
}

async fn handle_conn(relay: Arc<MediaRelay>, mut stream: TcpStream) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        if buf.len() >= 16_384 {
            write_simple_error(&mut stream, 431, "Request Header Fields Too Large", "Headers too large").await;
            return Ok(());
        }
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };

    let head_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head_str.lines();
    let Some(req_line) = lines.next() else {
        write_simple_error(&mut stream, 400, "Bad Request", "Missing request line").await;
        return Ok(());
    };
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method != "GET" && method != "HEAD" {
        write_simple_error(&mut stream, 405, "Method Not Allowed", "Only GET/HEAD supported").await;
        return Ok(());
    }

    let mut range_hdr: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                let val = v.trim();
                if !val.is_empty() {
                    range_hdr = Some(val.to_string());
                }
            }
        }
    }

    let dummy_base = format!("{}{}", relay.base_url, target);
    let Ok(parsed) = url::Url::parse(&dummy_base) else {
        write_simple_error(&mut stream, 400, "Bad Request", "Malformed URL").await;
        return Ok(());
    };
    let mut segs = parsed.path_segments().into_iter().flatten();
    let prefix = segs.next().unwrap_or("");
    let token = segs.next().unwrap_or("").to_string();
    if prefix != "r" || token.is_empty() {
        write_simple_error(&mut stream, 404, "Not Found", "Invalid relay path").await;
        return Ok(());
    }
    let upstream_url = parsed
        .query_pairs()
        .find(|(k, _)| k == "u")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default();
    if !upstream_url.starts_with("http://") && !upstream_url.starts_with("https://") {
        write_simple_error(&mut stream, 400, "Bad Request", "Invalid upstream URL").await;
        return Ok(());
    }

    let session_headers = {
        let guard = relay.sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(&token).map(|s| s.headers.clone())
    };
    let Some(sess_headers) = session_headers else {
        write_simple_error(&mut stream, 404, "Not Found", "Relay session expired").await;
        return Ok(());
    };

    let ua = find_header_ci(&sess_headers, "user-agent").unwrap_or(DEFAULT_BROWSER_UA);
    let mut req = if method == "HEAD" {
        relay.client.head(&upstream_url)
    } else {
        relay.client.get(&upstream_url)
    };
    req = req
        .header("User-Agent", ua)
        .header("Accept", "*/*")
        .header("Accept-Language", "en-US,en;q=0.9");

    for hname in ["referer", "origin", "cookie", "authorization"] {
        if let Some(val) = find_header_ci(&sess_headers, hname) {
            req = req.header(hname, val);
        }
    }
    if let Some(rng) = range_hdr {
        req = req.header("Range", rng);
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            write_simple_error(&mut stream, 502, "Bad Gateway", &format!("Upstream fetch failed: {e}")).await;
            return Ok(());
        }
    };

    let status = resp.status();
    if !status.is_success() && status != StatusCode::PARTIAL_CONTENT {
        let code = status.as_u16();
        let reason = status.canonical_reason().unwrap_or("Upstream Error");
        write_simple_error(&mut stream, code, reason, &format!("Upstream returned HTTP {code}")).await;
        return Ok(());
    }

    let final_url = resp.url().to_string();
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let content_range = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let accept_ranges = resp
        .headers()
        .get(reqwest::header::ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let content_len = resp.content_length();

    let is_hls_path = url::Url::parse(&final_url)
        .ok()
        .map(|u| u.path().to_ascii_lowercase().ends_with(".m3u8"))
        .unwrap_or_else(|| final_url.to_ascii_lowercase().contains(".m3u8"));
    let is_hls = ct.to_ascii_lowercase().contains("mpegurl") || is_hls_path;

    if is_hls {
        let text = match resp.text().await {
            Ok(t) => t,
            Err(e) => {
                write_simple_error(&mut stream, 502, "Bad Gateway", &format!("Playlist read failed: {e}")).await;
                return Ok(());
            }
        };
        let rewritten = rewrite_m3u8_for_relay(&text, &final_url, &relay.base_url, &token);
        let bytes = rewritten.as_bytes();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            bytes.len()
        );
        stream.write_all(head.as_bytes()).await?;
        if method != "HEAD" {
            stream.write_all(bytes).await?;
        }
        return Ok(());
    }

    let code = status.as_u16();
    let reason = status.canonical_reason().unwrap_or("OK");
    let mut head = format!("HTTP/1.1 {code} {reason}\r\nContent-Type: {ct}\r\n");
    if let Some(cr) = content_range {
        head.push_str(&format!("Content-Range: {cr}\r\n"));
    }
    if let Some(ar) = accept_ranges {
        head.push_str(&format!("Accept-Ranges: {ar}\r\n"));
    }
    let use_chunked = content_len.is_none() && method != "HEAD";
    if let Some(cl) = content_len {
        head.push_str(&format!("Content-Length: {cl}\r\n"));
    } else if use_chunked {
        head.push_str("Transfer-Encoding: chunked\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await?;

    if method == "HEAD" {
        return Ok(());
    }

    let mut resp = resp;
    let mut n_chunks: u32 = 0;
    while let Ok(Some(chunk)) = resp.chunk().await {
        if chunk.is_empty() {
            continue;
        }
        n_chunks = n_chunks.wrapping_add(1);
        // The player tab closed or the recording ended: stop feeding it.
        if n_chunks % 16 == 0
            && !relay
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&token)
        {
            return Ok(());
        }
        if use_chunked {
            let prefix = format!("{:X}\r\n", chunk.len());
            stream.write_all(prefix.as_bytes()).await?;
            stream.write_all(&chunk).await?;
            stream.write_all(b"\r\n").await?;
        } else {
            stream.write_all(&chunk).await?;
        }
    }
    if use_chunked {
        stream.write_all(b"0\r\n\r\n").await?;
    }
    Ok(())
}

fn resolve_uri(base: &Option<url::Url>, raw_uri: &str) -> String {
    match base {
        Some(b) => b
            .join(raw_uri)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| raw_uri.to_string()),
        None => raw_uri.to_string(),
    }
}

fn rewrite_uri_attribute(line: &str, base: &Option<url::Url>, relay_base: &str, token: &str) -> String {
    let Some(idx) = line.find("URI=\"") else {
        return line.to_string();
    };
    let start = idx + 5;
    let Some(rel_end) = line[start..].find('"') else {
        return line.to_string();
    };
    let end = start + rel_end;
    let raw_uri = &line[start..end];
    let resolved = resolve_uri(base, raw_uri);
    let proxied = make_proxy_url(relay_base, token, &resolved);
    format!("{}{}{}", &line[..start], proxied, &line[end..])
}

pub fn rewrite_m3u8_for_relay(body: &str, base_url: &str, relay_base: &str, token: &str) -> String {
    let base = url::Url::parse(base_url).ok();
    let mut out = Vec::new();

    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        // Strip LL-HLS partial-segment & blocking-reload tags that cause FFmpeg/mpv 403 or hangs
        if line.starts_with("#EXT-X-PART:")
            || line.starts_with("#EXT-X-PART-INF:")
            || line.starts_with("#EXT-X-PRELOAD-HINT:")
            || line.starts_with("#EXT-X-RENDITION-REPORT:")
            || line.starts_with("#EXT-X-SKIP:")
            || line.starts_with("#EXT-X-SERVER-CONTROL:")
        {
            continue;
        }
        if line.starts_with('#') {
            out.push(rewrite_uri_attribute(line, &base, relay_base, token));
        } else {
            let resolved = resolve_uri(&base, line);
            out.push(make_proxy_url(relay_base, token, &resolved));
        }
    }

    let mut result = out.join("\n");
    if !result.is_empty() {
        result.push('\n');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_llhls_playlist_strips_parts_and_proxies_map_and_segments() {
        let playlist = r#"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:4
#EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=1.0
#EXT-X-PART-INF:PART-TARGET=0.333
#EXT-X-MAP:URI="init_0.mp4"
#EXTINF:2.0,
#EXT-X-PART:DURATION=0.333,URI="part_0.1.m4s"
seg_0.m4s
#EXT-X-PRELOAD-HINT:TYPE=PART,URI="part_1.0.m4s"
"#;
        let out = rewrite_m3u8_for_relay(
            playlist,
            "https://edge18-ams.live.mmcdn.com/live-hls/amlst:room/chunklist_0.m3u8",
            "http://127.0.0.1:54321",
            "tok123",
        );
        assert!(!out.contains("#EXT-X-PART:"));
        assert!(!out.contains("#EXT-X-PART-INF:"));
        assert!(!out.contains("#EXT-X-PRELOAD-HINT:"));
        assert!(!out.contains("#EXT-X-SERVER-CONTROL:"));
        assert!(out.contains(r#"#EXT-X-MAP:URI="http://127.0.0.1:54321/r/tok123/init_0.mp4?u=https%3A%2F%2Fedge18-ams.live.mmcdn.com%2Flive-hls%2Famlst%3Aroom%2Finit_0.mp4""#));
        assert!(out.contains("http://127.0.0.1:54321/r/tok123/seg_0.m4s?u=https%3A%2F%2Fedge18-ams.live.mmcdn.com%2Flive-hls%2Famlst%3Aroom%2Fseg_0.m4s"));
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    /// End to end: a public live HLS test stream through the relay into ffmpeg with the same
    /// input options the recorder uses. Network-dependent, so ignored by default:
    /// `cargo test --lib live_relay_records -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_relay_records() {
        let url = std::env::var("LIVE_TEST_URL").unwrap_or_else(|_| {
            "https://cph-p2p-msl.akamaized.net/hls/live/2000341/test/master.m3u8".to_string()
        });
        let relay = MediaRelay::start();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let tok = relay.register_session(HashMap::new());
        let proxied = relay.proxy_url(&tok, &url);
        let out = std::env::temp_dir().join("vesper-live-relay-test.mkv");
        let _ = std::fs::remove_file(&out);
        let status = std::process::Command::new(std::env::var("FFMPEG").unwrap_or_else(|_| "ffmpeg".into()))
            .args([
                "-y", "-loglevel", "warning",
                "-allowed_extensions", "ALL",
                "-protocol_whitelist", "file,http,https,tcp,tls,crypto",
                "-icy", "0", "-http_seekable", "0", "-http_persistent", "0",
                "-seg_max_retry", "5", "-max_reload", "10", "-rw_timeout", "20000000",
                "-analyzeduration", "10M", "-probesize", "10M",
                "-i", &proxied,
                "-map", "0:v:0?", "-map", "0:a:0?", "-c", "copy",
                "-avoid_negative_ts", "make_zero", "-flush_packets", "1",
                "-t", "12",
            ])
            .arg(&out)
            .status()
            .expect("ffmpeg runs");
        let len = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
        println!("ffmpeg {status:?}, wrote {len} bytes to {}", out.display());
        assert!(status.success());
        assert!(len > 50_000);
        // Unregistering the session must make the relay refuse further requests.
        relay.unregister_session(&tok);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let code = rt.block_on(async { reqwest::get(&proxied).await.map(|r| r.status().as_u16()).unwrap_or(0) });
        assert_eq!(code, 404);
    }
}
