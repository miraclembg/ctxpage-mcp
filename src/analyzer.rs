use crate::types::FormatKind;
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

/// Approximate BPE token count without loading a vocabulary table.
/// Calibrated against cl100k/o200k averages: identifier runs (~4 chars/tok),
/// symbol runs (~2 chars/tok), indentation runs (>=4 spaces), and newlines.
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut tokens: usize = 0;
    let mut i = 0;
    while i < n {
        let b = bytes[i];
        if b.is_ascii_alphanumeric() || b == b'_' {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens += (i - start).div_ceil(4);
        } else if b == b'\n' {
            tokens += 1;
            i += 1;
        } else if b.is_ascii_whitespace() {
            let start = i;
            while i < n && bytes[i].is_ascii_whitespace() && bytes[i] != b'\n' {
                i += 1;
            }
            // Single inter-word spaces are normally merged with adjacent tokens in BPE;
            // only count indentation runs of 4+ spaces/tabs.
            let run = i - start;
            if run >= 4 {
                tokens += run / 4;
            }
        } else if b >= 0x80 {
            let start = i;
            while i < n && bytes[i] >= 0x80 {
                i += 1;
            }
            tokens += (i - start).div_ceil(3);
        } else {
            let start = i;
            while i < n
                && bytes[i] < 0x80
                && !bytes[i].is_ascii_alphanumeric()
                && bytes[i] != b'_'
                && !bytes[i].is_ascii_whitespace()
            {
                i += 1;
            }
            tokens += (i - start).div_ceil(2);
        }
    }
    tokens.max(1)
}

/// Auto-detect content format from filename/label hint and content inspection.
pub fn detect_format(content: &str, label: &str, explicit_hint: Option<&str>) -> FormatKind {
    if let Some(hint) = explicit_hint
        && let Some(kind) = FormatKind::parse_hint(hint)
    {
        return kind;
    }

    let raw_lower = label.to_ascii_lowercase();
    let lower_label = raw_lower.strip_suffix(".gz").unwrap_or(&raw_lower);
    if lower_label.ends_with(".har") {
        return FormatKind::Har;
    }
    if lower_label.ends_with(".sqlite")
        || lower_label.ends_with(".sqlite3")
        || lower_label.ends_with(".db")
    {
        return FormatKind::Sqlite;
    }
    if lower_label.ends_with(".parquet") {
        return FormatKind::Parquet;
    }
    if lower_label.ends_with(".pdf") {
        return FormatKind::Pdf;
    }
    if lower_label.ends_with(".jsonl") || lower_label.ends_with(".ndjson") {
        return FormatKind::Jsonl;
    }
    if lower_label.ends_with(".json") {
        if looks_like_har_json(content) {
            return FormatKind::Har;
        }
        return FormatKind::Json;
    }
    if lower_label.ends_with(".diff") || lower_label.ends_with(".patch") {
        return FormatKind::Diff;
    }
    if lower_label.ends_with(".log") || lower_label.contains(".log.") {
        return FormatKind::Log;
    }
    if lower_label.ends_with(".md") || lower_label.ends_with(".markdown") {
        return FormatKind::Markdown;
    }
    if lower_label.ends_with(".html") || lower_label.ends_with(".htm") {
        return FormatKind::Html;
    }
    if lower_label.ends_with(".csv") || lower_label.ends_with(".tsv") {
        return FormatKind::Csv;
    }
    for ext in [
        ".rs", ".py", ".ts", ".tsx", ".js", ".jsx", ".go", ".java", ".kt", ".c", ".h", ".cpp",
        ".cc", ".hpp", ".cs", ".rb", ".php", ".swift", ".sh", ".sql", ".toml", ".yaml", ".yml",
        ".lock",
    ] {
        if lower_label.ends_with(ext) {
            return FormatKind::Code;
        }
    }

    let trimmed = content.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if looks_like_har_json(trimmed) {
            return FormatKind::Har;
        }
        if serde_json::from_str::<Value>(trimmed).is_ok() {
            return FormatKind::Json;
        }
    }

    let trimmed_lower: String = trimmed
        .chars()
        .take(512)
        .collect::<String>()
        .to_ascii_lowercase();
    if trimmed_lower.starts_with("<!doctype html")
        || trimmed_lower.starts_with("<html")
        || (trimmed_lower.contains("<head") && trimmed_lower.contains("<body"))
        || (trimmed_lower.contains("<div") && trimmed_lower.contains("</div>"))
    {
        return FormatKind::Html;
    }

    let sample_lines: Vec<&str> = content.lines().take(25).collect();
    if sample_lines.is_empty() {
        return FormatKind::Text;
    }

    // JSONL check: at least 2 non-empty lines and >=80% parse as JSON objects
    let non_empty: Vec<&str> = sample_lines
        .iter()
        .copied()
        .filter(|l| !l.trim().is_empty())
        .collect();
    if non_empty.len() >= 2 {
        let json_lines = non_empty
            .iter()
            .filter(|l| l.trim_start().starts_with('{') && serde_json::from_str::<Value>(l).is_ok())
            .count();
        if json_lines * 10 >= non_empty.len() * 8 {
            return FormatKind::Jsonl;
        }
    }

    // Diff check
    let diff_markers = sample_lines
        .iter()
        .filter(|l| {
            l.starts_with("diff --git ")
                || l.starts_with("@@ ")
                || l.starts_with("--- a/")
                || l.starts_with("+++ b/")
        })
        .count();
    if diff_markers >= 2 {
        return FormatKind::Diff;
    }

    // Log check (timestamps or severity tokens)
    let log_lines = sample_lines
        .iter()
        .filter(|l| looks_like_log_line(l))
        .count();
    if log_lines * 10 >= sample_lines.len().max(1) * 4 {
        return FormatKind::Log;
    }

    // Code check
    let code_lines = sample_lines
        .iter()
        .filter(|l| {
            let t = l.trim_start();
            t.starts_with("fn ")
                || t.starts_with("pub fn ")
                || t.starts_with("def ")
                || t.starts_with("async def ")
                || t.starts_with("class ")
                || t.starts_with("import ")
                || t.starts_with("from ")
                || t.starts_with("function ")
                || t.starts_with("export ")
                || t.starts_with("package ")
                || t.starts_with("#include ")
        })
        .count();
    if code_lines >= 2 {
        return FormatKind::Code;
    }

    // Markdown check
    let md_headings = sample_lines
        .iter()
        .filter(|l| l.starts_with("# ") || l.starts_with("## ") || l.starts_with("### "))
        .count();
    if md_headings >= 2 {
        return FormatKind::Markdown;
    }

    // CSV check
    if non_empty.len() >= 3 {
        let first_commas = non_empty[0].matches(',').count();
        if first_commas >= 2
            && non_empty
                .iter()
                .take(10)
                .all(|l| l.matches(',').count() == first_commas)
        {
            return FormatKind::Csv;
        }
    }

    FormatKind::Text
}

fn looks_like_log_line(line: &str) -> bool {
    static LOG_RE: OnceLock<Regex> = OnceLock::new();
    let re = LOG_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}|^\[\d{2}:\d{2}:\d{2}\]|\b(ERROR|WARN|WARNING|INFO|DEBUG|TRACE|FATAL|PANIC|CRITICAL|Exception|Traceback)\b)",
        )
        .expect("valid log regex")
    });
    re.is_match(line)
}

/// Produce a compact, high-signal structural summary tailored to the detected format.
pub fn summarize_content(content: &str, format: FormatKind, label: &str) -> String {
    let total_lines = content.lines().count();
    let raw_tokens = estimate_tokens(content);
    let header = format!(
        "[format={} | lines={} | est_tokens={} | label={}]",
        format.as_str(),
        total_lines,
        raw_tokens,
        label
    );

    let body = match format {
        FormatKind::Log => summarize_log(content),
        FormatKind::Json => summarize_json(content),
        FormatKind::Jsonl => summarize_jsonl(content),
        FormatKind::Har => summarize_har(content),
        FormatKind::Sqlite => summarize_sqlite(content),
        FormatKind::Parquet => summarize_parquet(content),
        FormatKind::Pdf => summarize_pdf(content),
        FormatKind::Diff => summarize_diff(content),
        FormatKind::Code => summarize_code(content),
        FormatKind::Markdown => summarize_markdown(content),
        FormatKind::Html => summarize_html(content),
        FormatKind::Csv => summarize_csv(content),
        FormatKind::Text => summarize_text(content),
    };

    format!("{header}\n{body}")
}

fn looks_like_har_json(content: &str) -> bool {
    let trimmed = content.trim_start();
    if !trimmed.starts_with('{') {
        return false;
    }
    // Check header window quickly without parsing multi-megabyte files twice.
    let head_end = trimmed.len().min(512);
    let mut safe_head = head_end;
    while safe_head > 0 && !trimmed.is_char_boundary(safe_head) {
        safe_head -= 1;
    }
    if !trimmed[..safe_head].contains("\"log\"") {
        return false;
    }
    let scan_end = trimmed.len().min(65_536);
    let mut safe_scan = scan_end;
    while safe_scan > 0 && !trimmed.is_char_boundary(safe_scan) {
        safe_scan -= 1;
    }
    let scan_slice = &trimmed[..safe_scan];
    if !scan_slice.contains("\"entries\"") {
        return false;
    }
    if trimmed.len() <= 2 * 1024 * 1024 {
        serde_json::from_str::<Value>(trimmed)
            .ok()
            .and_then(|v| {
                v.get("log")
                    .and_then(|l| l.get("entries"))
                    .and_then(Value::as_array)
                    .map(|_| true)
            })
            .unwrap_or(false)
    } else {
        // For very large files (>2 MiB), avoid parsing the whole JSON twice;
        // summarize_har falls back to summarize_json if log.entries is absent.
        scan_slice.contains("\"request\"") || scan_slice.contains("\"version\"")
    }
}

fn parse_url_host_and_path(url: &str) -> (String, String) {
    let without_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let (host_port, path_and_query) = match without_scheme.find('/') {
        Some(idx) => (&without_scheme[..idx], &without_scheme[idx..]),
        None => (without_scheme, "/"),
    };
    let path_only = path_and_query.split(['?', '#']).next().unwrap_or("/");
    let normalized_path = path_only
        .split('/')
        .map(|seg| {
            if seg.is_empty() {
                ""
            } else if seg.chars().all(|c| c.is_ascii_digit())
                || (seg.len() >= 16 && seg.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
            {
                ":id"
            } else {
                seg
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    (
        host_port.to_string(),
        if normalized_path.is_empty() {
            "/".to_string()
        } else {
            normalized_path
        },
    )
}

fn clip_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() > max_chars {
        let mut c: String = s.chars().take(max_chars).collect();
        c.push_str("...");
        c
    } else {
        s.to_string()
    }
}

fn summarize_har(content: &str) -> String {
    let Ok(root) = serde_json::from_str::<Value>(content) else {
        return summarize_json(content);
    };
    let Some(entries) = root
        .get("log")
        .and_then(|l| l.get("entries"))
        .and_then(Value::as_array)
    else {
        return summarize_json(content);
    };

    let mut s2xx = 0usize;
    let mut s3xx = 0usize;
    let mut s4xx = 0usize;
    let mut s5xx = 0usize;
    let mut s_err = 0usize;
    let mut total_bytes: u64 = 0;
    let mut hosts: BTreeMap<String, usize> = BTreeMap::new();
    let mut mime_bytes: BTreeMap<&'static str, u64> = BTreeMap::new();

    // (entry_idx, status, time_ms, method, url, detail)
    let mut failures: Vec<(usize, i64, f64, String, String, String)> = Vec::new();
    // (entry_idx, time_ms, status, method, url, resp_bytes)
    let mut timings: Vec<(usize, f64, i64, String, String, u64)> = Vec::new();
    // endpoint -> (count, last_status, schema)
    let mut json_schemas: BTreeMap<String, (usize, i64, String)> = BTreeMap::new();

    for (idx, entry) in entries.iter().enumerate() {
        let req = entry.get("request").unwrap_or(&Value::Null);
        let resp = entry.get("response").unwrap_or(&Value::Null);
        let method = req
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("GET")
            .to_string();
        let raw_url = req.get("url").and_then(Value::as_str).unwrap_or("");
        let url = crate::redact::redact_url_query(raw_url);
        let status = resp.get("status").and_then(Value::as_i64).unwrap_or(0);
        let raw_time = entry.get("time").and_then(Value::as_f64).unwrap_or(0.0);
        let time_ms = if raw_time.is_finite() && raw_time > 0.0 {
            raw_time
        } else {
            0.0
        };
        let content_obj = resp.get("content").unwrap_or(&Value::Null);
        let resp_size = content_obj
            .get("size")
            .and_then(Value::as_i64)
            .or_else(|| resp.get("bodySize").and_then(Value::as_i64))
            .unwrap_or(0)
            .max(0) as u64;
        total_bytes = total_bytes.saturating_add(resp_size);

        let (host, norm_path) = parse_url_host_and_path(&url);
        if !host.is_empty() {
            *hosts.entry(host.clone()).or_insert(0) += 1;
        }

        let explicit_err = resp
            .get("_error")
            .or_else(|| entry.get("_error"))
            .and_then(Value::as_str);

        if explicit_err.is_some() || status <= 0 {
            s_err += 1;
        } else if (200..300).contains(&status) {
            s2xx += 1;
        } else if (300..400).contains(&status) {
            s3xx += 1;
        } else if (400..500).contains(&status) {
            s4xx += 1;
        } else if status >= 500 {
            s5xx += 1;
        }

        let encoding = content_obj
            .get("encoding")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mime = content_obj
            .get("mimeType")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mime_lower = mime.to_ascii_lowercase();
        let mime_cat = if mime_lower.contains("json") {
            "json"
        } else if mime_lower.contains("javascript") || mime_lower.contains("ecmascript") {
            "js"
        } else if mime_lower.contains("css") {
            "css"
        } else if mime_lower.contains("html") {
            "html"
        } else if mime_lower.starts_with("image/") {
            "image"
        } else if mime_lower.starts_with("font/") || mime_lower.contains("woff") {
            "font"
        } else {
            "other"
        };
        if resp_size > 0 {
            *mime_bytes.entry(mime_cat).or_insert(0) += resp_size;
        }

        let body_text = if encoding.eq_ignore_ascii_case("base64") {
            None
        } else {
            content_obj.get("text").and_then(Value::as_str)
        };

        let parsed_json_body = body_text.and_then(|t| {
            let tr = t.trim_start();
            if (mime_lower.contains("json") || tr.starts_with('{') || tr.starts_with('['))
                && !tr.is_empty()
            {
                serde_json::from_str::<Value>(tr).ok()
            } else {
                None
            }
        });

        if explicit_err.is_some() || status <= 0 || status >= 400 {
            let detail = if let Some(err_str) = explicit_err {
                clip_str(err_str, 100)
            } else if let Some(ref jv) = parsed_json_body {
                clip_str(&describe_json_schema(jv, 1), 100)
            } else if let Some(txt) = body_text {
                clip_str(&txt.split_whitespace().collect::<Vec<_>>().join(" "), 100)
            } else {
                resp.get("statusText")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            failures.push((idx, status, time_ms, method.clone(), url.clone(), detail));
        }

        if time_ms > 0.0 {
            timings.push((idx, time_ms, status, method.clone(), url.clone(), resp_size));
        }

        if let Some(jv) = parsed_json_body {
            let ep = format!("{method} {host}{norm_path}");
            let entry_slot = json_schemas
                .entry(ep)
                .or_insert_with(|| (0, status, clip_str(&describe_json_schema(&jv, 0), 120)));
            entry_slot.0 += 1;
            entry_slot.1 = status;
        }
    }

    timings.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut host_list: Vec<(String, usize)> = hosts.into_iter().collect();
    host_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut out = format!(
        "HAR summary: requests={}, hosts={}, transfer={} B, status={{2xx:{s2xx}, 3xx:{s3xx}, 4xx:{s4xx}, 5xx:{s5xx}, err:{s_err}}}",
        entries.len(),
        host_list.len(),
        total_bytes
    );

    if !timings.is_empty() {
        let mut asc: Vec<f64> = timings.iter().map(|t| t.1).collect();
        asc.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let pct = |p: f64| -> f64 {
            let idx = ((asc.len().saturating_sub(1)) as f64 * p).round() as usize;
            asc[idx.min(asc.len() - 1)]
        };
        out.push_str(&format!(
            "\nLatency: p50={:.1}ms, p95={:.1}ms, p99={:.1}ms, max={:.1}ms",
            pct(0.50),
            pct(0.95),
            pct(0.99),
            asc[asc.len() - 1]
        ));
    }

    if !mime_bytes.is_empty() {
        let mut mvec: Vec<(&'static str, u64)> = mime_bytes.into_iter().collect();
        mvec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let parts: Vec<String> = mvec
            .into_iter()
            .map(|(cat, bytes)| format!("{cat}={bytes}B"))
            .collect();
        out.push_str(&format!("\nTransfer by type: {}", parts.join(", ")));
    }

    if !host_list.is_empty() {
        let top_hosts: Vec<String> = host_list
            .into_iter()
            .take(6)
            .map(|(h, c)| format!("{h}({c})"))
            .collect();
        out.push_str(&format!("\nTop hosts: {}", top_hosts.join(", ")));
    }

    if !failures.is_empty() {
        out.push_str(&format!("\nFailed requests ({} total):", failures.len()));
        for (idx, status, ms, method, url, detail) in failures.into_iter().take(12) {
            let suffix = if detail.is_empty() {
                String::new()
            } else {
                format!(" | {detail}")
            };
            out.push_str(&format!(
                "\n  entries[{idx}] {status} {ms:.1}ms {method} {}{suffix}",
                clip_str(&url, 90)
            ));
        }
    }

    if !timings.is_empty() {
        out.push_str("\nSlowest requests:");
        for (idx, ms, status, method, url, bytes) in timings.into_iter().take(8) {
            out.push_str(&format!(
                "\n  entries[{idx}] {ms:.1}ms {status} {bytes}B {method} {}",
                clip_str(&url, 90)
            ));
        }
    }

    if !json_schemas.is_empty() {
        out.push_str(&format!(
            "\nJSON API payload schemas ({} unique endpoints):",
            json_schemas.len()
        ));
        for (ep, (count, status, schema)) in json_schemas.into_iter().take(10) {
            out.push_str(&format!("\n  {ep} (x{count}, status={status}): {schema}"));
        }
    }

    out.push_str(
        "\nTip: use page_read with json_path (e.g. \"log.entries[0].response.content.text\" or \"log.entries.*.request.url\") or page_search.",
    );
    out
}

fn summarize_sqlite(content: &str) -> String {
    let mut header_lines = Vec::new();
    let mut objects = Vec::new();
    let mut seen_object = false;
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("## table ")
            || trimmed.starts_with("## view ")
            || trimmed.starts_with("## index ")
            || trimmed.starts_with("## trigger ")
        {
            seen_object = true;
            objects.push(format!(
                "L{}: {}",
                idx + 1,
                trimmed.trim_start_matches("## ")
            ));
        } else if !seen_object && !trimmed.is_empty() && header_lines.len() < 4 {
            header_lines.push(trimmed.to_string());
        }
    }
    let mut out = if header_lines.is_empty() {
        "SQLite database inspection:".to_string()
    } else {
        header_lines.join("\n")
    };
    if !objects.is_empty() {
        let total = objects.len();
        out.push_str(&format!("\nSchema objects ({total} total):"));
        for obj in objects.into_iter().take(25) {
            out.push_str(&format!("\n  {obj}"));
        }
        if total > 25 {
            out.push_str(&format!("\n  ... (+{} more objects)", total - 25));
        }
    }
    out.push_str("\nTip: use page_search or page_read to inspect full CREATE DDL and sample rows.");
    out
}

fn summarize_parquet(content: &str) -> String {
    let mut lines_out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        lines_out.push(clip_str(trimmed, 130));
        if lines_out.len() >= 22 {
            break;
        }
    }
    let mut out = lines_out.join("\n");
    out.push_str("\nTip: use page_search or page_read for full row-group codecs, byte sizes, and key-value metadata.");
    out
}

fn summarize_pdf(content: &str) -> String {
    let mut meta_lines = Vec::new();
    let mut page_markers = Vec::new();
    let mut preview_lines = Vec::new();
    let mut in_body = false;

    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("--- Page ") {
            in_body = true;
            if page_markers.len() < 15 {
                page_markers.push(format!("L{}: {trimmed}", idx + 1));
            }
            continue;
        }
        if !in_body {
            if !trimmed.is_empty() && meta_lines.len() < 8 {
                meta_lines.push(clip_str(trimmed, 120));
            }
        } else if !trimmed.is_empty() && preview_lines.len() < 8 {
            preview_lines.push(format!("L{}: {}", idx + 1, clip_str(trimmed, 120)));
        }
    }

    let mut out = if meta_lines.is_empty() {
        "PDF document:".to_string()
    } else {
        meta_lines.join("\n")
    };
    if !page_markers.is_empty() {
        out.push_str(&format!("\nPages indexed: {}", page_markers.join(", ")));
    }
    if !preview_lines.is_empty() {
        out.push_str("\nText preview:");
        for p in preview_lines {
            out.push_str(&format!("\n  {p}"));
        }
    }
    out.push_str("\nTip: use page_search (BM25/regex) or page_read with line ranges to read specific PDF pages.");
    out
}

fn normalize_log_pattern(line: &str) -> String {
    static PATS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let pats = PATS.get_or_init(|| {
        vec![
            (
                Regex::new(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:[.,]\d+)?(?:Z|[+-]\d{2}:?\d{2})?")
                    .expect("ts regex"),
                "<TS>",
            ),
            (
                Regex::new(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b")
                    .expect("uuid regex"),
                "<UUID>",
            ),
            (
                Regex::new(r"\b\d{1,3}(?:\.\d{1,3}){3}(?::\d+)?\b").expect("ip regex"),
                "<IP>",
            ),
            (
                Regex::new(r"\b0x[0-9a-fA-F]+\b").expect("hex regex"),
                "<HEX>",
            ),
            (
                Regex::new(r"\b\d+(?:\.\d+)?(?:ms|us|ns|s|KB|MB|GB|B|%)?\b").expect("num regex"),
                "<N>",
            ),
        ]
    });

    let mut out = line.trim().to_string();
    for (re, repl) in pats {
        out = re.replace_all(&out, *repl).into_owned();
    }
    if out.chars().count() > 140 {
        let truncated: String = out.chars().take(140).collect();
        format!("{truncated}...")
    } else {
        out
    }
}

fn summarize_log(content: &str) -> String {
    let mut errors = 0usize;
    let mut warns = 0usize;
    let mut infos = 0usize;

    // pattern -> (count, first_line, last_line, is_error)
    let mut clusters: HashMap<String, (usize, usize, usize, bool)> = HashMap::new();

    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let upper = trimmed.to_ascii_uppercase();
        let is_err = upper.contains("ERROR")
            || upper.contains("FATAL")
            || upper.contains("PANIC")
            || upper.contains("CRITICAL")
            || upper.contains("EXCEPTION")
            || upper.contains("TRACEBACK");
        if is_err {
            errors += 1;
        } else if upper.contains("WARN") {
            warns += 1;
        } else if upper.contains("INFO") {
            infos += 1;
        }

        let pat = normalize_log_pattern(trimmed);
        let entry = clusters.entry(pat).or_insert((0, line_no, line_no, is_err));
        entry.0 += 1;
        entry.2 = line_no;
        entry.3 = entry.3 || is_err;
    }

    let mut ranked: Vec<(String, usize, usize, usize, bool)> = clusters
        .into_iter()
        .map(|(p, (c, first, last, err))| (p, c, first, last, err))
        .collect();
    // Errors first, then highest frequency, then deterministic first occurrence
    ranked.sort_by(|a, b| {
        b.4.cmp(&a.4)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut out = format!(
        "Log summary: errors={errors}, warnings={warns}, info={infos}, unique_patterns={}\nTop deduplicated patterns:",
        ranked.len()
    );
    for (pat, count, first, last, is_err) in ranked.into_iter().take(12) {
        let tag = if is_err { "[ERR]" } else { "[LOG]" };
        out.push_str(&format!("\n  {tag} x{count} (L{first}..L{last}): {pat}"));
    }
    out
}

fn describe_json_schema(val: &Value, depth: usize) -> String {
    if depth >= 3 {
        return match val {
            Value::Null => "null".to_string(),
            Value::Bool(_) => "bool".to_string(),
            Value::Number(_) => "number".to_string(),
            Value::String(_) => "string".to_string(),
            Value::Array(a) => format!("array[{}]", a.len()),
            Value::Object(m) => format!("object({} keys)", m.len()),
        };
    }
    match val {
        Value::Null => "null".to_string(),
        Value::Bool(_) => "bool".to_string(),
        Value::Number(_) => "number".to_string(),
        Value::String(s) => format!("string(len={})", s.len()),
        Value::Array(arr) => {
            if arr.is_empty() {
                "array[0]".to_string()
            } else {
                format!(
                    "array[{}]<{}>",
                    arr.len(),
                    describe_json_schema(&arr[0], depth + 1)
                )
            }
        }
        Value::Object(map) => {
            let mut parts = Vec::new();
            for (k, v) in map.iter().take(10) {
                parts.push(format!("{k}: {}", describe_json_schema(v, depth + 1)));
            }
            if map.len() > 10 {
                parts.push(format!("...(+{} keys)", map.len() - 10));
            }
            format!("{{{}}}", parts.join(", "))
        }
    }
}

fn summarize_json(content: &str) -> String {
    match serde_json::from_str::<Value>(content) {
        Ok(val) => {
            let schema = describe_json_schema(&val, 0);
            format!(
                "JSON schema:\n  {schema}\nTip: use page_read with json_path (e.g. \"items[0].id\" or \"data.*.error\") for exact lossless extraction."
            )
        }
        Err(err) => format!("JSON (parse warning: {err})\n{}", summarize_text(content)),
    }
}

fn summarize_jsonl(content: &str) -> String {
    let mut valid = 0usize;
    let mut invalid = 0usize;
    let mut key_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut first_schema = String::new();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => {
                if valid == 0 {
                    first_schema = describe_json_schema(&v, 0);
                }
                valid += 1;
                if let Value::Object(map) = v {
                    for k in map.keys() {
                        *key_counts.entry(k.clone()).or_insert(0) += 1;
                    }
                }
            }
            Err(_) => invalid += 1,
        }
    }

    let keys_preview: Vec<String> = key_counts
        .into_iter()
        .take(15)
        .map(|(k, c)| format!("{k}({c})"))
        .collect();

    format!(
        "JSONL records: valid={valid}, invalid={invalid}\nFirst record schema: {first_schema}\nObserved keys: {}",
        keys_preview.join(", ")
    )
}

fn summarize_diff(content: &str) -> String {
    let mut files: Vec<(String, usize, usize, usize)> = Vec::new();
    let mut current: Option<(String, usize, usize, usize)> = None;

    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(prev) = current.take() {
                files.push(prev);
            }
            let name = rest.split_whitespace().last().unwrap_or(rest).to_string();
            current = Some((name, line_no, 0, 0));
        } else if let Some(ref mut cur) = current {
            if line.starts_with('+') && !line.starts_with("+++") {
                cur.2 += 1;
            } else if line.starts_with('-') && !line.starts_with("---") {
                cur.3 += 1;
            }
        }
    }
    if let Some(prev) = current.take() {
        files.push(prev);
    }

    let mut out = format!("Diff summary: {} files changed", files.len());
    for (name, start, adds, dels) in files.into_iter().take(20) {
        out.push_str(&format!("\n  L{start}: {name} (+{adds} / -{dels})"));
    }
    out
}

fn summarize_code(content: &str) -> String {
    static SYM_RE: OnceLock<Regex> = OnceLock::new();
    let re = SYM_RE.get_or_init(|| {
        Regex::new(
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:export\s+(?:default\s+)?)?(fn|struct|enum|trait|impl|def|class|interface|type|func|function)\s+([A-Za-z_][A-Za-z0-9_<>:]*)",
        )
        .expect("sym regex")
    });

    let mut symbols = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        if let Some(caps) = re.captures(line) {
            symbols.push(format!("L{}: {} {}", idx + 1, &caps[1], &caps[2]));
        }
    }

    if symbols.is_empty() {
        return summarize_text(content);
    }

    let total = symbols.len();
    let shown: Vec<String> = symbols.into_iter().take(25).collect();
    let mut out = format!("Code symbols ({total} total):");
    for s in shown {
        out.push_str(&format!("\n  {s}"));
    }
    if total > 25 {
        out.push_str(&format!("\n  ... (+{} more symbols)", total - 25));
    }
    out
}

fn is_atx_heading(line: &str) -> bool {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes)
        && line
            .as_bytes()
            .get(hashes)
            .is_some_and(|&b| b == b' ' || b == b'\t')
}

fn summarize_markdown(content: &str) -> String {
    let mut headings = Vec::new();
    let mut in_fence = false;
    let mut fence_char = b'`';
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let marker = trimmed.as_bytes()[0];
            if !in_fence {
                in_fence = true;
                fence_char = marker;
            } else if marker == fence_char {
                in_fence = false;
            }
            continue;
        }
        if !in_fence && is_atx_heading(trimmed) {
            headings.push(format!("L{}: {}", idx + 1, trimmed.trim_end()));
        }
    }
    if headings.is_empty() {
        return summarize_text(content);
    }
    let total = headings.len();
    let mut out = format!("Markdown outline ({total} headings):");
    for h in headings.into_iter().take(25) {
        out.push_str(&format!("\n  {h}"));
    }
    out
}

/// Convert raw HTML / DOM snapshots into clean, compact Markdown (stripping scripts, styles, SVGs, comments, and layout tags).
pub fn html_to_markdown(html: &str) -> String {
    static STRIP_BLOCKS: OnceLock<Vec<Regex>> = OnceLock::new();
    let strip_blocks = STRIP_BLOCKS.get_or_init(|| {
        vec![
            Regex::new(r"(?is)<!--.*?-->").expect("comment regex"),
            Regex::new(r"(?is)<script\b[^>]*>.*?</script>").expect("script regex"),
            Regex::new(r"(?is)<style\b[^>]*>.*?</style>").expect("style regex"),
            Regex::new(r"(?is)<svg\b[^>]*>.*?</svg>").expect("svg regex"),
            Regex::new(r"(?is)<noscript\b[^>]*>.*?</noscript>").expect("noscript regex"),
        ]
    });

    static HEADING_RE: OnceLock<Regex> = OnceLock::new();
    let heading_re = HEADING_RE.get_or_init(|| {
        Regex::new(r"(?is)<h([1-6])\b[^>]*>(.*?)</h[1-6]>").expect("heading regex")
    });

    static LINK_RE: OnceLock<Regex> = OnceLock::new();
    let link_re = LINK_RE.get_or_init(|| {
        Regex::new(r#"(?is)<a\b[^>]*href\s*=\s*["']([^"']+)["'][^>]*>(.*?)</a>"#)
            .expect("link regex")
    });

    static LI_RE: OnceLock<Regex> = OnceLock::new();
    let li_re = LI_RE.get_or_init(|| Regex::new(r"(?is)<li\b[^>]*>").expect("li regex"));

    static PRE_OPEN_RE: OnceLock<Regex> = OnceLock::new();
    let pre_open_re =
        PRE_OPEN_RE.get_or_init(|| Regex::new(r"(?is)<pre\b[^>]*>").expect("pre open regex"));
    static PRE_CLOSE_RE: OnceLock<Regex> = OnceLock::new();
    let pre_close_re =
        PRE_CLOSE_RE.get_or_init(|| Regex::new(r"(?is)</pre>").expect("pre close regex"));

    static BLOCK_BREAK_RE: OnceLock<Regex> = OnceLock::new();
    let block_break_re = BLOCK_BREAK_RE.get_or_init(|| {
        Regex::new(r"(?is)</?(?:p|div|section|article|main|header|footer|nav|aside|tr|table|ul|ol|blockquote|br|hr)\b[^>]*>")
            .expect("block break regex")
    });

    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    let tag_re = TAG_RE.get_or_init(|| Regex::new(r"(?s)<[^>]+>").expect("tag regex"));

    let mut s = html.to_string();
    for re in strip_blocks {
        s = re.replace_all(&s, " ").into_owned();
    }

    s = heading_re
        .replace_all(&s, |caps: &regex::Captures<'_>| {
            let level: usize = caps[1].parse().unwrap_or(1).clamp(1, 6);
            let hashes = "#".repeat(level);
            let inner = tag_re.replace_all(&caps[2], "");
            let clean = decode_html_entities(inner.trim());
            format!("\n{hashes} {clean}\n")
        })
        .into_owned();

    s = link_re
        .replace_all(&s, |caps: &regex::Captures<'_>| {
            let href = caps[1].trim();
            let inner = tag_re.replace_all(&caps[2], "");
            let text = decode_html_entities(inner.trim());
            let href_lower = href.to_ascii_lowercase();
            if text.is_empty()
                || href_lower.starts_with("javascript:")
                || href_lower.starts_with("data:")
            {
                text
            } else {
                format!("[{text}]({href})")
            }
        })
        .into_owned();

    s = pre_open_re.replace_all(&s, "\n```\n").into_owned();
    s = pre_close_re.replace_all(&s, "\n```\n").into_owned();
    s = li_re.replace_all(&s, "\n- ").into_owned();
    s = block_break_re.replace_all(&s, "\n").into_owned();
    s = tag_re.replace_all(&s, "").into_owned();
    s = decode_html_entities(&s);

    let mut out_lines = Vec::new();
    let mut prev_blank = false;
    let mut in_pre = false;
    for raw_line in s.lines() {
        if raw_line.trim() == "```" {
            in_pre = !in_pre;
            out_lines.push("```".to_string());
            prev_blank = false;
            continue;
        }
        if in_pre {
            out_lines.push(raw_line.trim_end().to_string());
            prev_blank = false;
            continue;
        }
        let collapsed: String = raw_line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            if !prev_blank && !out_lines.is_empty() {
                out_lines.push(String::new());
                prev_blank = true;
            }
        } else {
            out_lines.push(collapsed);
            prev_blank = false;
        }
    }
    while out_lines.last().is_some_and(String::is_empty) {
        out_lines.pop();
    }
    out_lines.join("\n")
}

fn decode_html_entities(s: &str) -> String {
    // Decode `&amp;` last so double-encoded entities like `&amp;lt;` do not become `<`.
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn summarize_html(content: &str) -> String {
    static TITLE_RE: OnceLock<Regex> = OnceLock::new();
    let title_re = TITLE_RE
        .get_or_init(|| Regex::new(r"(?is)<title\b[^>]*>(.*?)</title>").expect("title regex"));

    let title = title_re
        .captures(content)
        .map(|c| decode_html_entities(c[1].trim()))
        .unwrap_or_else(|| "(untitled)".to_string());

    let md = html_to_markdown(content);
    let raw_tok = estimate_tokens(content);
    let md_tok = estimate_tokens(&md);
    let stripped_pct = crate::store::compute_reduction_pct(raw_tok, md_tok);

    let headings: Vec<&str> = md.lines().filter(|l| l.starts_with('#')).take(15).collect();
    let preview: Vec<&str> = md.lines().filter(|l| !l.is_empty()).take(8).collect();

    let mut out = format!(
        "HTML title: {title}\nMarkdown conversion: {raw_tok} raw HTML tokens -> {md_tok} clean Markdown tokens ({stripped_pct:.1}% DOM noise stripped)"
    );
    if !headings.is_empty() {
        out.push_str("\nHeadings:");
        for h in headings {
            out.push_str(&format!("\n  {h}"));
        }
    }
    if !preview.is_empty() {
        out.push_str("\nClean Markdown preview:");
        for line in preview {
            let clipped: String = line.chars().take(120).collect();
            out.push_str(&format!("\n  {clipped}"));
        }
    }
    out.push_str(
        "\nTip: use page_read with as_markdown=true for clean Markdown slices without HTML tags.",
    );
    out
}

fn summarize_csv(content: &str) -> String {
    let mut lines = content.lines();
    let header = lines.next().unwrap_or("");
    let cols: Vec<&str> = header.split(',').map(str::trim).collect();
    let rows = lines.filter(|l| !l.trim().is_empty()).count();
    let sample = content.lines().nth(1).unwrap_or("");
    format!(
        "CSV summary: rows={rows}, columns={} [{}]\nFirst row sample: {}",
        cols.len(),
        cols.into_iter().take(15).collect::<Vec<_>>().join(", "),
        sample.chars().take(120).collect::<String>()
    )
}

fn summarize_text(content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let head: Vec<&str> = lines.iter().copied().take(5).collect();
    let tail: Vec<&str> = if lines.len() > 8 {
        lines
            .iter()
            .copied()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    } else {
        Vec::new()
    };

    let mut out = String::from("Preview (head):");
    for (i, line) in head.iter().enumerate() {
        let preview: String = line.chars().take(120).collect();
        out.push_str(&format!("\n  L{}: {preview}", i + 1));
    }
    if !tail.is_empty() {
        out.push_str("\nPreview (tail):");
        let base = lines.len().saturating_sub(tail.len());
        for (i, line) in tail.iter().enumerate() {
            let preview: String = line.chars().take(120).collect();
            out.push_str(&format!("\n  L{}: {preview}", base + i + 1));
        }
    }
    out
}

/// Evaluate a lightweight dot/bracket/wildcard JSON path (e.g. `items[0].name`, `users.*.email`).
/// Supports both JSON documents and newline-delimited JSONL payloads (e.g. `[1].err`, `*.id`, `err`).
pub fn query_json_path(content: &str, path: &str) -> Result<Value, String> {
    let (root, is_jsonl) = match serde_json::from_str::<Value>(content) {
        Ok(val) => (val, false),
        Err(orig_err) => {
            let mut records = Vec::new();
            let mut invalid = 0usize;
            for line in content.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(v) => records.push(v),
                    Err(_) => invalid += 1,
                }
            }
            if records.is_empty() || invalid > records.len() {
                return Err(format!("Invalid JSON: {orig_err}"));
            }
            (Value::Array(records), true)
        }
    };

    let mut tokens = parse_json_path(path)?;
    if is_jsonl && matches!(tokens.first(), Some(PathStep::Key(_))) {
        tokens.insert(0, PathStep::Wildcard);
    }
    let has_wildcard = tokens.iter().any(|t| matches!(t, PathStep::Wildcard));
    let matches = eval_json_path(&root, &tokens);
    if has_wildcard {
        return Ok(Value::Array(matches.into_iter().cloned().collect()));
    }
    match matches.len() {
        0 => Ok(Value::Null),
        1 => Ok(matches[0].clone()),
        _ => Ok(Value::Array(matches.into_iter().cloned().collect())),
    }
}

#[derive(Debug, Clone)]
enum PathStep {
    Key(String),
    Index(usize),
    Wildcard,
}

fn parse_json_path(path: &str) -> Result<Vec<PathStep>, String> {
    let trimmed = path.trim().trim_start_matches('$').trim_start_matches('.');
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut steps = Vec::new();
    for segment in trimmed.split('.') {
        if segment.is_empty() {
            continue;
        }
        let mut rest = segment;
        while !rest.is_empty() {
            if let Some(open) = rest.find('[') {
                if open > 0 {
                    let key = &rest[..open];
                    if key == "*" {
                        steps.push(PathStep::Wildcard);
                    } else {
                        steps.push(PathStep::Key(key.to_string()));
                    }
                }
                let close = rest[open..]
                    .find(']')
                    .ok_or_else(|| format!("Unclosed '[' in json_path: {path}"))?
                    + open;
                let inside = &rest[open + 1..close];
                if inside == "*" {
                    steps.push(PathStep::Wildcard);
                } else {
                    let idx: usize = inside
                        .parse()
                        .map_err(|_| format!("Invalid array index '{inside}' in json_path"))?;
                    steps.push(PathStep::Index(idx));
                }
                rest = &rest[close + 1..];
            } else {
                if rest == "*" {
                    steps.push(PathStep::Wildcard);
                } else {
                    steps.push(PathStep::Key(rest.to_string()));
                }
                break;
            }
        }
    }
    Ok(steps)
}

fn eval_json_path<'a>(root: &'a Value, steps: &[PathStep]) -> Vec<&'a Value> {
    let mut current = vec![root];
    for step in steps {
        let mut next = Vec::new();
        for val in current {
            match (step, val) {
                (PathStep::Key(k), Value::Object(map)) => {
                    if let Some(v) = map.get(k) {
                        next.push(v);
                    }
                }
                (PathStep::Index(i), Value::Array(arr)) => {
                    if let Some(v) = arr.get(*i) {
                        next.push(v);
                    }
                }
                (PathStep::Wildcard, Value::Array(arr)) => {
                    next.extend(arr.iter());
                }
                (PathStep::Wildcard, Value::Object(map)) => {
                    next.extend(map.values());
                }
                _ => {}
            }
        }
        current = next;
    }
    current
}
