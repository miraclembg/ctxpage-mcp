use ctxpage_mcp::analyzer::{detect_format, estimate_tokens, html_to_markdown, query_json_path};
use ctxpage_mcp::bench::run_1m_benchmark;
use ctxpage_mcp::http::handle_connection;
use ctxpage_mcp::mcp::McpServer;
use ctxpage_mcp::setup::{AgentKind, SetupOptions, run_doctor, run_setup};
use ctxpage_mcp::store::PageStore;
use ctxpage_mcp::types::FormatKind;
use serde_json::json;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

fn temp_store_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("ctxpage-test-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn test_log_dedup_and_lossless_recall() {
    let dir = temp_store_dir("log");
    let mut store = PageStore::open(&dir).unwrap();

    let mut log = String::new();
    for i in 1..=500 {
        if i == 333 {
            log.push_str("2026-12-08T10:00:01Z ERROR [db] deadlock_id=98765 connection reset\n");
        } else {
            log.push_str(&format!(
                "2026-12-08T10:00:{:02}Z INFO [http] 10.0.0.1 GET /health status=200 latency={}ms\n",
                i % 60,
                i % 20
            ));
        }
    }

    let res = store.ingest(&log, "server.log", None).unwrap();
    assert_eq!(res.page.format, FormatKind::Log);
    assert!(res.reduction_pct > 90.0);
    assert!(res.page.summary.contains("errors=1"));
    assert!(res.page.summary.contains("[ERR]"));

    let hits = store
        .search(
            "deadlock_id connection reset",
            Some(&res.page.id),
            "bm25",
            3,
            1,
        )
        .unwrap();
    assert!(!hits.is_empty());
    assert!(hits[0].snippet.contains("deadlock_id=98765"));

    let slice = store
        .read_slice(&res.page.id, Some(333), Some(333), None, false, 500)
        .unwrap();
    assert_eq!(
        slice.content,
        "333: 2026-12-08T10:00:01Z ERROR [db] deadlock_id=98765 connection reset"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_json_schema_and_path_query() {
    let payload =
        r#"{"meta":{"env":"prod"},"items":[{"id":1,"err":null},{"id":2,"err":"timeout"}]}"#;
    assert_eq!(detect_format(payload, "resp.json", None), FormatKind::Json);
    let q = query_json_path(payload, "items[1].err").unwrap();
    assert_eq!(q, json!("timeout"));
    let all_ids = query_json_path(payload, "items.*.id").unwrap();
    assert_eq!(all_ids, json!([1, 2]));
}

#[test]
fn test_html_to_markdown_and_page_read_as_markdown() {
    let dir = temp_store_dir("html");
    let mut store = PageStore::open(&dir).unwrap();

    let html = r#"<!DOCTYPE html>
<html>
<head>
  <title>Release Notes &amp; Guide</title>
  <style>body { color: red; }</style>
  <script>console.log("ignore_this_noise");</script>
</head>
<body>
  <svg><path d="M0 0 L10 10"/></svg>
  <h1>Welcome</h1>
  <p>Read the <a href="https://example.com/docs">API docs</a> carefully.</p>
  <ul><li>Zero unsafe code</li><li>Fast BM25</li></ul>
</body>
</html>"#;

    assert_eq!(detect_format(html, "page.html", None), FormatKind::Html);
    let md = html_to_markdown(html);
    assert!(md.contains("# Welcome"));
    assert!(md.contains("[API docs](https://example.com/docs)"));
    assert!(!md.contains("ignore_this_noise"));
    assert!(!md.contains("color: red"));

    let res = store.ingest(html, "page.html", None).unwrap();
    assert_eq!(res.page.format, FormatKind::Html);
    assert!(res.page.summary.contains("Release Notes & Guide"));

    let slice = store
        .read_slice(&res.page.id, Some(1), Some(20), None, true, 500)
        .unwrap();
    assert!(slice.content.contains("# Welcome"));
    assert!(!slice.content.contains("<script>"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_setup_and_doctor_across_all_agents() {
    let fake_home = temp_store_dir("setup-home");
    let data_dir = fake_home.join(".ctxpage");
    std::fs::create_dir_all(&fake_home).unwrap();

    let opts = SetupOptions {
        home: fake_home.clone(),
        binary_path: "/usr/local/bin/ctxpage-mcp".to_string(),
        agents: AgentKind::all().to_vec(),
        allow_exec: false,
        dry_run: false,
        remove: false,
        no_backup: false,
    };

    let reports = run_setup(&opts).unwrap();
    assert_eq!(reports.len(), 5);
    assert!(fake_home.join(".claude.json").exists());
    assert!(fake_home.join(".cursor/mcp.json").exists());
    assert!(fake_home.join(".gemini/settings.json").exists());
    assert!(fake_home.join(".codex/config.toml").exists());
    assert!(fake_home.join(".config/opencode/opencode.json").exists());
    assert!(
        fake_home
            .join(".claude/skills/ctxpage-mcp/SKILL.md")
            .exists()
    );

    let checks = run_doctor(&fake_home, &data_dir, "/usr/local/bin/ctxpage-mcp");
    assert!(checks.iter().all(|c| c.ok));

    // Remove cleanly
    let remove_opts = SetupOptions {
        remove: true,
        ..opts
    };
    run_setup(&remove_opts).unwrap();
    let codex_cfg = std::fs::read_to_string(fake_home.join(".codex/config.toml")).unwrap();
    assert!(!codex_cfg.contains("mcp_servers.ctxpage"));

    let _ = std::fs::remove_dir_all(&fake_home);
}

#[test]
fn test_http_mcp_transport_with_bearer_auth() {
    let dir = temp_store_dir("http");
    let store = PageStore::open(&dir).unwrap();
    let mut server = McpServer::new(store, false);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    // 1. Unauthorized request fails with 401
    let handle = std::thread::spawn(move || {
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut resp = String::new();
        client.read_to_string(&mut resp).unwrap();
        resp
    });
    let (stream, _) = listener.accept().unwrap();
    handle_connection(stream, &mut server, Some("secret123")).unwrap();
    let unauth_resp = handle.join().unwrap();
    assert!(unauth_resp.starts_with("HTTP/1.1 401 Unauthorized"));

    // 2. Authorized POST /mcp initialize succeeds with 200
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#;
    let req = format!(
        "POST /mcp HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer secret123\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let handle2 = std::thread::spawn(move || {
        let mut client = TcpStream::connect(addr).unwrap();
        client.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        client.read_to_string(&mut resp).unwrap();
        resp
    });
    let (stream2, _) = listener.accept().unwrap();
    handle_connection(stream2, &mut server, Some("secret123")).unwrap();
    let ok_resp = handle2.join().unwrap();
    assert!(ok_resp.starts_with("HTTP/1.1 200 OK"));
    assert!(ok_resp.contains("\"ctxpage-mcp\""));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mcp_jsonrpc_full_lifecycle() {
    let dir = temp_store_dir("mcp");
    let store = PageStore::open(&dir).unwrap();
    let mut server = McpServer::new(store, true);

    let init = server
        .handle_raw_json(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#)
        .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "ctxpage-mcp");

    assert!(
        server
            .handle_raw_json(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none()
    );

    let list = server
        .handle_raw_json(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
        .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 7);

    let code_sample = "pub fn compute_hash(x: u64) -> u64 { x ^ 0xdeadbeef }\n".repeat(40);
    let ingest_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "page_ingest",
            "arguments": {
                "content": code_sample,
                "label": "hash.rs"
            }
        }
    });
    let ing_resp = server.handle_raw_json(&ingest_req.to_string()).unwrap();
    assert_eq!(ing_resp["result"]["isError"], false);
    let text = ing_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("page_id: pg_"));

    let search_req = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "page_search",
            "arguments": { "query": "compute_hash deadbeef" }
        }
    });
    let search_resp = server.handle_raw_json(&search_req.to_string()).unwrap();
    assert_eq!(search_resp["result"]["isError"], false);
    let stext = search_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(stext.contains("compute_hash"));

    let exec_req = json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {
            "name": "page_exec",
            "arguments": {
                "command": "printf 'hello world\\n'",
                "inline_max_tokens": 100
            }
        }
    });
    let exec_resp = server.handle_raw_json(&exec_req.to_string()).unwrap();
    assert_eq!(exec_resp["result"]["isError"], false);
    assert!(
        exec_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("hello world")
    );

    let stats_req = json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": { "name": "page_stats", "arguments": {} }
    });
    let stats_resp = server.handle_raw_json(&stats_req.to_string()).unwrap();
    assert_eq!(stats_resp["result"]["isError"], false);

    let res_list = server
        .handle_raw_json(r#"{"jsonrpc":"2.0","id":7,"method":"resources/list"}"#)
        .unwrap();
    assert!(
        !res_list["result"]["resources"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    assert!(estimate_tokens("hello_world(123)") > 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_1m_benchmark_all_needles_recalled() {
    let dir = temp_store_dir("bench");
    let rows = run_1m_benchmark(&dir).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(rows.len(), 4);
    for row in rows {
        assert!(row.needle_recalled, "Needle failed for {}", row.workload);
        assert!(
            row.reduction_pct > 95.0,
            "Expected >95% reduction for {}, got {:.2}%",
            row.workload,
            row.reduction_pct
        );
    }
}
