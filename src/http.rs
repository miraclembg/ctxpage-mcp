use crate::mcp::McpServer;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

pub struct HttpMcpConfig {
    pub bind_addr: String,
    pub auth_token: Option<String>,
}

/// Pure-std lightweight Streamable HTTP MCP server (`POST /mcp`, `GET /health`).
pub fn serve_http(server: &mut McpServer, config: &HttpMcpConfig) -> Result<(), String> {
    let listener = TcpListener::bind(&config.bind_addr).map_err(|e| {
        format!(
            "Failed to bind HTTP MCP server on {}: {e}",
            config.bind_addr
        )
    })?;

    eprintln!(
        "ctxpage-mcp HTTP transport listening on http://{} (POST /mcp, GET /health, auth={})",
        config.bind_addr,
        if config.auth_token.is_some() {
            "bearer"
        } else {
            "none"
        }
    );

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                if let Err(err) = handle_connection(stream, server, config.auth_token.as_deref()) {
                    eprintln!("http error: {err}");
                }
            }
            Err(err) => eprintln!("accept error: {err}"),
        }
    }
    Ok(())
}

/// Handle a single HTTP connection (also usable by tests).
pub fn handle_connection(
    mut stream: TcpStream,
    server: &mut McpServer,
    auth_token: Option<&str>,
) -> Result<(), String> {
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

    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return write_http_json(
            &mut stream,
            400,
            "Bad Request",
            &json!({"error": "Malformed HTTP request"}),
        );
    }
    let method = parts[0];
    let path = parts[1].split('?').next().unwrap_or(parts[1]);

    let mut content_length: usize = 0;
    let mut authorization: Option<String> = None;

    loop {
        let mut header = String::new();
        let bytes = reader
            .read_line(&mut header)
            .map_err(|e| format!("Read header failed: {e}"))?;
        if bytes == 0 || header == "\r\n" || header == "\n" {
            break;
        }
        if let Some((k, v)) = header.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "content-length" {
                content_length = val.parse().unwrap_or(0);
            } else if key == "authorization" {
                authorization = Some(val.to_string());
            }
        }
    }

    if let Some(expected) = auth_token {
        let valid = authorization
            .as_deref()
            .and_then(|h| h.strip_prefix("Bearer "))
            .is_some_and(|tok| tok == expected);
        if !valid {
            return write_http_json(
                &mut stream,
                401,
                "Unauthorized",
                &json!({"error": "Missing or invalid Bearer token"}),
            );
        }
    }

    match (method, path) {
        ("GET", "/health") => {
            let stats = server.telemetry_json();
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
            )
        }
        ("POST", "/mcp") => {
            if content_length > 64 * 1024 * 1024 {
                return write_http_json(
                    &mut stream,
                    413,
                    "Payload Too Large",
                    &json!({"error": "Request body exceeds 64 MiB limit"}),
                );
            }
            let mut body = vec![0u8; content_length];
            reader
                .read_exact(&mut body)
                .map_err(|e| format!("Failed to read HTTP body: {e}"))?;
            let raw = String::from_utf8_lossy(&body);
            match server.handle_raw_json(&raw) {
                Some(reply) => write_http_json(&mut stream, 200, "OK", &reply),
                None => write_http_empty(&mut stream, 202, "Accepted"),
            }
        }
        ("OPTIONS", "/mcp") | ("OPTIONS", "/health") => {
            write_http_empty(&mut stream, 204, "No Content")
        }
        _ => write_http_json(
            &mut stream,
            404,
            "Not Found",
            &json!({"error": format!("Unknown endpoint: {method} {path}")}),
        ),
    }
}

fn write_http_json(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let body = serde_json::to_string(payload).map_err(|e| format!("JSON encode error: {e}"))?;
    let resp = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(resp.as_bytes())
        .map_err(|e| format!("HTTP write error: {e}"))?;
    stream.flush().map_err(|e| format!("HTTP flush error: {e}"))
}

fn write_http_empty(stream: &mut TcpStream, code: u16, reason: &str) -> Result<(), String> {
    let resp =
        format!("HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream
        .write_all(resp.as_bytes())
        .map_err(|e| format!("HTTP write error: {e}"))?;
    stream.flush().map_err(|e| format!("HTTP flush error: {e}"))
}
