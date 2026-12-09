use ctxpage_mcp::analyzer::{detect_format, estimate_tokens, html_to_markdown, query_json_path};
use ctxpage_mcp::bench::{run_1m_benchmark, run_path_benchmark};
use ctxpage_mcp::checkpoint::sanitize_session_name;
use ctxpage_mcp::hook::process_hook_input;
use ctxpage_mcp::http::handle_connection;
use ctxpage_mcp::index::{Bm25Index, tokenize_terms};
use ctxpage_mcp::mcp::McpServer;
use ctxpage_mcp::setup::{AgentKind, SetupOptions, run_doctor, run_setup};
use ctxpage_mcp::store::{GcOptions, PageStore, ReadOptions, StoreLimits, parse_duration_spec};
use ctxpage_mcp::types::FormatKind;
use flate2::Compression;
use flate2::write::{GzEncoder, ZlibEncoder};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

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
        with_hooks: true,
        dry_run: false,
        remove: false,
        no_backup: false,
    };

    let reports = run_setup(&opts).unwrap();
    assert_eq!(reports.len(), 20);
    for &agent in AgentKind::all() {
        assert!(
            agent.config_path(&fake_home).exists(),
            "missing config for {}",
            agent.display_name()
        );
        if let Some(sp) = agent.skill_path(&fake_home) {
            assert!(sp.exists(), "missing skill for {}", agent.display_name());
        }
    }
    assert!(fake_home.join(".claude/settings.json").exists());
    assert!(fake_home.join(".hermes/config.yaml").exists());
    assert!(
        fake_home
            .join(".hermes/skills/ctxpage-mcp/SKILL.md")
            .exists()
    );
    assert!(fake_home.join(".gemini/config/mcp_config.json").exists());
    assert!(
        fake_home
            .join(".gemini/config/skills/ctxpage-mcp/SKILL.md")
            .exists()
    );
    assert!(fake_home.join(".openclaw/openclaw.json").exists());
    assert!(fake_home.join(".config/zed/settings.json").exists());
    assert!(fake_home.join(".kiro/settings/mcp.json").exists());
    assert!(fake_home.join(".aws/amazonq/mcp.json").exists());
    assert!(fake_home.join(".config/amp/settings.json").exists());
    assert!(fake_home.join(".factory/mcp.json").exists());
    assert!(fake_home.join(".qwen/settings.json").exists());

    let claude_settings = std::fs::read_to_string(fake_home.join(".claude/settings.json")).unwrap();
    assert!(claude_settings.contains("PostToolUse"));
    assert!(claude_settings.contains("SessionStart"));
    assert!(claude_settings.contains("ctxpage-mcp hook"));

    let checks = run_doctor(&fake_home, &data_dir, "/usr/local/bin/ctxpage-mcp");
    assert!(
        checks.iter().all(|c| c.ok),
        "doctor checks failed: {checks:?}"
    );
    for &agent in AgentKind::all() {
        assert!(
            checks
                .iter()
                .any(|c| c.name == agent.display_name() && c.detail.contains("registered")),
            "doctor did not report {} as registered",
            agent.display_name()
        );
    }

    // Remove cleanly across all 20 agents
    let remove_opts = SetupOptions {
        remove: true,
        ..opts
    };
    run_setup(&remove_opts).unwrap();
    let codex_cfg = std::fs::read_to_string(fake_home.join(".codex/config.toml")).unwrap();
    assert!(!codex_cfg.contains("mcp_servers.ctxpage"));
    let hermes_cfg = std::fs::read_to_string(fake_home.join(".hermes/config.yaml")).unwrap();
    assert!(!hermes_cfg.contains("ctxpage:"));
    assert!(
        !fake_home
            .join(".hermes/skills/ctxpage-mcp/SKILL.md")
            .exists()
    );
    assert!(
        !fake_home
            .join(".gemini/config/skills/ctxpage-mcp/SKILL.md")
            .exists()
    );
    let claude_settings_after =
        std::fs::read_to_string(fake_home.join(".claude/settings.json")).unwrap();
    assert!(!claude_settings_after.contains("ctxpage-mcp hook"));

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
    assert_eq!(tools.len(), 8);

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
                "command": "echo hello world",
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

#[test]
fn test_per_page_index_and_legacy_index_compat() {
    let dir = temp_store_dir("per-page-idx");
    let mut store = PageStore::open(&dir).unwrap();

    let p1 = store
        .ingest(
            "2026-12-08T10:00:00Z ERROR alpha_unique_marker shard=1\n"
                .repeat(40)
                .as_str(),
            "alpha.log",
            Some("log"),
        )
        .unwrap();
    let p2 = store
        .ingest(
            "2026-12-08T10:01:00Z ERROR beta_unique_marker shard=2\n"
                .repeat(40)
                .as_str(),
            "beta.log",
            Some("log"),
        )
        .unwrap();

    // Per-page compressed indices exist and monolithic index.json is not created.
    let p1_idx = dir.join("pages").join(format!("{}.idx.zlib", p1.page.id));
    let p2_idx = dir.join("pages").join(format!("{}.idx.zlib", p2.page.id));
    assert!(p1_idx.exists());
    assert!(p2_idx.exists());
    assert!(!dir.join("index.json").exists());

    // Delete p1 removes both .zlib and .idx.zlib without touching p2's .idx.zlib.
    let p2_idx_bytes_before = std::fs::read(&p2_idx).unwrap();
    assert!(store.delete_page(&p1.page.id).unwrap());
    assert!(
        !dir.join("pages")
            .join(format!("{}.zlib", p1.page.id))
            .exists()
    );
    assert!(!p1_idx.exists());
    assert_eq!(std::fs::read(&p2_idx).unwrap(), p2_idx_bytes_before);

    // Simulate a legacy v0.2.0 store where p2 only has monolithic index.json and no .idx.zlib.
    let raw_p2 = store.load_raw(&p2.page.id).unwrap();
    std::fs::remove_file(&p2_idx).unwrap();
    let mut legacy = Bm25Index::new();
    legacy.add_page(&p2.page.id, &raw_p2);
    std::fs::write(dir.join("index.json"), serde_json::to_vec(&legacy).unwrap()).unwrap();

    // Reopen fresh store and verify legacy index.json fallback works alongside new .idx.zlib pages.
    let mut reopened = PageStore::open(&dir).unwrap();
    let legacy_hits = reopened
        .search("beta_unique_marker", None, "bm25", 3, 1)
        .unwrap();
    assert!(!legacy_hits.is_empty());
    assert_eq!(legacy_hits[0].page_id, p2.page.id);

    let p3 = reopened
        .ingest(
            "pub fn gamma_unique_symbol() -> usize { 42 }\n"
                .repeat(20)
                .as_str(),
            "gamma.rs",
            Some("code"),
        )
        .unwrap();
    assert!(
        dir.join("pages")
            .join(format!("{}.idx.zlib", p3.page.id))
            .exists()
    );

    let new_hits = reopened
        .search("gamma_unique_symbol", None, "bm25", 3, 1)
        .unwrap();
    assert!(!new_hits.is_empty());
    assert_eq!(new_hits[0].page_id, p3.page.id);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_concurrent_manifest_lock_and_stale_recovery() {
    let dir = temp_store_dir("concurrent-lock");
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Stale lock recovery: plant an expired manifest.lock from epoch 1000ms.
    let lock_path = dir.join("manifest.lock");
    std::fs::write(
        &lock_path,
        "pid=999999\ntimestamp_ms=1000\nowner=stale-owner\n",
    )
    .unwrap();

    let mut store = PageStore::open(&dir).unwrap();
    let recovered = store
        .ingest(
            "stale_lock_recovery_payload line 1\n",
            "recovered.txt",
            None,
        )
        .unwrap();
    assert!(!recovered.deduplicated);
    assert!(!lock_path.exists());

    // 2. Concurrent multi-threaded writers sharing the same store directory.
    let thread_count = 8usize;
    let per_thread = 3usize;
    let mut handles = Vec::with_capacity(thread_count);
    for t in 0..thread_count {
        let dir_clone = dir.clone();
        handles.push(std::thread::spawn(move || {
            let mut s = PageStore::open(&dir_clone).unwrap();
            for j in 0..per_thread {
                let body = format!(
                    "worker_thread_{t} batch_item_{j} unique_token_{t}_{j}\n{}",
                    "filler log line\n".repeat(10)
                );
                let label = format!("worker-{t}-{j}.log");
                s.ingest(&body, &label, Some("log")).unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let mut verify = PageStore::open(&dir).unwrap();
    let pages = verify.list_pages();
    assert_eq!(pages.len(), 1 + thread_count * per_thread);
    assert!(!lock_path.exists());

    for t in 0..thread_count {
        let q = format!("unique_token_{t}_0");
        let hits = verify.search(&q, None, "bm25", 2, 1).unwrap();
        assert!(!hits.is_empty(), "Missing concurrent write for {q}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_real_world_bench_path_file_and_dir() {
    let fixture_dir = temp_store_dir("bench-real-src");
    let store_dir = temp_store_dir("bench-real-store");
    std::fs::create_dir_all(fixture_dir.join("nested")).unwrap();
    std::fs::create_dir_all(fixture_dir.join("target")).unwrap();

    // Create realistic log, JSON, HTML, and source files plus a binary file and ignored target/ dir.
    let mut log_data = String::new();
    for i in 0..200 {
        log_data.push_str(&format!(
            "2026-12-08T12:00:{:02}Z INFO [api] request={i} status=200 latency={}ms\n",
            i % 60,
            5 + (i % 15)
        ));
    }
    log_data.push_str("2026-12-08T12:05:00Z ERROR [db] pg_pool_exhausted_sentinel retry=3\n");
    std::fs::write(fixture_dir.join("app.log"), &log_data).unwrap();

    let json_data = format!(
        "{{\"env\":\"prod\",\"records\":[{}]}}",
        (0..120)
            .map(|i| format!("{{\"id\":{i},\"state\":\"active\",\"tag\":\"batch_{i}\"}}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    std::fs::write(fixture_dir.join("payload.json"), &json_data).unwrap();

    let html_data = format!(
        "<!DOCTYPE html><html><head><title>Docs</title><style>body{{margin:0;}}</style></head><body><h1>Reference</h1>{}<p>Config key <code>custom_retry_budget</code>.</p></body></html>",
        "<p>Standard endpoint documentation paragraph.</p>\n".repeat(60)
    );
    std::fs::write(fixture_dir.join("nested/docs.html"), &html_data).unwrap();

    let rs_data = format!(
        "{}\npub fn reconcile_ledger_checkpoint(seq: u64) -> u64 {{ seq + 1 }}\n",
        "fn helper_step(x: usize) -> usize { x.wrapping_add(1) }\n".repeat(80)
    );
    std::fs::write(fixture_dir.join("nested/lib.rs"), &rs_data).unwrap();

    // Should be skipped: binary file and target/ directory.
    std::fs::write(fixture_dir.join("blob.bin"), [0u8, 159, 146, 150, 0, 255]).unwrap();
    std::fs::write(
        fixture_dir.join("target/ignored.txt"),
        "should not be read\n",
    )
    .unwrap();

    // Directory benchmark
    let dir_report = run_path_benchmark(&fixture_dir, &store_dir, None).unwrap();
    assert_eq!(dir_report.rows.len(), 4);
    assert_eq!(dir_report.skipped_files, 1);
    assert!(dir_report.total_raw_tokens > 0);
    assert!(dir_report.total_disk_bytes > 0);
    assert!(dir_report.total_compression_ratio > 0.0);
    for row in &dir_report.rows {
        assert!(!row.path.contains("target/"));
        assert!(row.raw_tokens > 0);
        assert!(row.disk_bytes > 0);
        assert!(row.hits >= 1, "Expected BM25 hit for {}", row.path);
    }

    // Single-file benchmark with explicit query
    let single_store = temp_store_dir("bench-real-single");
    let file_report = run_path_benchmark(
        &fixture_dir.join("app.log"),
        &single_store,
        Some("pg_pool_exhausted_sentinel"),
    )
    .unwrap();
    assert_eq!(file_report.rows.len(), 1);
    assert_eq!(file_report.rows[0].format, FormatKind::Log);
    assert!(file_report.rows[0].hits >= 1);
    assert!(file_report.rows[0].reduction_pct > 50.0);

    let _ = std::fs::remove_dir_all(&fixture_dir);
    let _ = std::fs::remove_dir_all(&store_dir);
    let _ = std::fs::remove_dir_all(&single_store);
}

#[test]
fn test_gc_older_than_max_mb_and_dry_run() {
    assert_eq!(
        parse_duration_spec("7d").unwrap(),
        Duration::from_secs(7 * 86_400)
    );
    assert_eq!(
        parse_duration_spec("24h").unwrap(),
        Duration::from_secs(24 * 3_600)
    );
    assert_eq!(
        parse_duration_spec("30m").unwrap(),
        Duration::from_secs(30 * 60)
    );
    assert_eq!(parse_duration_spec("45s").unwrap(), Duration::from_secs(45));
    assert!(parse_duration_spec("bad").is_err());
    assert!(parse_duration_spec("10x").is_err());

    let dir = temp_store_dir("gc");
    let mut store = PageStore::open(&dir).unwrap();

    // Ingest 3 distinct pages with varied, non-trivial payloads so each occupies noticeable disk space.
    let make_payload = |tag: &str| {
        let mut s = String::new();
        for i in 0..400 {
            s.push_str(&format!(
                "2026-12-08T10:00:{:02}Z INFO [{tag}] item={i} hash={:016x} payload_segment_{tag}_{i}\n",
                i % 60,
                (i as u64).wrapping_mul(2654435761) ^ 0x9e3779b97f4a7c15
            ));
        }
        s
    };

    let p_old = store
        .ingest(&make_payload("oldest"), "oldest.log", Some("log"))
        .unwrap();
    let p_mid = store
        .ingest(&make_payload("middle"), "middle.log", Some("log"))
        .unwrap();
    let p_new = store
        .ingest(&make_payload("newest"), "newest.log", Some("log"))
        .unwrap();

    // Rewrite created_unix_ms in manifest.json to deterministic ages:
    // p_old = 10 days ago, p_mid = 2 days ago, p_new = now.
    let manifest_path = dir.join("manifest.json");
    let mut manifest_val: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let day_ms: u128 = 86_400 * 1000;
    manifest_val["pages"][&p_old.page.id]["created_unix_ms"] = json!(now_ms - 10 * day_ms);
    manifest_val["pages"][&p_mid.page.id]["created_unix_ms"] = json!(now_ms - 2 * day_ms);
    manifest_val["pages"][&p_new.page.id]["created_unix_ms"] = json!(now_ms);
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest_val).unwrap(),
    )
    .unwrap();

    // 1. Dry-run --older-than 7d reports p_old without deleting anything.
    let dry = store
        .gc(&GcOptions {
            max_bytes: None,
            older_than: Some(parse_duration_spec("7d").unwrap()),
            dry_run: true,
        })
        .unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.removed_pages.len(), 1);
    assert_eq!(dry.removed_pages[0].id, p_old.page.id);
    assert_eq!(dry.removed_pages[0].reason, "older_than");
    assert!(
        dir.join("pages")
            .join(format!("{}.zlib", p_old.page.id))
            .exists()
    );
    assert!(
        dir.join("pages")
            .join(format!("{}.idx.zlib", p_old.page.id))
            .exists()
    );

    // 2. Real --older-than 7d deletes p_old (.zlib + .idx.zlib) and updates manifest.
    let age_gc = store
        .gc(&GcOptions {
            max_bytes: None,
            older_than: Some(parse_duration_spec("7d").unwrap()),
            dry_run: false,
        })
        .unwrap();
    assert_eq!(age_gc.removed_pages.len(), 1);
    assert_eq!(age_gc.removed_pages[0].id, p_old.page.id);
    assert_eq!(age_gc.remaining_pages, 2);
    assert!(
        !dir.join("pages")
            .join(format!("{}.zlib", p_old.page.id))
            .exists()
    );
    assert!(
        !dir.join("pages")
            .join(format!("{}.idx.zlib", p_old.page.id))
            .exists()
    );

    // 3. Size-based GC (--max-mb / max_bytes): allow only p_new's disk size so p_mid is evicted first.
    let newest_disk = store.page_disk_bytes(&p_new.page.id);
    let size_gc = store
        .gc(&GcOptions {
            max_bytes: Some(newest_disk),
            older_than: None,
            dry_run: false,
        })
        .unwrap();
    assert_eq!(size_gc.removed_pages.len(), 1);
    assert_eq!(size_gc.removed_pages[0].id, p_mid.page.id);
    assert_eq!(size_gc.removed_pages[0].reason, "max_size");
    assert_eq!(size_gc.remaining_pages, 1);
    assert!(
        !dir.join("pages")
            .join(format!("{}.zlib", p_mid.page.id))
            .exists()
    );
    assert!(
        !dir.join("pages")
            .join(format!("{}.idx.zlib", p_mid.page.id))
            .exists()
    );
    assert!(
        dir.join("pages")
            .join(format!("{}.zlib", p_new.page.id))
            .exists()
    );
    assert!(
        dir.join("pages")
            .join(format!("{}.idx.zlib", p_new.page.id))
            .exists()
    );

    let reopened = PageStore::open(&dir).unwrap();
    let remaining = reopened.list_pages();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, p_new.page.id);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_audit_regressions_exec_large_output_refresh_and_analyzers() {
    let dir = temp_store_dir("audit-regressions");
    let store = PageStore::open(&dir).unwrap();
    let mut server = McpServer::new(store, true);

    // 1. page_exec with >128 KiB stdout must not deadlock on OS pipe buffer.
    #[cfg(not(windows))]
    {
        let exec_req = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "page_exec",
                "arguments": {
                    "command": "awk 'BEGIN { for (i = 0; i < 4000; i++) printf \"2026-12-08T10:00:00Z INFO row=%d payload=pipe_deadlock_regression_check\\n\", i }'",
                    "inline_max_tokens": 100,
                    "timeout_secs": 10
                }
            }
        });
        let resp = server.handle_raw_json(&exec_req.to_string()).unwrap();
        assert_eq!(resp["result"]["isError"], false);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("AUTO-PAGED"));
    }

    // 2. External CLI ingest is immediately visible to an already-running McpServer via refresh().
    let mut external = PageStore::open(&dir).unwrap();
    let ext_ing = external
        .ingest(
            "alpha line\nexternal_process_needle_991\nomega line\n",
            "external.txt",
            Some("text"),
        )
        .unwrap();

    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": { "name": "page_list", "arguments": {} }
    });
    let list_resp = server.handle_raw_json(&list_req.to_string()).unwrap();
    assert!(
        list_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&ext_ing.page.id)
    );

    // 3. BM25 context_lines=0 returns exactly 1 line.
    let hits = external
        .search(
            "external_process_needle_991",
            Some(&ext_ing.page.id),
            "bm25",
            1,
            0,
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].start_line, 2);
    assert_eq!(hits[0].end_line, 2);

    // 4. Markdown summary ignores `# comments` inside fenced code blocks, and Cargo.lock is Code.
    let md_sample =
        "# Real Title\n\n```bash\n# fake comment heading\necho hi\n```\n\n## Section Two\n";
    let md_ing = external.ingest(md_sample, "doc.md", None).unwrap();
    assert!(md_ing.page.summary.contains("L1: # Real Title"));
    assert!(md_ing.page.summary.contains("L8: ## Section Two"));
    assert!(!md_ing.page.summary.contains("fake comment heading"));

    let lock_sample = "# This file is automatically @generated by Cargo.\n# Do not edit.\nversion = 4\n[[package]]\nname = \"demo\"\n";
    assert_eq!(
        detect_format(lock_sample, "Cargo.lock", None),
        FormatKind::Code
    );

    // 5. HTML entity decoding does not double-unescape `&amp;lt;` and preserves `<pre>` indentation.
    let html_entity = "<pre>  fn main() {\n    println!(\"&amp;lt;ok&amp;gt;\");\n  }</pre>";
    let md_out = html_to_markdown(html_entity);
    assert!(md_out.contains("&lt;ok&gt;"));
    assert!(md_out.contains("    println!"));

    // 6. Wildcard json_path always returns an array even for 1 element.
    let single_arr = r#"{"items":[{"id":7}]}"#;
    assert_eq!(
        query_json_path(single_arr, "items.*.id").unwrap(),
        json!([7])
    );

    // 7. Corrupt manifest.json fails explicitly instead of silently wiping stored pages.
    let corrupt_dir = temp_store_dir("corrupt-manifest");
    std::fs::create_dir_all(&corrupt_dir).unwrap();
    std::fs::write(corrupt_dir.join("manifest.json"), "{not valid json").unwrap();
    assert!(PageStore::open(&corrupt_dir).is_err());

    // 8. HTTP rejects invalid Content-Length with 400 Bad Request.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let h = std::thread::spawn(move || {
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .write_all(b"POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Length: nope\r\n\r\n")
            .unwrap();
        let mut resp = String::new();
        client.read_to_string(&mut resp).unwrap();
        resp
    });
    let (stream, _) = listener.accept().unwrap();
    handle_connection(stream, &mut server, None).unwrap();
    let bad_resp = h.join().unwrap();
    assert!(bad_resp.starts_with("HTTP/1.1 400 Bad Request"));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&corrupt_dir);
}

#[test]
fn test_v04_camelcase_tokenizer_and_search() {
    let tokens = tokenize_terms("HTTPServerError NullPointerException getUserById");
    assert!(tokens.contains(&"httpservererror".to_string()));
    assert!(tokens.contains(&"http".to_string()));
    assert!(tokens.contains(&"server".to_string()));
    assert!(tokens.contains(&"error".to_string()));
    assert!(tokens.contains(&"nullpointerexception".to_string()));
    assert!(tokens.contains(&"pointer".to_string()));
    assert!(tokens.contains(&"exception".to_string()));
    assert!(tokens.contains(&"user".to_string()));

    let dir = temp_store_dir("camelcase-bm25");
    let mut store = PageStore::open(&dir).unwrap();
    let mut java_log = String::new();
    for i in 0..100 {
        java_log.push_str(&format!("2026-12-08T10:00:00Z INFO WorkerLoop step={i}\n"));
    }
    java_log.push_str(
        "2026-12-08T10:00:05Z ERROR java.lang.NullPointerException in OrderPaymentGateway.chargeCard\n",
    );

    let ing = store.ingest(&java_log, "service.log", Some("log")).unwrap();
    let hits = store
        .search(
            "pointer exception payment gateway",
            Some(&ing.page.id),
            "bm25",
            3,
            0,
        )
        .unwrap();
    assert!(!hits.is_empty());
    assert!(hits[0].snippet.contains("NullPointerException"));
    assert!(hits[0].snippet.contains("OrderPaymentGateway"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_v04_gzip_ingest_max_limit_and_auto_gc() {
    let dir = temp_store_dir("gzip-limits");
    let fixture_dir = temp_store_dir("gzip-fixture");
    std::fs::create_dir_all(&fixture_dir).unwrap();

    // 1. Transparent `.log.gz` ingest
    let mut raw_log = String::new();
    for i in 0..150 {
        raw_log.push_str(&format!(
            "2026-12-08T10:00:{:02}Z INFO [gz] line={i} req=abc{i}\n",
            i % 60
        ));
    }
    raw_log.push_str("2026-12-08T10:05:00Z ERROR [gz] gzip_needle_token_42 failure\n");

    let gz_path = fixture_dir.join("prod.log.1.gz");
    {
        let mut member1 = GzEncoder::new(Vec::new(), Compression::default());
        member1.write_all(raw_log.as_bytes()).unwrap();
        let bytes1 = member1.finish().unwrap();

        let second_part = "2026-12-08T10:06:00Z ERROR [gz] second_gzip_member_needle\n";
        let mut member2 = GzEncoder::new(Vec::new(), Compression::default());
        member2.write_all(second_part.as_bytes()).unwrap();
        let bytes2 = member2.finish().unwrap();

        let mut combined_gz = bytes1;
        combined_gz.extend_from_slice(&bytes2);
        std::fs::write(&gz_path, combined_gz).unwrap();
    }

    let mut store = PageStore::open(&dir).unwrap();
    let ing = store.ingest_file(&gz_path, None, None).unwrap();
    assert_eq!(ing.page.format, FormatKind::Log);
    assert!(ing.page.raw_bytes > raw_log.len());

    let hits = store
        .search(
            "second_gzip_member_needle",
            Some(&ing.page.id),
            "bm25",
            2,
            1,
        )
        .unwrap();
    assert!(!hits.is_empty());
    assert!(hits[0].snippet.contains("second_gzip_member_needle"));

    // 2. max_ingest_bytes rejects oversized raw & gzip inputs
    let capped_dir = temp_store_dir("max-ingest-cap");
    let mut capped = PageStore::open_with_limits(
        &capped_dir,
        StoreLimits {
            max_ingest_bytes: 512,
            auto_gc_max_bytes: None,
            auto_gc_ttl: None,
            redact_secrets: false,
        },
    )
    .unwrap();
    assert!(capped.ingest(&"x".repeat(600), "big.txt", None).is_err());
    assert!(capped.ingest_file(&gz_path, None, None).is_err());

    // 3. Auto-GC evicts oldest pages on ingest while preserving the newly ingested page
    let auto_dir = temp_store_dir("auto-gc");
    let mut auto_store = PageStore::open_with_limits(
        &auto_dir,
        StoreLimits {
            max_ingest_bytes: 1024 * 1024,
            auto_gc_max_bytes: Some(1), // Force eviction of all older pages
            auto_gc_ttl: None,
            redact_secrets: false,
        },
    )
    .unwrap();

    let p1 = auto_store
        .ingest(&"page one unique content\n".repeat(40), "p1.txt", None)
        .unwrap();
    assert_eq!(auto_store.list_pages().len(), 1);

    std::thread::sleep(Duration::from_millis(5));
    let p2 = auto_store
        .ingest(&"page two unique content\n".repeat(40), "p2.txt", None)
        .unwrap();
    let active = auto_store.list_pages();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, p2.page.id);
    assert!(auto_store.get_meta(&p1.page.id).is_none());

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&fixture_dir);
    let _ = std::fs::remove_dir_all(&capped_dir);
    let _ = std::fs::remove_dir_all(&auto_dir);
}

#[test]
fn test_v04_tail_lines_and_jsonl_path_query() {
    let dir = temp_store_dir("tail-jsonl");
    let mut store = PageStore::open(&dir).unwrap();

    let lines_text: String = (1..=100)
        .map(|i| format!("log line number {i}\n"))
        .collect();
    let ing = store
        .ingest(&lines_text, "numbered.log", Some("log"))
        .unwrap();

    let tail = store
        .read_page(
            &ing.page.id,
            &ReadOptions {
                tail_lines: Some(5),
                max_tokens: 1500,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(tail.start_line, 96);
    assert_eq!(tail.end_line, 100);
    assert!(!tail.truncated);
    assert!(tail.content.contains("96: log line number 96"));
    assert!(tail.content.contains("100: log line number 100"));

    // Verify MCP page_read supports tail_lines
    let mut server = McpServer::new(PageStore::open(&dir).unwrap(), false);
    let req = json!({
        "jsonrpc": "2.0",
        "id": 20,
        "method": "tools/call",
        "params": {
            "name": "page_read",
            "arguments": {
                "page_id": ing.page.id,
                "tail_lines": 3
            }
        }
    });
    let resp = server.handle_raw_json(&req.to_string()).unwrap();
    assert_eq!(resp["result"]["isError"], false);
    let body = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(body.contains("lines=98..100/100"));
    assert!(body.contains("100: log line number 100"));

    // JSONL json_path queries
    let jsonl = "{\"id\":1,\"err\":null,\"user\":{\"name\":\"alice\"}}\n{\"id\":2,\"err\":\"timeout\",\"user\":{\"name\":\"bob\"}}\n";
    assert_eq!(query_json_path(jsonl, "[1].err").unwrap(), json!("timeout"));
    assert_eq!(query_json_path(jsonl, "*.id").unwrap(), json!([1, 2]));
    assert_eq!(
        query_json_path(jsonl, "user.name").unwrap(),
        json!(["alice", "bob"])
    );

    let jsonl_ing = store.ingest(jsonl, "events.jsonl", None).unwrap();
    assert_eq!(jsonl_ing.page.format, FormatKind::Jsonl);
    let q_slice = store
        .read_page(
            &jsonl_ing.page.id,
            &ReadOptions {
                json_path: Some("err"),
                max_tokens: 500,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(q_slice.content.contains("timeout"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_v04_hook_json_and_raw_pipe() {
    let dir = temp_store_dir("hook");
    let mut store = PageStore::open(&dir).unwrap();

    // 1. Small PostToolUse JSON passes through as `{}` without storing.
    let small_hook = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "echo ok" },
        "tool_response": { "stdout": "ok\n", "stderr": "" }
    })
    .to_string();
    let small_out = process_hook_input(&mut store, &small_hook, 200, None).unwrap();
    assert!(!small_out.paged);
    assert_eq!(small_out.output, "{}");
    assert!(store.list_pages().is_empty());

    // 2. Large PostToolUse JSON auto-pages and emits valid hookSpecificOutput JSON.
    let big_stdout = (0..300)
        .map(|i| format!("2026-12-08T12:00:00Z INFO test_case_{i} status=ok\n"))
        .collect::<String>()
        + "2026-12-08T12:00:01Z ERROR assertion_failed_hook_needle expected=42\n";
    let large_hook = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
        "tool_response": { "stdout": big_stdout, "stderr": "" }
    })
    .to_string();
    let large_out = process_hook_input(&mut store, &large_hook, 200, None).unwrap();
    assert!(large_out.paged);
    let pid = large_out.page_id.clone().unwrap();
    let parsed: Value = serde_json::from_str(&large_out.output).unwrap();
    assert_eq!(parsed["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    assert!(
        parsed["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains(&pid)
    );

    let hits = store
        .search("assertion_failed_hook_needle", Some(&pid), "bm25", 2, 1)
        .unwrap();
    assert!(!hits.is_empty());

    // 3. Raw text pipe pass-through and auto-paging
    let small_raw = process_hook_input(&mut store, "short output\n", 200, None).unwrap();
    assert!(!small_raw.paged);
    assert_eq!(small_raw.output, "short output\n");

    let big_raw_text = "noisy build output line with compiler details\n".repeat(120);
    let big_raw = process_hook_input(&mut store, &big_raw_text, 100, Some("build-log")).unwrap();
    assert!(big_raw.paged);
    assert!(big_raw.output.contains("AUTO-PAGED by ctxpage-mcp"));
    assert!(big_raw.output.contains(big_raw.page_id.as_deref().unwrap()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_v05_har_network_trace_analyzer() {
    let dir = temp_store_dir("har");
    let mut store = PageStore::open(&dir).unwrap();

    let mut entries = Vec::new();
    for i in 0..25 {
        entries.push(json!({
            "time": 12.5 + (i as f64),
            "request": { "method": "GET", "url": format!("https://api.example.com/v1/items/{i}?limit=20") },
            "response": {
                "status": 200,
                "statusText": "OK",
                "content": {
                    "size": 120,
                    "mimeType": "application/json",
                    "text": format!("{{\"id\":{i},\"name\":\"item-{i}\",\"in_stock\":true}}")
                }
            }
        }));
    }
    // Base64 binary asset (should be ignored for JSON schema parsing)
    entries.push(json!({
        "time": 18.0,
        "request": { "method": "GET", "url": "https://cdn.example.com/logo.png" },
        "response": {
            "status": 200,
            "content": {
                "size": 40960,
                "mimeType": "image/png",
                "encoding": "base64",
                "text": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk"
            }
        }
    }));
    // Slow 503 failure
    entries.push(json!({
        "time": 2450.7,
        "request": { "method": "POST", "url": "https://api.example.com/v1/checkout" },
        "response": {
            "status": 503,
            "statusText": "Service Unavailable",
            "content": {
                "size": 95,
                "mimeType": "application/json",
                "text": "{\"error\":\"upstream_timeout\",\"retry_after\":30}"
            }
        }
    }));
    // 404 failure
    entries.push(json!({
        "time": 42.1,
        "request": { "method": "GET", "url": "https://api.example.com/v1/orders/99999" },
        "response": {
            "status": 404,
            "statusText": "Not Found",
            "content": {
                "size": 48,
                "mimeType": "application/json",
                "text": "{\"error\":\"order_not_found\"}"
            }
        }
    }));

    let har_str = serde_json::to_string_pretty(&json!({
        "log": { "version": "1.2", "entries": entries }
    }))
    .unwrap();

    // Auto-detected even when labeled .json
    assert_eq!(detect_format(&har_str, "trace.json", None), FormatKind::Har);

    let ing = store.ingest(&har_str, "devtools.har", None).unwrap();
    assert_eq!(ing.page.format, FormatKind::Har);
    assert!(ing.page.summary.contains("requests=28"));
    assert!(ing.page.summary.contains("4xx:1"));
    assert!(ing.page.summary.contains("5xx:1"));
    assert!(ing.page.summary.contains("entries[26] 503"));
    assert!(ing.page.summary.contains("2450.7ms"));
    assert!(
        ing.page
            .summary
            .contains("GET api.example.com/v1/items/:id")
    );

    let slice = store
        .read_slice(
            &ing.page.id,
            None,
            None,
            Some("log.entries[26].response.content.text"),
            false,
            500,
        )
        .unwrap();
    assert!(slice.content.contains("upstream_timeout"));

    let _ = std::fs::remove_dir_all(&dir);
}

fn encode_sqlite_varint(mut val: u64, out: &mut Vec<u8>) {
    let mut tmp = [0u8; 9];
    let mut len = 0usize;
    loop {
        tmp[len] = (val & 0x7f) as u8;
        val >>= 7;
        len += 1;
        if val == 0 || len == 9 {
            break;
        }
    }
    for i in (0..len).rev() {
        let mut b = tmp[i];
        if i > 0 {
            b |= 0x80;
        }
        out.push(b);
    }
}

fn build_sqlite_record(cols: &[(&str, Option<i64>)]) -> Vec<u8> {
    let mut header_body = Vec::new();
    let mut data_body = Vec::new();
    for &(text, int_opt) in cols {
        if let Some(iv) = int_opt {
            if iv == 0 {
                encode_sqlite_varint(8, &mut header_body);
            } else if iv == 1 {
                encode_sqlite_varint(9, &mut header_body);
            } else {
                encode_sqlite_varint(4, &mut header_body);
                data_body.extend_from_slice(&(iv as i32).to_be_bytes());
            }
        } else {
            let bytes = text.as_bytes();
            let st = (bytes.len() as u64) * 2 + 13;
            encode_sqlite_varint(st, &mut header_body);
            data_body.extend_from_slice(bytes);
        }
    }
    let mut hdr_len_bytes = Vec::new();
    encode_sqlite_varint((header_body.len() + 1) as u64, &mut hdr_len_bytes);
    let mut full_len_bytes = Vec::new();
    encode_sqlite_varint(
        (header_body.len() + hdr_len_bytes.len()) as u64,
        &mut full_len_bytes,
    );
    let mut rec = full_len_bytes;
    rec.extend_from_slice(&header_body);
    rec.extend_from_slice(&data_body);
    rec
}

fn build_sqlite_leaf_page(page_size: usize, hdr_off: usize, rows: &[(u64, Vec<u8>)]) -> Vec<u8> {
    let mut page = vec![0u8; page_size];
    page[hdr_off] = 0x0d; // leaf table b-tree
    page[hdr_off + 3..hdr_off + 5].copy_from_slice(&(rows.len() as u16).to_be_bytes());
    let mut content_end = page_size;
    for (idx, (rowid, payload)) in rows.iter().enumerate() {
        let mut cell = Vec::new();
        encode_sqlite_varint(payload.len() as u64, &mut cell);
        encode_sqlite_varint(*rowid, &mut cell);
        cell.extend_from_slice(payload);
        content_end -= cell.len();
        page[content_end..content_end + cell.len()].copy_from_slice(&cell);
        let ptr_off = hdr_off + 8 + idx * 2;
        page[ptr_off..ptr_off + 2].copy_from_slice(&(content_end as u16).to_be_bytes());
    }
    page[hdr_off + 5..hdr_off + 7].copy_from_slice(&(content_end as u16).to_be_bytes());
    page
}

#[test]
fn test_v05_sqlite_binary_inspector() {
    let dir = temp_store_dir("sqlite-store");
    let fixture = temp_store_dir("sqlite-fixture");
    std::fs::create_dir_all(&fixture).unwrap();

    let page_size = 4096usize;
    let schema_rec = build_sqlite_record(&[
        ("table", None),
        ("users", None),
        ("users", None),
        ("", Some(2)),
        (
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL, tier TEXT)",
            None,
        ),
    ]);
    let mut page1 = build_sqlite_leaf_page(page_size, 100, &[(1, schema_rec)]);
    page1[0..16].copy_from_slice(b"SQLite format 3\0");
    page1[16..18].copy_from_slice(&(page_size as u16).to_be_bytes());
    page1[18] = 1;
    page1[19] = 1;
    page1[21] = 64;
    page1[22] = 32;
    page1[23] = 32;
    page1[28..32].copy_from_slice(&2u32.to_be_bytes()); // 2 pages
    page1[56..60].copy_from_slice(&1u32.to_be_bytes()); // UTF-8
    page1[60..64].copy_from_slice(&7u32.to_be_bytes()); // user_version=7
    page1[96..100].copy_from_slice(&3_045_001u32.to_be_bytes()); // 3.45.1

    let row1 = build_sqlite_record(&[("", Some(1)), ("alice@example.com", None), ("pro", None)]);
    let row2 = build_sqlite_record(&[("", Some(2)), ("bob@example.com", None), ("free", None)]);
    let page2 = build_sqlite_leaf_page(page_size, 0, &[(1, row1), (2, row2)]);

    let mut db_bytes = page1;
    db_bytes.extend_from_slice(&page2);
    let db_path = fixture.join("app.sqlite");
    std::fs::write(&db_path, db_bytes).unwrap();

    let mut store = PageStore::open(&dir).unwrap();
    let ing = store.ingest_file(&db_path, None, None).unwrap();
    assert_eq!(ing.page.format, FormatKind::Sqlite);
    assert!(ing.page.summary.contains("sqlite_version=3.45.1"));
    assert!(
        ing.page
            .summary
            .contains("table users (rows=2, rootpage=2)")
    );

    let hits = store
        .search("alice example email", Some(&ing.page.id), "bm25", 3, 1)
        .unwrap();
    assert!(!hits.is_empty());
    assert!(hits[0].snippet.contains("alice@example.com"));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&fixture);
}

fn thrift_varint(mut n: u64, out: &mut Vec<u8>) {
    loop {
        let mut b = (n & 0x7f) as u8;
        n >>= 7;
        if n != 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

fn thrift_zigzag(v: i64, out: &mut Vec<u8>) {
    let zz = ((v << 1) ^ (v >> 63)) as u64;
    thrift_varint(zz, out);
}

fn thrift_str(s: &str, out: &mut Vec<u8>) {
    thrift_varint(s.len() as u64, out);
    out.extend_from_slice(s.as_bytes());
}

#[test]
fn test_v05_parquet_binary_inspector() {
    let dir = temp_store_dir("parquet-store");
    let fixture = temp_store_dir("parquet-fixture");
    std::fs::create_dir_all(&fixture).unwrap();

    // Build a valid Thrift Compact Protocol Parquet FileMetaData footer
    let mut footer = Vec::new();
    // field 1 (i32): version = 2
    footer.push((1 << 4) | 5);
    thrift_zigzag(2, &mut footer);
    // field 2 (list<struct>): schema (3 elements: root + id + email)
    footer.push((1 << 4) | 9);
    footer.push((3 << 4) | 12); // list len=3, elem=struct
    // elem 0: root schema (field 4 name="schema", field 5 num_children=2)
    footer.push((4 << 4) | 8);
    thrift_str("schema", &mut footer);
    footer.push((1 << 4) | 5);
    thrift_zigzag(2, &mut footer);
    footer.push(0); // stop
    // elem 1: id (field 1 type=INT64(2), field 3 rep=REQUIRED(0), field 4 name="id")
    footer.push((1 << 4) | 5);
    thrift_zigzag(2, &mut footer);
    footer.push((2 << 4) | 5);
    thrift_zigzag(0, &mut footer);
    footer.push((1 << 4) | 8);
    thrift_str("id", &mut footer);
    footer.push(0); // stop
    // elem 2: email (field 1 type=BYTE_ARRAY(6), field 3 rep=OPTIONAL(1), field 4 name="email", field 6 converted=UTF8(0))
    footer.push((1 << 4) | 5);
    thrift_zigzag(6, &mut footer);
    footer.push((2 << 4) | 5);
    thrift_zigzag(1, &mut footer);
    footer.push((1 << 4) | 8);
    thrift_str("email", &mut footer);
    footer.push((2 << 4) | 5);
    thrift_zigzag(0, &mut footer);
    footer.push(0); // stop

    // field 3 (i64): num_rows = 50000
    footer.push((1 << 4) | 6);
    thrift_zigzag(50_000, &mut footer);

    // field 4 (list<struct>): row_groups (len=1)
    footer.push((1 << 4) | 9);
    footer.push((1 << 4) | 12);
    // RowGroup: field 1 columns (len=1)
    footer.push((1 << 4) | 9);
    footer.push((1 << 4) | 12);
    // ColumnChunk: field 3 meta_data (struct)
    footer.push((3 << 4) | 12);
    // ColumnMetaData: field 3 path_in_schema=["email"], field 4 codec=ZSTD(6), field 6 uncomp=240000, field 7 comp=48000, field 12 stats={field 3 null_count=12}
    footer.push((3 << 4) | 9);
    footer.push((1 << 4) | 8);
    thrift_str("email", &mut footer);
    footer.push((1 << 4) | 5);
    thrift_zigzag(6, &mut footer); // ZSTD
    footer.push((2 << 4) | 6);
    thrift_zigzag(240_000, &mut footer);
    footer.push((1 << 4) | 6);
    thrift_zigzag(48_000, &mut footer);
    footer.push((5 << 4) | 12); // field 12 statistics
    footer.push((3 << 4) | 6); // field 3 null_count = 12
    thrift_zigzag(12, &mut footer);
    footer.push(0); // stop statistics
    footer.push(0); // stop ColumnMetaData
    footer.push(0); // stop ColumnChunk
    // RowGroup field 2 total_byte_size=240000, field 3 num_rows=50000
    footer.push((1 << 4) | 6);
    thrift_zigzag(240_000, &mut footer);
    footer.push((1 << 4) | 6);
    thrift_zigzag(50_000, &mut footer);
    footer.push(0); // stop RowGroup

    // field 5 (list<struct>): key_value_metadata (len=1)
    footer.push((1 << 4) | 9);
    footer.push((1 << 4) | 12);
    footer.push((1 << 4) | 8);
    thrift_str("producer_pipeline", &mut footer);
    footer.push((1 << 4) | 8);
    thrift_str("analytics-v3", &mut footer);
    footer.push(0); // stop KV

    // field 6 (string): created_by
    footer.push((1 << 4) | 8);
    thrift_str("parquet-rs test", &mut footer);
    footer.push(0); // stop FileMetaData

    let mut parquet = Vec::new();
    parquet.extend_from_slice(b"PAR1");
    parquet.extend_from_slice(&[0u8; 32]); // dummy data page bytes
    parquet.extend_from_slice(&footer);
    parquet.extend_from_slice(&(footer.len() as u32).to_le_bytes());
    parquet.extend_from_slice(b"PAR1");

    let pq_path = fixture.join("events.parquet");
    std::fs::write(&pq_path, parquet).unwrap();

    let mut store = PageStore::open(&dir).unwrap();
    let ing = store.ingest_file(&pq_path, None, None).unwrap();
    assert_eq!(ing.page.format, FormatKind::Parquet);
    assert!(ing.page.summary.contains("num_rows=50000"));
    assert!(ing.page.summary.contains("INT64"));
    assert!(ing.page.summary.contains("BYTE_ARRAY (UTF8)"));

    let hits = store
        .search("ZSTD analytics nulls", Some(&ing.page.id), "bm25", 3, 2)
        .unwrap();
    assert!(!hits.is_empty());
    let full = store.load_raw(&ing.page.id).unwrap();
    assert!(full.contains("codec=ZSTD"));
    assert!(full.contains("nulls=12"));
    assert!(full.contains("analytics-v3"));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn test_v05_pdf_binary_inspector() {
    let dir = temp_store_dir("pdf-store");
    let fixture = temp_store_dir("pdf-fixture");
    std::fs::create_dir_all(&fixture).unwrap();

    // Compress page 2 content stream with FlateDecode (zlib)
    let page2_stream =
        b"BT /F1 12 Tf 72 700 Td [(Quarterly) -250 (Revenue) -250 (Report)] TJ T* <00010002> Tj ET";
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(page2_stream).unwrap();
    let page2_zlib = enc.finish().unwrap();

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    pdf.extend_from_slice(
        b"1 0 obj\n<< /Title (Architecture Handbook) /Author (Core Team) >>\nendobj\n",
    );
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Page /Contents 3 0 R >>\nendobj\n");
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Length 70 >>\nstream\nBT /F1 12 Tf (Introduction \\(v0.5\\) zero unsafe Rust) Tj ET\nendstream\nendobj\n",
    );
    pdf.extend_from_slice(b"4 0 obj\n<< /Type /Page /Contents 5 0 R >>\nendobj\n");
    pdf.extend_from_slice(
        format!(
            "5 0 obj\n<< /Filter /FlateDecode /Length {} >>\nstream\n",
            page2_zlib.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&page2_zlib);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    // ToUnicode CMap mapping <0001> -> "O", <0002> -> "K"
    pdf.extend_from_slice(
        b"6 0 obj\n<< /Length 90 >>\nstream\n2 beginbfchar\n<0001> <004F>\n<0002> <004B>\nendbfchar\nendstream\nendobj\n%%EOF\n",
    );

    let pdf_path = fixture.join("handbook.pdf");
    std::fs::write(&pdf_path, pdf).unwrap();

    let mut store = PageStore::open(&dir).unwrap();
    let ing = store.ingest_file(&pdf_path, None, None).unwrap();
    assert_eq!(ing.page.format, FormatKind::Pdf);
    assert!(ing.page.summary.contains("pages=2"));
    assert!(ing.page.summary.contains("Title: Architecture Handbook"));
    assert!(ing.page.summary.contains("Author: Core Team"));

    let raw_extracted = store.load_raw(&ing.page.id).unwrap();
    assert!(raw_extracted.contains("Introduction (v0.5) zero unsafe Rust"));
    assert!(raw_extracted.contains("Quarterly Revenue Report"));
    assert!(raw_extracted.contains("OK"));

    let hits = store
        .search("Quarterly Revenue", Some(&ing.page.id), "bm25", 2, 1)
        .unwrap();
    assert!(!hits.is_empty());
    assert!(hits[0].snippet.contains("Quarterly Revenue Report"));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn test_v05_session_checkpoint_mcp_and_compaction_hook() {
    assert_eq!(sanitize_session_name("../../etc/passwd"), "etc_passwd");
    assert_eq!(sanitize_session_name("  "), "default");

    let dir = temp_store_dir("checkpoint");
    let mut store = PageStore::open(&dir).unwrap();
    let page = store
        .ingest(
            "2026-12-08T10:00:00Z ERROR payment_gateway_503\n",
            "prod.log",
            Some("log"),
        )
        .unwrap();

    let mut server = McpServer::new(PageStore::open(&dir).unwrap(), false);

    // 1. Save initial checkpoint via MCP tool
    let save1 = json!({
        "jsonrpc": "2.0",
        "id": 30,
        "method": "tools/call",
        "params": {
            "name": "page_checkpoint",
            "arguments": {
                "action": "save",
                "session": "checkout-fix",
                "goal": "Fix 503 timeouts in checkout",
                "decisions": ["Use pure-Rust HAR inspector"],
                "active_files": ["src/analyzer.rs", "src/store.rs"],
                "next_steps": ["Add retry budget test"],
                "linked_pages": [page.page.id]
            }
        }
    });
    let r1 = server.handle_raw_json(&save1.to_string()).unwrap();
    assert_eq!(r1["result"]["isError"], false);

    // 2. Merge second save (deduplicates existing entries and appends new ones)
    let save2 = json!({
        "jsonrpc": "2.0",
        "id": 31,
        "method": "tools/call",
        "params": {
            "name": "page_checkpoint",
            "arguments": {
                "action": "save",
                "session": "checkout-fix",
                "decisions": ["Use pure-Rust HAR inspector", "Keep zero unsafe code"],
                "active_files": ["src/inspect.rs"]
            }
        }
    });
    let r2 = server.handle_raw_json(&save2.to_string()).unwrap();
    let text2 = r2["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text2.contains("decisions=2"));
    assert!(text2.contains("active_files=3"));

    // 3. Exposed as MCP resource ctxpage://checkpoints/checkout-fix
    let res_list = server
        .handle_raw_json(r#"{"jsonrpc":"2.0","id":32,"method":"resources/list"}"#)
        .unwrap();
    let res_str = res_list.to_string();
    assert!(res_str.contains("ctxpage://checkpoints/checkout-fix"));

    let res_read = server
        .handle_raw_json(
            r#"{"jsonrpc":"2.0","id":33,"method":"resources/read","params":{"uri":"ctxpage://checkpoints/checkout-fix"}}"#,
        )
        .unwrap();
    let md = res_read["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(md.contains("Fix 503 timeouts in checkout"));
    assert!(md.contains("Keep zero unsafe code"));

    // 4. Compaction hook (`SessionStart` compact) automatically restores checkpoint + stored pages
    let compact_payload = json!({
        "hook_event_name": "SessionStart",
        "source": "compact",
        "session_id": "checkout-fix"
    })
    .to_string();
    let hook_res = process_hook_input(&mut store, &compact_payload, 1500, None).unwrap();
    let hook_json: Value = serde_json::from_str(&hook_res.output).unwrap();
    assert_eq!(
        hook_json["hookSpecificOutput"]["hookEventName"],
        "SessionStart"
    );
    let restored = hook_json["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(restored.contains("Fix 503 timeouts in checkout"));
    assert!(restored.contains("src/analyzer.rs"));
    assert!(restored.contains(&page.page.id));

    // 5. Clear checkpoint cleanly
    let clear_req = json!({
        "jsonrpc": "2.0",
        "id": 34,
        "method": "tools/call",
        "params": {
            "name": "page_checkpoint",
            "arguments": { "action": "clear", "session": "checkout-fix" }
        }
    });
    let r_clear = server.handle_raw_json(&clear_req.to_string()).unwrap();
    assert!(
        r_clear["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Cleared checkpoint")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_v05_audit_edge_cases() {
    let dir = temp_store_dir("v05-audit-store");
    let fixture = temp_store_dir("v05-audit-fixture");
    std::fs::create_dir_all(&fixture).unwrap();

    // 1. PDF with /Catalog -> /Pages /Kids [10 0 R 2 0 R] (out of object-ID order),
    //    tight TJ kerning without whitespace, beginbfrange array CMap, and /DCTDecode image stream.
    let pdf = concat!(
        "%PDF-1.7\n",
        "1 0 obj\n<< /Type /Catalog /Pages 20 0 R >>\nendobj\n",
        "20 0 obj\n<< /Type /Pages /Kids [10 0 R 2 0 R] /Count 2 >>\nendobj\n",
        "2 0 obj\n<< /Type /Page /Parent 20 0 R /Contents 3 0 R >>\nendobj\n",
        "3 0 obj\n<< /Length 64 >>\nstream\nBT /F1 12 Tf [(Second)-250(Page)] TJ T* <00100011> Tj ET\nendstream\nendobj\n",
        "10 0 obj\n<< /Type /Page /Parent 20 0 R /Contents 11 0 R >>\nendobj\n",
        "11 0 obj\n<< /Length 48 >>\nstream\nBT /F1 12 Tf (First Page Content) Tj ET\nendstream\nendobj\n",
        "12 0 obj\n<< /Filter /DCTDecode /Length 20 >>\nstream\nBT (FakeJPEG) Tj ET\nendstream\nendobj\n",
        "13 0 obj\n<< /Length 96 >>\nstream\n1 beginbfrange\n<0010> <0011> [<0041> <0042>]\nendbfrange\nendstream\nendobj\n",
        "%%EOF\n"
    );
    let pdf_path = fixture.join("ordered.pdf");
    std::fs::write(&pdf_path, pdf.as_bytes()).unwrap();

    let mut store = PageStore::open(&dir).unwrap();
    let ing = store.ingest_file(&pdf_path, None, None).unwrap();
    let raw = store.load_raw(&ing.page.id).unwrap();
    let p1_pos = raw.find("First Page Content").expect("page 1 text");
    let p2_pos = raw.find("Second Page").expect("page 2 tight TJ text");
    assert!(
        p1_pos < p2_pos,
        "PDF /Pages /Kids order must place obj 10 before obj 2: {raw}"
    );
    assert!(raw.contains("AB"), "beginbfrange array CMap failed: {raw}");
    assert!(
        !raw.contains("FakeJPEG"),
        "/DCTDecode stream must not be parsed as text"
    );

    // 2. Corrupt Parquet footer with huge Thrift list length must fail cleanly (no OOM/panic)
    let mut bad_pq = Vec::new();
    bad_pq.extend_from_slice(b"PAR1");
    // Field 2 (schema list), size nibble 15 + varint 0x0fffffff (268M elements), followed by STOP
    let bad_footer: [u8; 8] = [0x29, 0xfc, 0xff, 0xff, 0xff, 0x7f, 0x00, 0x00];
    bad_pq.extend_from_slice(&bad_footer);
    bad_pq.extend_from_slice(&(bad_footer.len() as u32).to_le_bytes());
    bad_pq.extend_from_slice(b"PAR1");
    let bad_pq_path = fixture.join("corrupt.parquet");
    std::fs::write(&bad_pq_path, &bad_pq).unwrap();
    let err = store.ingest_file(&bad_pq_path, None, None).unwrap_err();
    assert!(
        err.contains("exceeds remaining footer bytes"),
        "expected bounded list error, got: {err}"
    );

    // 3. clear_checkpoint on an uninitialized directory returns Ok(false) cleanly
    let uninit = temp_store_dir("uninit-cp");
    assert!(!ctxpage_mcp::checkpoint::clear_checkpoint(&uninit, "missing").unwrap());

    // 4. Negative HAR time is clamped cleanly and non-HAR JSON with "log" stays FormatKind::Json
    let non_har = r#"{"log": "plain message", "entries": 42}"#;
    let ing_json = store.ingest(non_har, "app.json", None).unwrap();
    assert_eq!(ing_json.page.format, FormatKind::Json);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn test_v10_mcp_protocol_conformance() {
    let dir = temp_store_dir("v10-conformance");
    let store = PageStore::open(&dir).unwrap();
    let mut server = McpServer::new(store, true);

    // 1. Initialize declares tools, resources, and prompts capabilities
    let init = server
        .handle_raw_json(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#)
        .unwrap();
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert!(init["result"]["capabilities"]["resources"].is_object());
    assert!(init["result"]["capabilities"]["prompts"].is_object());

    // 2. Every tool carries official MCP annotations
    let tools_resp = server
        .handle_raw_json(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
        .unwrap();
    let tools = tools_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 8);
    for t in tools {
        let name = t["name"].as_str().unwrap();
        let ann = &t["annotations"];
        assert!(ann.is_object(), "missing annotations on {name}");
        assert!(ann["readOnlyHint"].is_boolean());
        assert!(ann["destructiveHint"].is_boolean());
        assert!(ann["idempotentHint"].is_boolean());
        assert!(ann["openWorldHint"].is_boolean());
        if matches!(
            name,
            "page_search" | "page_read" | "page_list" | "page_stats"
        ) {
            assert_eq!(ann["readOnlyHint"], true, "{name} should be readOnly");
            assert_eq!(ann["destructiveHint"], false);
        }
        if matches!(name, "page_delete" | "page_exec") {
            assert_eq!(ann["destructiveHint"], true, "{name} should be destructive");
        }
    }

    // 3. JSON-RPC 2.0 batching (notifications omitted from batch reply; empty batch -> -32600)
    let batch = r#"[
        {"jsonrpc":"2.0","id":10,"method":"ping"},
        {"jsonrpc":"2.0","method":"notifications/initialized"},
        {"jsonrpc":"2.0","id":11,"method":"resources/templates/list"}
    ]"#;
    let batch_resp = server.handle_raw_json(batch).unwrap();
    let arr = batch_resp.as_array().expect("batch array response");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["id"], 10);
    assert_eq!(arr[1]["id"], 11);
    let templates = arr[1]["result"]["resourceTemplates"].as_array().unwrap();
    assert_eq!(templates.len(), 2);

    let empty_batch = server.handle_raw_json("[]").unwrap();
    assert_eq!(empty_batch["error"]["code"], -32600);

    // 4. prompts/list & prompts/get
    let plist = server
        .handle_raw_json(r#"{"jsonrpc":"2.0","id":12,"method":"prompts/list"}"#)
        .unwrap();
    assert_eq!(plist["result"]["prompts"].as_array().unwrap().len(), 4);

    let pget = server
        .handle_raw_json(
            r#"{"jsonrpc":"2.0","id":13,"method":"prompts/get","params":{"name":"analyze-har","arguments":{"file_path":"trace.har"}}}"#,
        )
        .unwrap();
    let msg = pget["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(msg.contains("trace.har"));
    assert!(msg.contains("json_path"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_v10_streamable_http_session_origin_and_delete() {
    let dir = temp_store_dir("v10-http");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let dir_clone = dir.clone();
    let srv_thread = std::thread::spawn(move || {
        let store = PageStore::open(&dir_clone).unwrap();
        let mut server = McpServer::new(store, false);
        for _ in 0..4 {
            let (stream, _) = listener.accept().unwrap();
            let _ = handle_connection(stream, &mut server, Some("tok123"));
        }
    });

    let send_raw = |req: &str| -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    };

    // 1. Cross-origin DNS-rebinding attack rejected with 403
    let evil = send_raw(
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://attacker.example\r\nAuthorization: Bearer tok123\r\n\r\n",
    );
    assert!(evil.starts_with("HTTP/1.1 403 Forbidden"), "{evil}");

    // 2. Loopback Origin allowed
    let ok_local = send_raw(
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://localhost:6274\r\nAuthorization: Bearer tok123\r\n\r\n",
    );
    assert!(ok_local.starts_with("HTTP/1.1 200 OK"), "{ok_local}");

    // 3. POST /mcp initialize emits Mcp-Session-Id header
    let init_body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
    let init_req = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer tok123\r\nContent-Length: {}\r\n\r\n{init_body}",
        init_body.len()
    );
    let init_resp = send_raw(&init_req);
    assert!(init_resp.starts_with("HTTP/1.1 200 OK"), "{init_resp}");
    let sid = init_resp
        .lines()
        .find_map(|l| l.strip_prefix("Mcp-Session-Id: "))
        .expect("Mcp-Session-Id header")
        .trim()
        .to_string();
    assert_eq!(sid.len(), 32);

    // 4. DELETE /mcp terminates session with 204
    let del_req = format!(
        "DELETE /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer tok123\r\nMcp-Session-Id: {sid}\r\n\r\n"
    );
    let del_resp = send_raw(&del_req);
    assert!(
        del_resp.starts_with("HTTP/1.1 204 No Content"),
        "{del_resp}"
    );

    srv_thread.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_v10_secret_redaction_engine_and_har_url_masking() {
    let sample = concat!(
        "Authorization: Bearer super_secret_token_99999\n",
        "Authorization: Bearer super_secret_token_99999\n",
        "aws=AKIAIOSFODNN7EXAMPLE\n",
        "gh=ghp_1234567890abcdef1234567890abcdef1234\n",
        "db=postgres://admin:UltraSecretPass!@db.internal:5432/prod\n",
        "jwt=eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U\n",
        "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEF\n-----END PRIVATE KEY-----\n"
    );
    let rep = ctxpage_mcp::redact::redact_text(sample);
    assert!(rep.redactions >= 7, "redactions={}", rep.redactions);
    assert!(!rep.text.contains("super_secret_token_99999"));
    assert!(!rep.text.contains("AKIAIOSFODNN7EXAMPLE"));
    assert!(!rep.text.contains("ghp_1234567890abcdef"));
    assert!(!rep.text.contains("UltraSecretPass!"));
    assert!(!rep.text.contains("MIIEvQIBADAN"));
    // Deterministic correlation: both identical Bearer lines share the exact same tag
    let lines: Vec<&str> = rep.text.lines().collect();
    assert_eq!(lines[0], lines[1]);
    assert!(lines[0].contains("[REDACTED:AUTH_HEADER:"));
    assert!(
        rep.text
            .contains("postgres://admin:[REDACTED:URL_PASSWORD:")
    );

    // Ingest with redact=true ensures secrets never reach disk
    let dir = temp_store_dir("v10-redact");
    let mut store = PageStore::open(&dir).unwrap();
    let ing = store
        .ingest_with_options(
            sample,
            "prod.log",
            Some("log"),
            &ctxpage_mcp::store::IngestOptions {
                tags: &[],
                redact: true,
            },
        )
        .unwrap();
    assert!(ing.redacted_secrets >= 7);
    let stored = store.load_raw(&ing.page.id).unwrap();
    assert!(!stored.contains("super_secret_token_99999"));
    assert!(!stored.contains("UltraSecretPass!"));

    // HAR summary includes p50/p95/p99 latency, MIME breakdown, and automatic URL query masking
    let har = json!({
        "log": {
            "version": "1.2",
            "entries": [
                {
                    "time": 25.0,
                    "request": { "method": "GET", "url": "https://api.example.com/v1/me?access_token=topsecret123" },
                    "response": { "status": 200, "content": { "size": 500, "mimeType": "application/json", "text": "{\"ok\":true}" } }
                },
                {
                    "time": 420.0,
                    "request": { "method": "GET", "url": "https://api.example.com/v1/fail?api_key=leakme999" },
                    "response": { "status": 500, "content": { "size": 120, "mimeType": "text/html", "text": "err" } }
                }
            ]
        }
    })
    .to_string();
    let har_ing = store.ingest(&har, "trace.har", None).unwrap();
    assert!(har_ing.page.summary.contains("Latency: p50="));
    assert!(har_ing.page.summary.contains("Transfer by type:"));
    assert!(!har_ing.page.summary.contains("topsecret123"));
    assert!(!har_ing.page.summary.contains("leakme999"));
    assert!(har_ing.page.summary.contains("[REDACTED:"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_v10_bm25_plus_rich_queries_tags_and_read_grep() {
    let dir = temp_store_dir("v10-search");
    let mut store = PageStore::open(&dir).unwrap();

    let log_prod = concat!(
        "2026-12-08T10:00:00Z INFO healthcheck ok authentication succeeded\n",
        "2026-12-08T10:00:01Z ERROR upstream connection refused during authorization\n",
        "2026-12-08T10:00:02Z WARN connection reset without refused marker\n"
    );
    let log_dev = "2026-12-08T10:00:00Z ERROR connection refused in dev sandbox\n";

    let p_prod = store
        .ingest_with_options(
            log_prod,
            "prod.log",
            Some("log"),
            &ctxpage_mcp::store::IngestOptions {
                tags: &["Prod".to_string(), "checkout".to_string()],
                redact: false,
            },
        )
        .unwrap();
    let _p_dev = store
        .ingest_with_options(
            log_dev,
            "dev.log",
            Some("log"),
            &ctxpage_mcp::store::IngestOptions {
                tags: &["dev".to_string()],
                redact: false,
            },
        )
        .unwrap();

    // Tag filter restricts search to prod only
    let tagged = store
        .search_with_options(
            "\"connection refused\"",
            &ctxpage_mcp::store::SearchOptions {
                tag: Some("prod"),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(tagged.len(), 1);
    assert_eq!(tagged[0].page_id, p_prod.page.id);
    assert!(tagged[0].snippet.contains("connection refused"));

    // Negation `-healthcheck` excludes the prod chunk (which contains healthcheck) and keeps dev
    let negated = store
        .search_with_options(
            "\"connection refused\" -healthcheck",
            &ctxpage_mcp::store::SearchOptions::default(),
        )
        .unwrap();
    assert_eq!(negated.len(), 1);
    assert_eq!(negated[0].label, "dev.log");

    // Prefix wildcard `auth*` matches authentication/authorization
    let prefix_hits = store
        .search_with_options(
            "auth*",
            &ctxpage_mcp::store::SearchOptions {
                page_id: Some(&p_prod.page.id),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!prefix_hits.is_empty());

    // page_read with grep returns only matching numbered lines
    let grepped = store
        .read_page(
            &p_prod.page.id,
            &ReadOptions {
                grep: Some("ERROR|WARN"),
                max_tokens: 500,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(grepped.content.contains("2: 2026-12-08T10:00:01Z ERROR"));
    assert!(grepped.content.contains("3: 2026-12-08T10:00:02Z WARN"));
    assert!(!grepped.content.contains("healthcheck"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_v10_store_fsck_integrity_and_repair() {
    let dir = temp_store_dir("v10-fsck");
    let mut store = PageStore::open(&dir).unwrap();
    let p1 = store.ingest("line one valid\n", "ok.txt", None).unwrap();
    let p2 = store.ingest("line two broken\n", "bad.txt", None).unwrap();

    // Clean store passes fsck
    let ok_rep = store.fsck(false).unwrap();
    assert!(ok_rep.is_healthy());
    assert_eq!(ok_rep.ok_pages, 2);

    // Corrupt p1's index, corrupt p2's payload, and drop an orphan file
    std::fs::write(
        dir.join("pages").join(format!("{}.idx.zlib", p1.page.id)),
        b"corrupt",
    )
    .unwrap();
    std::fs::write(
        dir.join("pages").join(format!("{}.zlib", p2.page.id)),
        b"tampered",
    )
    .unwrap();
    std::fs::write(dir.join("pages").join("orphan.tmp"), b"leftover").unwrap();

    let bad_rep = store.fsck(false).unwrap();
    assert!(!bad_rep.is_healthy());
    assert_eq!(bad_rep.missing_or_corrupt_indices, vec![p1.page.id.clone()]);
    assert_eq!(bad_rep.sha256_mismatches, vec![p2.page.id.clone()]);
    assert_eq!(bad_rep.orphan_files, vec!["orphan.tmp".to_string()]);

    // Repair rebuilds p1 index, drops p2 broken manifest entry, and deletes orphan
    let fixed = store.fsck(true).unwrap();
    assert_eq!(fixed.repaired_indices, 1);
    assert_eq!(fixed.removed_broken_pages, 1);
    assert_eq!(fixed.removed_orphans, 1);

    let after = store.fsck(false).unwrap();
    assert!(after.is_healthy());
    assert_eq!(after.checked_pages, 1);
    assert_eq!(after.ok_pages, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_v10_parquet_logical_type_pdf_ascii85_and_new_agents() {
    let dir = temp_store_dir("v10-inspect");
    let fixture = temp_store_dir("v10-fixture");
    std::fs::create_dir_all(&fixture).unwrap();

    // 1. PDF with /Filter /ASCIIHexDecode and /Filter [/ASCII85Decode /FlateDecode]
    let hex_stream = "4254202F463120313220546620284865782050616765204F4B2920546A204554>";
    let p2_plain = b"BT /F1 12 Tf (ASCII85 Flate Chain OK) Tj ET";
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(p2_plain).unwrap();
    let p2_zlib = enc.finish().unwrap();
    // Pure-Rust ASCII85 encoder for test fixture
    let mut a85 = String::new();
    for chunk in p2_zlib.chunks(4) {
        let mut buf = [0u8; 4];
        buf[..chunk.len()].copy_from_slice(chunk);
        let mut v = u32::from_be_bytes(buf);
        let mut digits = [0u8; 5];
        for d in (0..5).rev() {
            digits[d] = (v % 85) as u8 + b'!';
            v /= 85;
        }
        let emit = if chunk.len() == 4 { 5 } else { chunk.len() + 1 };
        for &ch in &digits[..emit] {
            a85.push(ch as char);
        }
    }
    a85.push_str("~>");

    let pdf = format!(
        "%PDF-1.7\n1 0 obj\n<< /Type /Page /Contents 2 0 R >>\nendobj\n2 0 obj\n<< /Filter /ASCIIHexDecode /Length {} >>\nstream\n{hex_stream}\nendstream\nendobj\n3 0 obj\n<< /Type /Page /Contents 4 0 R >>\nendobj\n4 0 obj\n<< /Filter [/ASCII85Decode /FlateDecode] /Length {} >>\nstream\n{a85}\nendstream\nendobj\n%%EOF\n",
        hex_stream.len(),
        a85.len()
    );
    let pdf_path = fixture.join("filters.pdf");
    std::fs::write(&pdf_path, pdf.as_bytes()).unwrap();

    let mut store = PageStore::open(&dir).unwrap();
    let pdf_ing = store.ingest_file(&pdf_path, None, None).unwrap();
    let pdf_raw = store.load_raw(&pdf_ing.page.id).unwrap();
    assert!(pdf_raw.contains("Hex Page OK"), "{pdf_raw}");
    assert!(pdf_raw.contains("ASCII85 Flate Chain OK"), "{pdf_raw}");

    // 2. Setup & doctor for Windsurf and VS Code
    let home = temp_store_dir("v10-agents-home");
    std::fs::create_dir_all(home.join(".codeium").join("windsurf")).unwrap();
    std::fs::create_dir_all(home.join(".vscode")).unwrap();

    let reports = run_setup(&SetupOptions {
        home: home.clone(),
        binary_path: "/usr/local/bin/ctxpage-mcp".to_string(),
        agents: vec![AgentKind::Windsurf, AgentKind::VsCode],
        allow_exec: false,
        with_hooks: false,
        dry_run: false,
        remove: false,
        no_backup: false,
    })
    .unwrap();
    assert_eq!(reports.len(), 2);

    let ws_cfg: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".codeium/windsurf/mcp_config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        ws_cfg["mcpServers"]["ctxpage"]["command"],
        "/usr/local/bin/ctxpage-mcp"
    );

    let vs_cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".vscode/mcp.json")).unwrap())
            .unwrap();
    assert_eq!(vs_cfg["servers"]["ctxpage"]["type"], "stdio");
    assert_eq!(
        vs_cfg["servers"]["ctxpage"]["command"],
        "/usr/local/bin/ctxpage-mcp"
    );

    let doc = run_doctor(&home, &dir, "/usr/local/bin/ctxpage-mcp");
    assert!(
        doc.iter()
            .any(|c| c.name == "Windsurf" && c.ok && c.detail.contains("registered"))
    );
    assert!(
        doc.iter()
            .any(|c| c.name == "VS Code" && c.ok && c.detail.contains("registered"))
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&fixture);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn test_setup_hermes_antigravity_yaml_merge_jsonc_and_detection() {
    let home = temp_store_dir("setup-universal-home");
    let data_dir = home.join(".ctxpage");
    std::fs::create_dir_all(home.join(".hermes")).unwrap();
    std::fs::create_dir_all(home.join(".gemini").join("config")).unwrap();
    std::fs::create_dir_all(home.join(".openclaw")).unwrap();
    std::fs::create_dir_all(home.join(".config").join("zed")).unwrap();
    let goose_cfg_path = AgentKind::Goose.config_path(&home);
    std::fs::create_dir_all(goose_cfg_path.parent().unwrap()).unwrap();

    // 1. Pre-populate Hermes YAML with existing mcp_servers + other top-level sections
    let hermes_path = home.join(".hermes/config.yaml");
    std::fs::write(
        &hermes_path,
        "model: anthropic/claude-sonnet-4\nmcp_servers:\n  filesystem:\n    command: \"npx\"\n    args: [\"-y\", \"@modelcontextprotocol/server-filesystem\", \"/tmp\"]\n\nterminal:\n  backend: local\n",
    )
    .unwrap();

    // 2. Pre-populate Goose YAML with inline empty map `extensions: {}`
    std::fs::write(
        &goose_cfg_path,
        "GOOSE_PROVIDER: anthropic\nextensions: {}\n",
    )
    .unwrap();

    // 3. Pre-populate OpenClaw & Zed with JSONC comments, trailing commas, and UTF-8 strings
    std::fs::write(
        home.join(".openclaw/openclaw.json"),
        "// OpenClaw JSON5 config\n{\n  \"note\": \"Catatan: ✅\",\n  \"mcp\": {\n    \"servers\": {\n      \"existing\": { \"command\": \"foo\", \"args\": [], },\n    },\n  },\n}\n",
    )
    .unwrap();
    std::fs::write(
        home.join(".config/zed/settings.json"),
        "/* Zed settings */\n{\n  \"theme\": \"One Dark\",\n  \"context_servers\": {\n    \"linear\": { \"command\": \"linear-mcp\", \"args\": [], },\n  },\n}\n",
    )
    .unwrap();

    // 4. Auto-detect should detect Hermes, Antigravity (NOT Gemini CLI), OpenClaw, Zed, Goose
    let auto_reports = run_setup(&SetupOptions {
        home: home.clone(),
        binary_path: "/usr/local/bin/ctxpage-mcp".to_string(),
        agents: vec![],
        allow_exec: true,
        with_hooks: false,
        dry_run: false,
        remove: false,
        no_backup: false,
    })
    .unwrap();
    let auto_agents: Vec<AgentKind> = auto_reports.iter().map(|r| r.agent).collect();
    assert!(auto_agents.contains(&AgentKind::Hermes), "{auto_agents:?}");
    assert!(
        auto_agents.contains(&AgentKind::Antigravity),
        "{auto_agents:?}"
    );
    assert!(
        !auto_agents.contains(&AgentKind::Gemini),
        "Gemini CLI must not false-trigger when only ~/.gemini/config exists: {auto_agents:?}"
    );
    assert!(
        auto_agents.contains(&AgentKind::OpenClaw),
        "{auto_agents:?}"
    );
    assert!(auto_agents.contains(&AgentKind::Zed), "{auto_agents:?}");
    assert!(auto_agents.contains(&AgentKind::Goose), "{auto_agents:?}");

    // 5. Verify Hermes YAML preserved filesystem + terminal, single mcp_servers: header, and skill
    let hermes_after = std::fs::read_to_string(&hermes_path).unwrap();
    assert_eq!(
        hermes_after.matches("mcp_servers:").count(),
        1,
        "{hermes_after}"
    );
    assert!(hermes_after.contains("filesystem:"), "{hermes_after}");
    assert!(hermes_after.contains("ctxpage:"), "{hermes_after}");
    assert!(
        hermes_after.contains("args: [\"--allow-exec\"]"),
        "{hermes_after}"
    );
    assert!(
        hermes_after.contains("terminal:\n  backend: local"),
        "{hermes_after}"
    );
    assert!(home.join(".hermes/skills/ctxpage-mcp/SKILL.md").exists());

    // Idempotent re-run must not duplicate ctxpage
    run_setup(&SetupOptions {
        home: home.clone(),
        binary_path: "/usr/local/bin/ctxpage-mcp".to_string(),
        agents: vec![AgentKind::Hermes],
        allow_exec: false,
        with_hooks: false,
        dry_run: false,
        remove: false,
        no_backup: false,
    })
    .unwrap();
    let hermes_rerun = std::fs::read_to_string(&hermes_path).unwrap();
    assert_eq!(
        hermes_rerun.matches("ctxpage:").count(),
        1,
        "{hermes_rerun}"
    );
    assert!(hermes_rerun.contains("args: []"), "{hermes_rerun}");

    // 6. Verify Goose YAML expanded `extensions: {}` and preserved GOOSE_PROVIDER
    let goose_after = std::fs::read_to_string(&goose_cfg_path).unwrap();
    assert!(
        goose_after.contains("GOOSE_PROVIDER: anthropic"),
        "{goose_after}"
    );
    assert!(
        goose_after.contains("cmd: \"/usr/local/bin/ctxpage-mcp\""),
        "{goose_after}"
    );
    assert!(goose_after.contains("type: \"stdio\""), "{goose_after}");

    // 7. Verify Antigravity JSON (no `type` field) + skill
    let agy_cfg: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".gemini/config/mcp_config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        agy_cfg["mcpServers"]["ctxpage"]["command"],
        "/usr/local/bin/ctxpage-mcp"
    );
    assert!(agy_cfg["mcpServers"]["ctxpage"].get("type").is_none());
    assert!(
        home.join(".gemini/config/skills/ctxpage-mcp/SKILL.md")
            .exists()
    );

    // 8. Verify OpenClaw & Zed preserved existing entries and UTF-8 strings
    let openclaw_cfg: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".openclaw/openclaw.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(openclaw_cfg["note"], "Catatan: ✅");
    assert_eq!(openclaw_cfg["mcp"]["servers"]["existing"]["command"], "foo");
    assert_eq!(
        openclaw_cfg["mcp"]["servers"]["ctxpage"]["command"],
        "/usr/local/bin/ctxpage-mcp"
    );

    let zed_cfg: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".config/zed/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        zed_cfg["context_servers"]["linear"]["command"],
        "linear-mcp"
    );
    assert_eq!(
        zed_cfg["context_servers"]["ctxpage"]["command"],
        "/usr/local/bin/ctxpage-mcp"
    );
    assert!(zed_cfg["context_servers"]["ctxpage"]["env"].is_object());

    // 9. Remove Hermes & Goose preserves existing Hermes filesystem server and restores Goose {}
    run_setup(&SetupOptions {
        home: home.clone(),
        binary_path: "/usr/local/bin/ctxpage-mcp".to_string(),
        agents: vec![AgentKind::Hermes, AgentKind::Goose],
        allow_exec: false,
        with_hooks: false,
        dry_run: false,
        remove: true,
        no_backup: false,
    })
    .unwrap();
    let hermes_removed = std::fs::read_to_string(&hermes_path).unwrap();
    assert!(hermes_removed.contains("filesystem:"), "{hermes_removed}");
    assert!(!hermes_removed.contains("ctxpage:"), "{hermes_removed}");
    let goose_removed = std::fs::read_to_string(&goose_cfg_path).unwrap();
    assert!(goose_removed.contains("extensions: {}"), "{goose_removed}");
    assert!(!goose_removed.contains("ctxpage:"), "{goose_removed}");

    // 10. Aliases & generic snippet output
    assert_eq!(AgentKind::parse("agy").unwrap(), AgentKind::Antigravity);
    assert_eq!(AgentKind::parse("hermes-agent").unwrap(), AgentKind::Hermes);
    assert_eq!(AgentKind::parse("droid").unwrap(), AgentKind::Factory);
    assert_eq!(AgentKind::parse("roo-code").unwrap(), AgentKind::Roo);
    assert_eq!(AgentKind::parse("qwen-code").unwrap(), AgentKind::Qwen);
    let snippets = ctxpage_mcp::setup::render_generic_snippets("/usr/local/bin/ctxpage-mcp", false);
    assert!(snippets.contains("\"mcpServers\""));
    assert!(snippets.contains("mcp_servers:\n  ctxpage:\n    command:"));
    assert!(snippets.contains("[mcp_servers.ctxpage]"));

    let _ = run_doctor(&home, &data_dir, "/usr/local/bin/ctxpage-mcp");
    let _ = std::fs::remove_dir_all(&home);
}
