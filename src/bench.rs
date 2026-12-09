use crate::store::PageStore;
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct BenchRow {
    pub workload: &'static str,
    pub raw_tokens: usize,
    pub delivered_tokens: usize,
    pub reduction_pct: f64,
    pub ingest_ms: f64,
    pub query_ms: f64,
    pub compression_ratio: f64,
    pub needle_recalled: bool,
}

/// Run a reproducible 1M+ token benchmark suite (logs + JSON + code) measuring latency, compression, token reduction, and exact needle recall.
pub fn run_1m_benchmark(store_dir: &Path) -> Result<Vec<BenchRow>, String> {
    let mut store = PageStore::open(store_dir)?;
    let _ = store.clear_all();
    let mut rows = Vec::new();

    // 1. ~1,000,000-token production server log with a single rare fatal needle buried at line 31,415
    let needle_log_code = "ERR_QUANTUM_DEADLOCK_9941";
    let mut log_buf = String::with_capacity(4_500_000);
    for i in 1..=52_000 {
        if i == 31_415 {
            log_buf.push_str(&format!(
                "2026-12-08T14:22:09.112Z ERROR [shard-7] code={needle_log_code} payment_tx=tx_88219a deadlock on lock_id=44102 retry_exhausted\n"
            ));
        } else if i % 250 == 0 {
            log_buf.push_str(&format!(
                "2026-12-08T14:20:{:02}.{:03}Z WARN  [cache] eviction triggered key_count={} mem_mb={}\n",
                i % 60,
                i % 1000,
                10_000 + i,
                512 + (i % 64)
            ));
        } else {
            log_buf.push_str(&format!(
                "2026-12-08T14:20:{:02}.{:03}Z INFO  [http] 10.0.{}.{}:443 GET /api/v2/items/{} status=200 latency={}ms req_id=550e8400-e29b-41d4-a716-{:012x}\n",
                i % 60,
                i % 1000,
                (i / 255) % 255,
                i % 255,
                i,
                3 + (i % 45),
                i
            ));
        }
    }

    let t0 = Instant::now();
    let ing_log = store.ingest(&log_buf, "prod-cluster.log", Some("log"))?;
    let ingest_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let hits = store.search(needle_log_code, Some(&ing_log.page.id), "bm25", 3, 2)?;
    let query_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let delivered_log = ing_log.summary_tokens
        + hits
            .iter()
            .map(|h| crate::analyzer::estimate_tokens(&h.snippet))
            .sum::<usize>();
    let recalled_log = hits.iter().any(|h| {
        h.snippet.contains(needle_log_code) && h.start_line <= 31_415 && h.end_line >= 31_415
    });

    rows.push(BenchRow {
        workload: "Synthetic server log (52K lines)",
        raw_tokens: ing_log.page.raw_tokens,
        delivered_tokens: delivered_log,
        reduction_pct: crate::store::compute_reduction_pct(ing_log.page.raw_tokens, delivered_log),
        ingest_ms,
        query_ms,
        compression_ratio: ing_log.page.raw_bytes as f64
            / ing_log.page.compressed_bytes.max(1) as f64,
        needle_recalled: recalled_log,
    });

    // 2. Large synthetic JSON API payload with buried anomaly at index 4,210
    let needle_json = "SECRET_ANOMALY_TOKEN_7721";
    let mut json_buf = String::with_capacity(1_200_000);
    json_buf.push_str("{\"service\":\"orders\",\"items\":[");
    for i in 0..6_000 {
        if i > 0 {
            json_buf.push(',');
        }
        let status = if i == 4_210 { needle_json } else { "ok" };
        json_buf.push_str(&format!(
            "{{\"id\":{i},\"region\":\"ap-southeast-1\",\"status\":\"{status}\",\"amount_cents\":{},\"tags\":[\"retail\",\"verified\",\"cpu\"]}}",
            1500 + i
        ));
    }
    json_buf.push_str("]}");

    let t0 = Instant::now();
    let ing_json = store.ingest(&json_buf, "orders-dump.json", Some("json"))?;
    let ingest_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let slice = store.read_slice(
        &ing_json.page.id,
        None,
        None,
        Some("items[4210]"),
        false,
        500,
    )?;
    let query_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let delivered_json = ing_json.summary_tokens + slice.delivered_tokens;
    let recalled_json = slice.content.contains(needle_json);

    rows.push(BenchRow {
        workload: "Synthetic JSON dump (6K objects)",
        raw_tokens: ing_json.page.raw_tokens,
        delivered_tokens: delivered_json,
        reduction_pct: crate::store::compute_reduction_pct(
            ing_json.page.raw_tokens,
            delivered_json,
        ),
        ingest_ms,
        query_ms,
        compression_ratio: ing_json.page.raw_bytes as f64
            / ing_json.page.compressed_bytes.max(1) as f64,
        needle_recalled: recalled_json,
    });

    // 3. Large synthetic Rust source bundle with target function at index 912
    let needle_fn = "reconcile_merkle_checkpoint_delta";
    let mut code_buf = String::with_capacity(900_000);
    for i in 0..1_200 {
        if i == 912 {
            code_buf.push_str(&format!(
                "pub fn {needle_fn}(epoch: u64, root_hash: &str) -> Result<u64, String> {{\n    // Critical consensus check\n    if root_hash.is_empty() {{ return Err(\"empty_root\".into()); }}\n    Ok(epoch + 1)\n}}\n\n"
            ));
        } else {
            code_buf.push_str(&format!(
                "pub fn handle_worker_job_{i}(input: &str, retry: usize) -> usize {{\n    let mut acc = retry;\n    for b in input.as_bytes() {{ acc = acc.wrapping_add(*b as usize); }}\n    acc ^ {i}\n}}\n\n"
            ));
        }
    }

    let t0 = Instant::now();
    let ing_code = store.ingest(&code_buf, "monorepo-bundle.rs", Some("code"))?;
    let ingest_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let code_hits = store.search(
        "merkle checkpoint root_hash",
        Some(&ing_code.page.id),
        "bm25",
        3,
        3,
    )?;
    let query_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let delivered_code = ing_code.summary_tokens
        + code_hits
            .iter()
            .map(|h| crate::analyzer::estimate_tokens(&h.snippet))
            .sum::<usize>();
    let recalled_code = code_hits.iter().any(|h| h.snippet.contains(needle_fn));

    rows.push(BenchRow {
        workload: "Synthetic Rust source (1.2K fns)",
        raw_tokens: ing_code.page.raw_tokens,
        delivered_tokens: delivered_code,
        reduction_pct: crate::store::compute_reduction_pct(
            ing_code.page.raw_tokens,
            delivered_code,
        ),
        ingest_ms,
        query_ms,
        compression_ratio: ing_code.page.raw_bytes as f64
            / ing_code.page.compressed_bytes.max(1) as f64,
        needle_recalled: recalled_code,
    });

    // 4. Synthetic HTML DOM snapshot with inline scripts/styles/SVGs and buried migration header
    let needle_html = "MIGRATION_KEY_V2_ZERO_DOWNTIME";
    let mut html_buf = String::with_capacity(900_000);
    html_buf.push_str("<!DOCTYPE html><html><head><title>Cloud API Reference</title>");
    for i in 0..80 {
        html_buf.push_str(&format!(
            "<style>.nav-item-{i}{{display:flex;padding:12px;margin:4px;background:#fff;}}</style>\n"
        ));
        html_buf.push_str(&format!(
            "<script>window.__telemetry_{i}={{session:'abc{i}',flags:[1,2,3,4,5,6,7,8,9]}};</script>\n"
        ));
    }
    html_buf.push_str("</head><body><main><h1>Cloud API v2 Documentation</h1>\n");
    for i in 0..600 {
        html_buf.push_str(&format!(
            "<div class=\"card\" data-idx=\"{i}\"><svg viewBox=\"0 0 24 24\"><path d=\"M0 0 L24 24 Z\"/></svg><p>Endpoint group {i} standard pagination behavior.</p></div>\n"
        ));
        if i == 412 {
            html_buf.push_str(&format!(
                "<section><h2>Zero-Downtime Migration</h2><p>Set header <code>{needle_html}</code> during cutover.</p></section>\n"
            ));
        }
    }
    html_buf.push_str("</main></body></html>\n");

    let t0 = Instant::now();
    let ing_html = store.ingest(&html_buf, "api-docs.html", Some("html"))?;
    let ingest_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let html_hits = store.search(needle_html, Some(&ing_html.page.id), "bm25", 2, 1)?;
    let query_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let delivered_html = ing_html.summary_tokens
        + html_hits
            .iter()
            .map(|h| crate::analyzer::estimate_tokens(&h.snippet))
            .sum::<usize>();
    let recalled_html = html_hits.iter().any(|h| h.snippet.contains(needle_html));

    rows.push(BenchRow {
        workload: "Synthetic HTML DOM (600 cards + scripts)",
        raw_tokens: ing_html.page.raw_tokens,
        delivered_tokens: delivered_html,
        reduction_pct: crate::store::compute_reduction_pct(
            ing_html.page.raw_tokens,
            delivered_html,
        ),
        ingest_ms,
        query_ms,
        compression_ratio: ing_html.page.raw_bytes as f64
            / ing_html.page.compressed_bytes.max(1) as f64,
        needle_recalled: recalled_html,
    });

    Ok(rows)
}
