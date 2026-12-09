use crate::mcp::McpServer;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_HTTP_HEADERS: usize = 128;
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CONCURRENT_CONNS: usize = 64;

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct HttpMcpConfig {
    pub bind_addr: String,
    pub auth_token: Option<String>,
}

/// Pure-std concurrent Streamable HTTP MCP server (`POST /mcp`, `DELETE /mcp`, `GET /health`).
/// Implements MCP Streamable HTTP headers (`Mcp-Session-Id`, `MCP-Protocol-Version`) and
/// `Origin` DNS-rebinding protection for local bindings.
pub fn serve_http(server: McpServer, config: &HttpMcpConfig) -> Result<(), String> {
    let listener = TcpListener::bind(&config.bind_addr).map_err(|e| {
        format!(
            "Failed to bind HTTP MCP server on {}: {e}",
            config.bind_addr
        )
    })?;

    eprintln!(
        "ctxpage-mcp HTTP transport listening on http://{} (POST/DELETE /mcp, GET /health, auth={})",
        config.bind_addr,
        if config.auth_token.is_some() {
            "bearer"
        } else {
            "none"
        }
    );

    let shared = Arc::new(Mutex::new(server));
    let active_conns = Arc::new(AtomicUsize::new(0));
    let auth: Option<Arc<str>> = config.auth_token.as_deref().map(Arc::from);

    for stream in listener.incoming() {
        match stream {
            Ok(mut stream) => {
                if active_conns.load(Ordering::Relaxed) >= MAX_CONCURRENT_CONNS {
                    let _ = write_http_json(
                        &mut stream,
                        503,
                        "Service Unavailable",
                        &json!({"error": "Too many concurrent HTTP connections"}),
                        None,
                    );
                    continue;
                }
                let srv = Arc::clone(&shared);
                let active = Arc::clone(&active_conns);
                let token = auth.clone();
                active.fetch_add(1, Ordering::Relaxed);
                std::thread::spawn(move || {
                    struct ConnGuard(Arc<AtomicUsize>);
                    impl Drop for ConnGuard {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::Relaxed);
                        }
                    }
                    let _guard = ConnGuard(active);
                    if let Err(err) = handle_connection_shared(stream, &srv, token.as_deref()) {
                        eprintln!("http error: {err}");
                    }
                });
            }
            Err(err) => eprintln!("accept error: {err}"),
        }
    }
    Ok(())
}

/// Handle a single HTTP connection against a mutable `McpServer` (used directly by tests).
pub fn handle_connection(
    stream: TcpStream,
    server: &mut McpServer,
    auth_token: Option<&str>,
) -> Result<(), String> {
    handle_connection_inner(stream, auth_token, |req| match req {
        HttpAction::Health => server.telemetry_json(),
        HttpAction::Mcp(raw) => server
            .handle_raw_json(raw)
            .unwrap_or(serde_json::Value::Null),
    })
}

fn handle_connection_shared(
    stream: TcpStream,
    server: &Arc<Mutex<McpServer>>,
    auth_token: Option<&str>,
) -> Result<(), String> {
    handle_connection_inner(stream, auth_token, |req| {
        let mut guard = server.lock().unwrap_or_else(|p| p.into_inner());
        match req {
            HttpAction::Health => guard.telemetry_json(),
            HttpAction::Mcp(raw) => guard
                .handle_raw_json(raw)
                .unwrap_or(serde_json::Value::Null),
        }
    })
}

enum HttpAction<'a> {
    Health,
    Mcp(&'a str),
}

fn handle_connection_inner<F>(
    mut stream: TcpStream,
    auth_token: Option<&str>,
    mut dispatch: F,
) -> Result<(), String>
where
    F: FnMut(HttpAction<'_>) -> serde_json::Value,
{
    let _ = stream.set_read_timeout(Some(HTTP_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HTTP_IO_TIMEOUT));

    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|e| format!("Stream clone failed: {e}"))?,
    );

    let mut request_line = String::new();
    let n = reader
        .read_line(&mut request_line)
        .map_err(|e| format!("Read request line failed: {e}"))?;
    if n == 0 {
        return Ok(());
    }
    if request_line.len() > 8 * 1024 {
        return write_http_json(
            &mut stream,
            414,
            "URI Too Long",
            &json!({"error": "Request line exceeds 8 KiB limit"}),
            None,
        );
    }

    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return write_http_json(
            &mut stream,
            400,
            "Bad Request",
            &json!({"error": "Malformed HTTP request"}),
            None,
        );
    }
    let method = parts[0];
    let path = parts[1].split('?').next().unwrap_or(parts[1]);

    let mut content_length: usize = 0;
    let mut authorization: Option<String> = None;
    let mut origin: Option<String> = None;
    let mut incoming_session_id: Option<String> = None;
    let mut header_count: usize = 0;
    let mut header_bytes: usize = 0;

    loop {
        let mut header = String::new();
        let bytes = reader
            .read_line(&mut header)
            .map_err(|e| format!("Read header failed: {e}"))?;
        if bytes == 0 || header == "\r\n" || header == "\n" {
            break;
        }
        header_count += 1;
        header_bytes += bytes;
        if header_count > MAX_HTTP_HEADERS || header_bytes > MAX_HTTP_HEADER_BYTES {
            return write_http_json(
                &mut stream,
                431,
                "Request Header Fields Too Large",
                &json!({"error": "HTTP headers exceed limit"}),
                None,
            );
        }
        if let Some((k, v)) = header.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "content-length" => match val.parse::<usize>() {
                    Ok(len) => content_length = len,
                    Err(_) => {
                        return write_http_json(
                            &mut stream,
                            400,
                            "Bad Request",
                            &json!({"error": "Invalid Content-Length header"}),
                            None,
                        );
                    }
                },
                "authorization" => authorization = Some(val.to_string()),
                "origin" => origin = Some(val.to_string()),
                "mcp-session-id" if !val.is_empty() => {
                    incoming_session_id = Some(val.to_string());
                }
                _ => {}
            }
        }
    }

    // DNS-rebinding protection per MCP Streamable HTTP specification:
    // if an Origin header is supplied, allow only loopback origins.
    if let Some(ref orig) = origin
        && !is_allowed_local_origin(orig)
    {
        return write_http_json(
            &mut stream,
            403,
            "Forbidden",
            &json!({"error": "Cross-origin requests from non-loopback origins are rejected"}),
            None,
        );
    }

    if let Some(expected) = auth_token {
        let valid = authorization
            .as_deref()
            .and_then(|h| h.strip_prefix("Bearer "))
            .is_some_and(|tok| constant_time_eq(tok.as_bytes(), expected.as_bytes()));
        if !valid {
            return write_http_json(
                &mut stream,
                401,
                "Unauthorized",
                &json!({"error": "Missing or invalid Bearer token"}),
                None,
            );
        }
    }

    match (method, path) {
        ("GET", "/health") => {
            let stats = dispatch(HttpAction::Health);
            write_http_json(
                &mut stream,
                200,
                "OK",
                &json!({
                    "status": "ok",
                    "server": "ctxpage-mcp",
                    "version": env!("CARGO_PKG_VERSION"),
                    "telemetry": stats
                }),
                None,
            )
        }
        ("POST", "/mcp") => {
            if content_length > 64 * 1024 * 1024 {
                return write_http_json(
                    &mut stream,
                    413,
                    "Payload Too Large",
                    &json!({"error": "Request body exceeds 64 MiB limit"}),
                    None,
                );
            }
            let mut body = vec![0u8; content_length];
            reader
                .read_exact(&mut body)
                .map_err(|e| format!("Failed to read HTTP body: {e}"))?;
            let raw = String::from_utf8_lossy(&body);
            let session_id = incoming_session_id.or_else(|| {
                if raw.contains("\"initialize\"") {
                    Some(generate_session_id())
                } else {
                    None
                }
            });
            let reply = dispatch(HttpAction::Mcp(&raw));
            if reply.is_null() {
                write_http_empty(&mut stream, 202, "Accepted", session_id.as_deref())
            } else {
                write_http_json(&mut stream, 200, "OK", &reply, session_id.as_deref())
            }
        }
        ("DELETE", "/mcp") => write_http_empty(
            &mut stream,
            204,
            "No Content",
            incoming_session_id.as_deref(),
        ),
        ("OPTIONS", "/mcp") | ("OPTIONS", "/health") => {
            write_http_empty(&mut stream, 204, "No Content", None)
        }
        _ => write_http_json(
            &mut stream,
            404,
            "Not Found",
            &json!({"error": format!("Unknown endpoint: {method} {path}")}),
            None,
        ),
    }
}

fn is_allowed_local_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
    else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    if let Some(after) = host_port.strip_prefix("[::1]") {
        return after.is_empty()
            || after
                .strip_prefix(':')
                .is_some_and(|p| p.chars().all(|c| c.is_ascii_digit()));
    }
    let (host, port_opt) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };
    let port_ok = port_opt.is_none_or(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    port_ok && matches!(host, "localhost" | "127.0.0.1")
}

fn generate_session_id() -> String {
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let mut hasher = Sha256::new();
    hasher.update(format!("{pid}:{nanos}:{seq}").as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn write_http_json(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    payload: &serde_json::Value,
    session_id: Option<&str>,
) -> Result<(), String> {
    let body = serde_json::to_string(payload).map_err(|e| format!("JSON encode error: {e}"))?;
    let session_hdr = session_id
        .map(|sid| format!("Mcp-Session-Id: {sid}\r\n"))
        .unwrap_or_default();
    let resp = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{session_hdr}Access-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, Authorization, Mcp-Session-Id, MCP-Protocol-Version\r\nAccess-Control-Expose-Headers: Mcp-Session-Id\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(resp.as_bytes())
        .map_err(|e| format!("HTTP write error: {e}"))?;
    stream.flush().map_err(|e| format!("HTTP flush error: {e}"))
}

fn write_http_empty(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    session_id: Option<&str>,
) -> Result<(), String> {
    let session_hdr = session_id
        .map(|sid| format!("Mcp-Session-Id: {sid}\r\n"))
        .unwrap_or_default();
    let resp = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\n{session_hdr}Access-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, Authorization, Mcp-Session-Id, MCP-Protocol-Version\r\nAccess-Control-Expose-Headers: Mcp-Session-Id\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(resp.as_bytes())
        .map_err(|e| format!("HTTP write error: {e}"))?;
    stream.flush().map_err(|e| format!("HTTP flush error: {e}"))
}
