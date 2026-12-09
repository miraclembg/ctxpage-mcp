use crate::analyzer::estimate_tokens;
use crate::index::tokenize_terms;
use crate::store::PageStore;
use crate::types::FormatKind;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "dist",
    "build",
    "__pycache__",
    ".ctxpage",
];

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

#[derive(Debug, Clone)]
pub struct RealBenchRow {
    pub path: String,
    pub format: FormatKind,
    pub raw_bytes: usize,
    pub disk_bytes: usize,
    pub raw_tokens: usize,
    pub delivered_tokens: usize,
    pub reduction_pct: f64,
    pub ingest_ms: f64,
    pub query_ms: f64,
    pub compression_ratio: f64,
    pub query_used: String,
    pub hits: usize,
}

#[derive(Debug, Clone)]
pub struct RealBenchReport {
    pub rows: Vec<RealBenchRow>,
    pub skipped_files: usize,
    pub total_raw_bytes: usize,
    pub total_disk_bytes: usize,
    pub total_raw_tokens: usize,
    pub total_delivered_tokens: usize,
    pub total_reduction_pct: f64,
    pub total_ingest_ms: f64,
    pub total_query_ms: f64,
    pub total_compression_ratio: f64,
}

/// Run a reproducible 1M+ token synthetic benchmark suite (logs + JSON + code + HTML)
/// measuring latency, total on-disk compression (`.zlib` + `.idx.zlib`), token reduction,
/// and exact needle recall.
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
            .map(|h| estimate_tokens(&h.snippet))
            .sum::<usize>();
    let recalled_log = hits.iter().any(|h| {
        h.snippet.contains(needle_log_code) && h.start_line <= 31_415 && h.end_line >= 31_415
    });
    let log_disk = store.page_disk_bytes(&ing_log.page.id).max(1) as f64;

    rows.push(BenchRow {
        workload: "Synthetic server log (52K lines)",
        raw_tokens: ing_log.page.raw_tokens,
        delivered_tokens: delivered_log,
        reduction_pct: crate::store::compute_reduction_pct(ing_log.page.raw_tokens, delivered_log),
        ingest_ms,
        query_ms,
        compression_ratio: ing_log.page.raw_bytes as f64 / log_disk,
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
    let json_disk = store.page_disk_bytes(&ing_json.page.id).max(1) as f64;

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
        compression_ratio: ing_json.page.raw_bytes as f64 / json_disk,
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
            .map(|h| estimate_tokens(&h.snippet))
            .sum::<usize>();
    let recalled_code = code_hits.iter().any(|h| h.snippet.contains(needle_fn));
    let code_disk = store.page_disk_bytes(&ing_code.page.id).max(1) as f64;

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
        compression_ratio: ing_code.page.raw_bytes as f64 / code_disk,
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
            .map(|h| estimate_tokens(&h.snippet))
            .sum::<usize>();
    let recalled_html = html_hits.iter().any(|h| h.snippet.contains(needle_html));
    let html_disk = store.page_disk_bytes(&ing_html.page.id).max(1) as f64;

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
        compression_ratio: ing_html.page.raw_bytes as f64 / html_disk,
        needle_recalled: recalled_html,
    });

    Ok(rows)
}

/// Benchmark a real file or directory (logs, JSON, HTML, source code, etc.) with honest
/// measurements: raw vs. delivered tokens, signed reduction %, ingest ms, query ms, and
/// total on-disk compression ratio (`.zlib` + `.idx.zlib`).
pub fn run_path_benchmark(
    target: &Path,
    store_dir: &Path,
    custom_query: Option<&str>,
) -> Result<RealBenchReport, String> {
    if !target.exists() {
        return Err(format!(
            "Benchmark path does not exist: {}",
            target.display()
        ));
    }

    let mut files = Vec::new();
    let mut skipped_files = 0usize;
    if target.is_file() {
        files.push(target.to_path_buf());
    } else if target.is_dir() {
        collect_files_recursive(target, &mut files)?;
        files.sort();
    } else {
        return Err(format!(
            "Benchmark path is neither a file nor a directory: {}",
            target.display()
        ));
    }

    let mut store = PageStore::open(store_dir)?;
    let _ = store.clear_all();

    let mut rows = Vec::new();
    let mut seen_page_ids: HashSet<String> = HashSet::new();
    let mut total_raw_bytes = 0usize;
    let mut total_disk_bytes = 0usize;
    let mut total_raw_tokens = 0usize;
    let mut total_delivered_tokens = 0usize;
    let mut total_ingest_ms = 0.0_f64;
    let mut total_query_ms = 0.0_f64;

    for file_path in files {
        let Ok(bytes) = fs::read(&file_path) else {
            skipped_files += 1;
            continue;
        };
        if bytes.is_empty() || bytes.contains(&0) {
            skipped_files += 1;
            continue;
        }
        let Ok(content) = String::from_utf8(bytes) else {
            skipped_files += 1;
            continue;
        };
        if content.trim().is_empty() {
            skipped_files += 1;
            continue;
        }

        let display_path = if target.is_dir() {
            file_path
                .strip_prefix(target)
                .unwrap_or(&file_path)
                .to_string_lossy()
                .replace('\\', "/")
        } else {
            file_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| file_path.display().to_string())
        };

        let t0 = Instant::now();
        let ing = store.ingest(&content, &display_path, None)?;
        let ingest_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let query_used = custom_query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| pick_representative_query(&content));

        let t1 = Instant::now();
        let hits = if query_used.is_empty() {
            Vec::new()
        } else {
            store.search(&query_used, Some(&ing.page.id), "bm25", 3, 2)?
        };
        let query_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let delivered_tokens = ing.summary_tokens
            + hits
                .iter()
                .map(|h| estimate_tokens(&h.snippet))
                .sum::<usize>();
        let reduction_pct = compute_signed_reduction_pct(ing.page.raw_tokens, delivered_tokens);
        let disk_bytes = store.page_disk_bytes(&ing.page.id) as usize;
        let compression_ratio = ing.page.raw_bytes as f64 / disk_bytes.max(1) as f64;

        total_raw_bytes += ing.page.raw_bytes;
        if seen_page_ids.insert(ing.page.id.clone()) {
            total_disk_bytes += disk_bytes;
        }
        total_raw_tokens += ing.page.raw_tokens;
        total_delivered_tokens += delivered_tokens;
        total_ingest_ms += ingest_ms;
        total_query_ms += query_ms;

        rows.push(RealBenchRow {
            path: display_path,
            format: ing.page.format,
            raw_bytes: ing.page.raw_bytes,
            disk_bytes,
            raw_tokens: ing.page.raw_tokens,
            delivered_tokens,
            reduction_pct,
            ingest_ms,
            query_ms,
            compression_ratio,
            query_used,
            hits: hits.len(),
        });
    }

    if rows.is_empty() {
        return Err(format!(
            "No readable UTF-8 text files found under {}",
            target.display()
        ));
    }

    let total_reduction_pct =
        compute_signed_reduction_pct(total_raw_tokens, total_delivered_tokens);
    let total_compression_ratio = total_raw_bytes as f64 / total_disk_bytes.max(1) as f64;

    Ok(RealBenchReport {
        rows,
        skipped_files,
        total_raw_bytes,
        total_disk_bytes,
        total_raw_tokens,
        total_delivered_tokens,
        total_reduction_pct,
        total_ingest_ms,
        total_query_ms,
        total_compression_ratio,
    })
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("Failed to read directory {}: {e}", dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("Directory entry error in {}: {e}", dir.display()))?;
        let file_type = entry
            .file_type()
            .map_err(|e| format!("File type error for {}: {e}", entry.path().display()))?;
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if IGNORED_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            collect_files_recursive(&path, out)?;
        } else if file_type.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

/// Choose up to two informative, low-frequency terms from `content` for realistic BM25 querying.
fn pick_representative_query(content: &str) -> String {
    let mut term_stats: HashMap<String, (usize, usize)> = HashMap::new();
    let mut line_count = 0usize;

    for (line_idx, line) in content.lines().enumerate() {
        line_count = line_idx + 1;
        let mut seen_in_line: HashSet<String> = HashSet::new();
        for term in tokenize_terms(line) {
            if seen_in_line.insert(term.clone()) {
                let entry = term_stats.entry(term).or_insert((0, line_idx));
                entry.0 += 1;
                entry.1 = line_idx;
            }
        }
    }

    if term_stats.is_empty() {
        return String::new();
    }

    let midpoint = line_count / 2;
    let mut candidates: Vec<(String, usize, usize)> = term_stats
        .iter()
        .filter(|(t, _)| t.len() >= 4 && t.chars().any(|c| c.is_alphabetic()))
        .map(|(t, &(df, last_line))| (t.clone(), df, last_line))
        .collect();

    if candidates.is_empty() {
        candidates = term_stats
            .into_iter()
            .map(|(t, (df, last_line))| (t, df, last_line))
            .collect();
    }

    // Prefer rare terms (low line df), then terms appearing in the second half of the file,
    // then longer identifiers, then deterministic alphabetical order.
    candidates.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| (b.2 >= midpoint).cmp(&(a.2 >= midpoint)))
            .then_with(|| b.0.len().cmp(&a.0.len()))
            .then_with(|| a.0.cmp(&b.0))
    });

    candidates
        .into_iter()
        .take(2)
        .map(|(t, _, _)| t)
        .collect::<Vec<_>>()
        .join(" ")
}

fn compute_signed_reduction_pct(raw_tokens: usize, delivered_tokens: usize) -> f64 {
    if raw_tokens == 0 {
        return 0.0;
    }
    let delta = raw_tokens as f64 - delivered_tokens as f64;
    ((delta / raw_tokens as f64) * 10_000.0).round() / 100.0
}
