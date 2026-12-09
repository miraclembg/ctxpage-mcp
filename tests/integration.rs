use ctxpage_mcp::analyzer::{detect_format, estimate_tokens, html_to_markdown, query_json_path};
use ctxpage_mcp::bench::{run_1m_benchmark, run_path_benchmark};
use ctxpage_mcp::hook::process_hook_input;
use ctxpage_mcp::http::handle_connection;
use ctxpage_mcp::index::{Bm25Index, tokenize_terms};
use ctxpage_mcp::mcp::McpServer;
use ctxpage_mcp::setup::{AgentKind, SetupOptions, run_doctor, run_setup};
use ctxpage_mcp::store::{GcOptions, PageStore, ReadOptions, StoreLimits, parse_duration_spec};
use ctxpage_mcp::types::FormatKind;
use flate2::Compression;
use flate2::write::GzEncoder;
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
    assert_eq!(reports.len(), 5);
    assert!(fake_home.join(".claude.json").exists());
    assert!(fake_home.join(".claude/settings.json").exists());
    assert!(fake_home.join(".cursor/mcp.json").exists());
    assert!(fake_home.join(".gemini/settings.json").exists());
    assert!(fake_home.join(".codex/config.toml").exists());
    assert!(fake_home.join(".config/opencode/opencode.json").exists());
    assert!(
        fake_home
            .join(".claude/skills/ctxpage-mcp/SKILL.md")
            .exists()
    );
    let claude_settings = std::fs::read_to_string(fake_home.join(".claude/settings.json")).unwrap();
    assert!(claude_settings.contains("PostToolUse"));
    assert!(claude_settings.contains("ctxpage-mcp hook"));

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
