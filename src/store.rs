use crate::analyzer::{detect_format, estimate_tokens, query_json_path, summarize_content};
use crate::index::{Bm25Index, PageIndex, parse_search_query, search_page_indices};
use crate::redact::redact_text;
use crate::types::{
    FormatKind, FsckReport, IngestResult, PageMeta, ReadSlice, SCHEMA_VERSION, SavingsTelemetry,
    SearchHit,
};
use flate2::Compression;
use flate2::read::{MultiGzDecoder, ZlibDecoder};
use flate2::write::ZlibEncoder;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_STALE_LOCK_AGE: Duration = Duration::from_secs(30);
pub const DEFAULT_MAX_INGEST_BYTES: usize = 64 * 1024 * 1024;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);
static LOCK_OWNER_SEQ: AtomicU64 = AtomicU64::new(0);

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoreManifest {
    #[serde(default = "default_schema_version")]
    schema_version: u32,
    pages: BTreeMap<String, PageMeta>,
    total_ingested_pages: usize,
    total_raw_tokens_ever: usize,
    total_delivered_tokens_ever: usize,
}

#[derive(Debug, Clone)]
pub struct StoreLimits {
    pub max_ingest_bytes: usize,
    pub auto_gc_max_bytes: Option<u64>,
    pub auto_gc_ttl: Option<Duration>,
    pub redact_secrets: bool,
}

impl Default for StoreLimits {
    fn default() -> Self {
        Self {
            max_ingest_bytes: DEFAULT_MAX_INGEST_BYTES,
            auto_gc_max_bytes: None,
            auto_gc_ttl: None,
            redact_secrets: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct IngestOptions<'a> {
    pub tags: &'a [String],
    pub redact: bool,
}

#[derive(Debug, Clone)]
pub struct SearchOptions<'a> {
    pub page_id: Option<&'a str>,
    pub mode: &'a str,
    pub limit: usize,
    pub context_lines: usize,
    pub format: Option<FormatKind>,
    pub tag: Option<&'a str>,
    pub redact: bool,
}

impl Default for SearchOptions<'_> {
    fn default() -> Self {
        Self {
            page_id: None,
            mode: "bm25",
            limit: 5,
            context_lines: 3,
            format: None,
            tag: None,
            redact: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReadOptions<'a> {
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
    pub tail_lines: Option<usize>,
    pub json_path: Option<&'a str>,
    pub grep: Option<&'a str>,
    pub as_markdown: bool,
    pub redact: bool,
    pub max_tokens: usize,
}

#[derive(Debug, Clone)]
pub struct GcOptions {
    pub max_bytes: Option<u64>,
    pub older_than: Option<Duration>,
    pub dry_run: bool,
}

#[derive(Debug, Clone)]
pub struct GcRemovedPage {
    pub id: String,
    pub label: String,
    pub created_unix_ms: u128,
    pub disk_bytes: u64,
    pub reason: &'static str,
}

#[derive(Debug, Clone)]
pub struct GcReport {
    pub dry_run: bool,
    pub scanned_pages: usize,
    pub removed_pages: Vec<GcRemovedPage>,
    pub freed_bytes: u64,
    pub remaining_pages: usize,
    pub remaining_bytes: u64,
}

/// Pure-stdlib cooperative lockfile (`manifest.lock`) using atomic `create_new(true)`
/// with bounded backoff retries and stale-lock recovery.
pub struct ManifestLock {
    path: PathBuf,
    owner: String,
}

impl ManifestLock {
    pub fn acquire(root: &Path) -> Result<Self, String> {
        Self::acquire_with_options(root, DEFAULT_LOCK_TIMEOUT, DEFAULT_STALE_LOCK_AGE)
    }

    pub fn acquire_with_options(
        root: &Path,
        timeout: Duration,
        stale_after: Duration,
    ) -> Result<Self, String> {
        let lock_path = root.join("manifest.lock");
        let started = Instant::now();
        let mut backoff_ms: u64 = 5;

        loop {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut file) => {
                    let now_ms = now_unix_ms();
                    let seq = LOCK_OWNER_SEQ.fetch_add(1, Ordering::Relaxed);
                    let pid = std::process::id();
                    let owner = format!("{pid}-{now_ms}-{seq}");
                    let payload = format!("pid={pid}\ntimestamp_ms={now_ms}\nowner={owner}\n");
                    if let Err(err) = file
                        .write_all(payload.as_bytes())
                        .and_then(|()| file.flush())
                    {
                        drop(file);
                        let _ = fs::remove_file(&lock_path);
                        return Err(format!(
                            "Failed to write lockfile {}: {err}",
                            lock_path.display()
                        ));
                    }
                    return Ok(Self {
                        path: lock_path,
                        owner,
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    if is_lock_stale(&lock_path, stale_after) {
                        try_recover_stale_lock(&lock_path, stale_after);
                        continue;
                    }
                    if started.elapsed() >= timeout {
                        return Err(format!(
                            "Timed out after {}ms waiting for manifest lock {}",
                            timeout.as_millis(),
                            lock_path.display()
                        ));
                    }
                    let jitter = LOCK_OWNER_SEQ.fetch_add(1, Ordering::Relaxed) % 5;
                    std::thread::sleep(Duration::from_millis(backoff_ms + jitter));
                    backoff_ms = (backoff_ms * 2).min(50);
                }
                Err(err) => {
                    return Err(format!(
                        "Failed to acquire lockfile {}: {err}",
                        lock_path.display()
                    ));
                }
            }
        }
    }
}

impl Drop for ManifestLock {
    fn drop(&mut self) {
        let expected = format!("owner={}", self.owner);
        if let Ok(content) = fs::read_to_string(&self.path)
            && content.lines().any(|line| line.trim() == expected)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct RecoveryGuard {
    path: PathBuf,
}

impl Drop for RecoveryGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn is_lock_stale(lock_path: &Path, stale_after: Duration) -> bool {
    if let Ok(content) = fs::read_to_string(lock_path) {
        for line in content.lines() {
            if let Some(raw_ts) = line.trim().strip_prefix("timestamp_ms=")
                && let Ok(ts) = raw_ts.parse::<u128>()
            {
                return now_unix_ms().saturating_sub(ts) >= stale_after.as_millis();
            }
        }
    }
    // Fallback for empty or malformed lockfiles: use filesystem mtime so a brand-new
    // lockfile mid-write is never mistaken for a stale lock.
    fs::metadata(lock_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|mtime| mtime.elapsed().ok())
        .is_some_and(|age| age >= stale_after)
}

fn try_recover_stale_lock(lock_path: &Path, stale_after: Duration) {
    let recover_path = lock_path.with_file_name("manifest.lock.recover");
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&recover_path)
    {
        Ok(_) => {
            let _guard = RecoveryGuard { path: recover_path };
            if is_lock_stale(lock_path, stale_after) {
                let _ = fs::remove_file(lock_path);
            }
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            if is_lock_stale(&recover_path, stale_after) {
                let _ = fs::remove_file(&recover_path);
            }
        }
        Err(_) => {}
    }
}

pub struct PageStore {
    root: PathBuf,
    manifest: StoreManifest,
    manifest_stamp: Option<(u64, Option<SystemTime>)>,
    page_indices: HashMap<String, PageIndex>,
    legacy_index: Option<Bm25Index>,
    limits: StoreLimits,
}

impl PageStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self, String> {
        Self::open_with_limits(root, StoreLimits::default())
    }

    pub fn open_with_limits(root: impl AsRef<Path>, limits: StoreLimits) -> Result<Self, String> {
        let root = root.as_ref().to_path_buf();
        let pages_dir = root.join("pages");
        fs::create_dir_all(&pages_dir)
            .map_err(|e| format!("Failed to create store directory {}: {e}", root.display()))?;
        restrict_dir_permissions(&root);
        restrict_dir_permissions(&pages_dir);

        let manifest = read_manifest(&root)?;
        let manifest_stamp = manifest_file_stamp(&root);

        Ok(Self {
            root,
            manifest,
            manifest_stamp,
            page_indices: HashMap::new(),
            legacy_index: None,
            limits,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn limits(&self) -> &StoreLimits {
        &self.limits
    }

    pub fn set_limits(&mut self, limits: StoreLimits) {
        self.limits = limits;
    }

    /// Reload `manifest.json` if it was modified on disk by another CLI or MCP process.
    pub fn refresh(&mut self) -> Result<(), String> {
        let current_stamp = manifest_file_stamp(&self.root);
        if current_stamp == self.manifest_stamp {
            return Ok(());
        }
        self.manifest = read_manifest(&self.root)?;
        self.manifest_stamp = current_stamp;
        self.page_indices
            .retain(|id, _| self.manifest.pages.contains_key(id));
        Ok(())
    }

    pub fn ingest(
        &mut self,
        content: &str,
        label: &str,
        format_hint: Option<&str>,
    ) -> Result<IngestResult, String> {
        self.ingest_with_options(content, label, format_hint, &IngestOptions::default())
    }

    pub fn ingest_with_options(
        &mut self,
        content: &str,
        label: &str,
        format_hint: Option<&str>,
        opts: &IngestOptions<'_>,
    ) -> Result<IngestResult, String> {
        if content.len() > self.limits.max_ingest_bytes {
            return Err(format!(
                "Input '{label}' ({} bytes) exceeds max ingest limit of {} bytes (override with --max-ingest-mb or CTXPAGE_MAX_INGEST_MB)",
                content.len(),
                self.limits.max_ingest_bytes
            ));
        }

        let (effective_owned, redacted_secrets) = if opts.redact || self.limits.redact_secrets {
            let rep = redact_text(content);
            (Some(rep.text), rep.redactions)
        } else {
            (None, 0)
        };
        let effective = effective_owned.as_deref().unwrap_or(content);
        let clean_tags = normalize_tags(opts.tags);

        let sha = sha256_hex(effective.as_bytes());
        let id = format!("pg_{}", &sha[..12]);

        // Fast-path dedup check before compressing, verified again under manifest.lock.
        if self.manifest.pages.contains_key(&id) {
            let _lock = ManifestLock::acquire(&self.root)?;
            self.manifest = read_manifest(&self.root)?;
            if let Some(existing) = self.manifest.pages.get_mut(&id) {
                for t in &clean_tags {
                    if !existing.tags.contains(t) && existing.tags.len() < 16 {
                        existing.tags.push(t.clone());
                    }
                }
                let page_clone = existing.clone();
                let summary_tokens = estimate_tokens(&page_clone.summary);
                let reduction_pct = compute_reduction_pct(page_clone.raw_tokens, summary_tokens);
                self.manifest.total_delivered_tokens_ever += summary_tokens;
                self.persist_manifest_locked()?;
                return Ok(IngestResult {
                    page: page_clone,
                    deduplicated: true,
                    summary_tokens,
                    reduction_pct,
                    redacted_secrets,
                });
            }
        }

        let format = detect_format(effective, label, format_hint);
        let raw_bytes = effective.len();
        let raw_tokens = estimate_tokens(effective);
        let line_count = effective.lines().count();
        let summary = summarize_content(effective, format, label);
        let summary_tokens = estimate_tokens(&summary);

        let compressed = compress_zlib(effective.as_bytes())?;
        let compressed_bytes = compressed.len();
        let page_index = PageIndex::build(&id, effective);
        let chunk_count = page_index.chunks.len();
        let idx_json = serde_json::to_vec(&page_index)
            .map_err(|e| format!("Failed to serialize page index {id}: {e}"))?;
        let compressed_idx = compress_zlib(&idx_json)?;

        // Write immutable content-addressed page + per-page index before taking manifest.lock.
        atomic_write(&self.page_file(&id), &compressed)?;
        atomic_write(&self.page_index_file(&id), &compressed_idx)?;

        let created_unix_ms = now_unix_ms();

        let meta = PageMeta {
            id: id.clone(),
            label: label.to_string(),
            format,
            sha256: sha,
            raw_bytes,
            compressed_bytes,
            raw_tokens,
            line_count,
            chunk_count,
            created_unix_ms,
            summary,
            tags: clean_tags.clone(),
        };

        let result = {
            let _lock = ManifestLock::acquire(&self.root)?;
            self.manifest = read_manifest(&self.root)?;
            if let Some(existing) = self.manifest.pages.get_mut(&id) {
                for t in &clean_tags {
                    if !existing.tags.contains(t) && existing.tags.len() < 16 {
                        existing.tags.push(t.clone());
                    }
                }
                let existing_clone = existing.clone();
                let existing_summary_tokens = estimate_tokens(&existing_clone.summary);
                let reduction_pct =
                    compute_reduction_pct(existing_clone.raw_tokens, existing_summary_tokens);
                self.manifest.total_delivered_tokens_ever += existing_summary_tokens;
                self.persist_manifest_locked()?;
                IngestResult {
                    page: existing_clone,
                    deduplicated: true,
                    summary_tokens: existing_summary_tokens,
                    reduction_pct,
                    redacted_secrets,
                }
            } else {
                self.manifest.pages.insert(id.clone(), meta.clone());
                self.manifest.total_ingested_pages += 1;
                self.manifest.total_raw_tokens_ever += raw_tokens;
                self.manifest.total_delivered_tokens_ever += summary_tokens;
                self.persist_manifest_locked()?;
                let reduction_pct = compute_reduction_pct(raw_tokens, summary_tokens);
                IngestResult {
                    page: meta,
                    deduplicated: false,
                    summary_tokens,
                    reduction_pct,
                    redacted_secrets,
                }
            }
        };

        self.page_indices.insert(id.clone(), page_index);

        if !result.deduplicated
            && (self.limits.auto_gc_max_bytes.is_some() || self.limits.auto_gc_ttl.is_some())
        {
            let _ = self.gc_with_protected(
                &GcOptions {
                    max_bytes: self.limits.auto_gc_max_bytes,
                    older_than: self.limits.auto_gc_ttl,
                    dry_run: false,
                },
                Some(&id),
            );
        }

        Ok(result)
    }

    pub fn ingest_file(
        &mut self,
        file_path: impl AsRef<Path>,
        label: Option<&str>,
        format_hint: Option<&str>,
    ) -> Result<IngestResult, String> {
        self.ingest_file_with_options(file_path, label, format_hint, &IngestOptions::default())
    }

    pub fn ingest_file_with_options(
        &mut self,
        file_path: impl AsRef<Path>,
        label: Option<&str>,
        format_hint: Option<&str>,
        opts: &IngestOptions<'_>,
    ) -> Result<IngestResult, String> {
        let path = file_path.as_ref();
        let derived_label = label
            .map(ToString::to_string)
            .unwrap_or_else(|| path.display().to_string());
        if let Some(inspected) =
            crate::inspect::try_inspect_binary_file(path, self.limits.max_ingest_bytes)?
        {
            let effective_hint = format_hint.or(Some(inspected.format.as_str()));
            return self.ingest_with_options(&inspected.text, &derived_label, effective_hint, opts);
        }
        let content = read_text_file_bounded(path, self.limits.max_ingest_bytes)?;
        self.ingest_with_options(&content, &derived_label, format_hint, opts)
    }

    pub fn list_pages(&self) -> Vec<PageMeta> {
        self.manifest.pages.values().cloned().collect()
    }

    pub fn list_pages_filtered(
        &self,
        format: Option<FormatKind>,
        tag: Option<&str>,
    ) -> Vec<PageMeta> {
        let tag_lower = tag.map(|t| t.trim().to_ascii_lowercase());
        self.manifest
            .pages
            .values()
            .filter(|p| {
                if let Some(fmt) = format
                    && p.format != fmt
                {
                    return false;
                }
                if let Some(ref wanted_tag) = tag_lower
                    && !wanted_tag.is_empty()
                    && !p.tags.iter().any(|t| t == wanted_tag)
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect()
    }

    pub fn get_meta(&self, page_id: &str) -> Option<&PageMeta> {
        self.manifest.pages.get(page_id)
    }

    /// Return total bytes occupied on disk for `page_id` (`.zlib` content + `.idx.zlib` index).
    pub fn page_disk_bytes(&self, page_id: &str) -> u64 {
        let content_bytes = fs::metadata(self.page_file(page_id))
            .map(|m| m.len())
            .unwrap_or_else(|_| {
                self.manifest
                    .pages
                    .get(page_id)
                    .map_or(0, |m| m.compressed_bytes as u64)
            });
        let index_bytes = fs::metadata(self.page_index_file(page_id))
            .map(|m| m.len())
            .unwrap_or(0);
        content_bytes + index_bytes
    }

    pub fn load_raw(&self, page_id: &str) -> Result<String, String> {
        if !is_valid_page_id(page_id) || !self.manifest.pages.contains_key(page_id) {
            return Err(format!("Page not found: {page_id}"));
        }
        let data = fs::read(self.page_file(page_id))
            .map_err(|e| format!("Failed to read page {page_id}: {e}"))?;
        let raw = decompress_zlib_bounded(&data, self.max_decompress_bytes())?;
        String::from_utf8(raw).map_err(|e| format!("Page {page_id} is not valid UTF-8: {e}"))
    }

    pub fn search(
        &mut self,
        query: &str,
        page_id: Option<&str>,
        mode: &str,
        limit: usize,
        context_lines: usize,
    ) -> Result<Vec<SearchHit>, String> {
        self.search_with_options(
            query,
            &SearchOptions {
                page_id,
                mode,
                limit,
                context_lines,
                format: None,
                tag: None,
                redact: false,
            },
        )
    }

    pub fn search_with_options(
        &mut self,
        query: &str,
        opts: &SearchOptions<'_>,
    ) -> Result<Vec<SearchHit>, String> {
        self.refresh()?;
        let limit = opts.limit.clamp(1, 50);
        let target_ids = self.resolve_target_page_ids(opts.page_id, opts.format, opts.tag)?;
        let mut hits = match opts.mode.to_ascii_lowercase().as_str() {
            "regex" => self.search_regex(query, &target_ids, limit, opts.context_lines)?,
            _ => self.search_bm25(query, &target_ids, limit, opts.context_lines)?,
        };

        if opts.redact || self.limits.redact_secrets {
            for hit in &mut hits {
                hit.snippet = redact_text(&hit.snippet).text;
            }
        }

        let delivered: usize = hits.iter().map(|h| estimate_tokens(&h.snippet)).sum();
        self.record_delivered_tokens(delivered)?;
        Ok(hits)
    }

    fn resolve_target_page_ids(
        &self,
        page_id: Option<&str>,
        format: Option<FormatKind>,
        tag: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let tag_lower = tag.map(|t| t.trim().to_ascii_lowercase());
        if let Some(pid) = page_id {
            let Some(meta) = self.manifest.pages.get(pid) else {
                return Err(format!("Page not found: {pid}"));
            };
            if let Some(fmt) = format
                && meta.format != fmt
            {
                return Ok(Vec::new());
            }
            if let Some(ref wanted_tag) = tag_lower
                && !wanted_tag.is_empty()
                && !meta.tags.iter().any(|t| t == wanted_tag)
            {
                return Ok(Vec::new());
            }
            return Ok(vec![pid.to_string()]);
        }

        Ok(self
            .manifest
            .pages
            .values()
            .filter(|meta| {
                if let Some(fmt) = format
                    && meta.format != fmt
                {
                    return false;
                }
                if let Some(ref wanted_tag) = tag_lower
                    && !wanted_tag.is_empty()
                    && !meta.tags.iter().any(|t| t == wanted_tag)
                {
                    return false;
                }
                true
            })
            .map(|m| m.id.clone())
            .collect())
    }

    fn load_page_index(&mut self, page_id: &str) -> Result<(), String> {
        if self.page_indices.contains_key(page_id) {
            return Ok(());
        }

        let idx_path = self.page_index_file(page_id);
        if idx_path.exists() {
            let compressed = fs::read(&idx_path)
                .map_err(|e| format!("Failed to read page index {page_id}: {e}"))?;
            let raw = decompress_zlib_bounded(&compressed, self.max_decompress_bytes())?;
            let parsed: PageIndex = serde_json::from_slice(&raw)
                .map_err(|e| format!("Failed to parse page index {page_id}: {e}"))?;
            self.page_indices.insert(page_id.to_string(), parsed);
            return Ok(());
        }

        // Backward compatibility: fall back to legacy monolithic `index.json` if present.
        let legacy_path = self.root.join("index.json");
        if legacy_path.exists() {
            if self.legacy_index.is_none() {
                let data = fs::read_to_string(&legacy_path)
                    .map_err(|e| format!("Failed to read legacy index.json: {e}"))?;
                let parsed: Bm25Index = serde_json::from_str(&data).unwrap_or_default();
                self.legacy_index = Some(parsed);
            }
            if let Some(ref legacy) = self.legacy_index
                && let Some(extracted) = legacy.extract_page_index(page_id)
            {
                self.page_indices.insert(page_id.to_string(), extracted);
                return Ok(());
            }
        }

        // Last-resort recovery: rebuild in-memory index from stored `.zlib` content.
        let raw = self.load_raw(page_id)?;
        let rebuilt = PageIndex::build(page_id, &raw);
        self.page_indices.insert(page_id.to_string(), rebuilt);
        Ok(())
    }

    fn search_bm25(
        &mut self,
        query: &str,
        target_ids: &[String],
        limit: usize,
        context_lines: usize,
    ) -> Result<Vec<SearchHit>, String> {
        if target_ids.is_empty() {
            return Ok(Vec::new());
        }

        for pid in target_ids {
            self.load_page_index(pid)?;
        }

        let refs: Vec<&PageIndex> = target_ids
            .iter()
            .filter_map(|pid| self.page_indices.get(pid))
            .collect();
        let parsed = parse_search_query(query);
        let candidate_limit = if parsed.phrases.is_empty() {
            limit
        } else {
            (limit * 4).clamp(limit, 100)
        };
        let ranked = search_page_indices(&refs, query, candidate_limit);

        let mut page_cache: BTreeMap<String, String> = BTreeMap::new();
        let mut hits = Vec::with_capacity(limit);

        for (chunk, mut score) in ranked {
            let Some(meta) = self.manifest.pages.get(&chunk.page_id) else {
                continue;
            };
            if !page_cache.contains_key(&chunk.page_id) {
                let raw = self.load_raw(&chunk.page_id)?;
                page_cache.insert(chunk.page_id.clone(), raw);
            }
            let raw = &page_cache[&chunk.page_id];
            let lines: Vec<&str> = raw.lines().collect();
            let c_start = chunk.start_line.saturating_sub(1).min(lines.len());
            let c_end = chunk.end_line.min(lines.len());
            if c_start >= c_end {
                continue;
            }

            // If exact `"phrase"` queries were given, require all phrases in this chunk and boost score.
            if !parsed.phrases.is_empty() {
                let chunk_lower = lines[c_start..c_end].join("\n").to_ascii_lowercase();
                if !parsed
                    .phrases
                    .iter()
                    .all(|phrase| chunk_lower.contains(phrase.as_str()))
                {
                    continue;
                }
                score = ((score * 1.5) * 1000.0).round() / 1000.0;
            }

            // Focus snippet around the highest-matching line inside this chunk to minimize tokens.
            let mut best_line_idx = c_start;
            let mut best_hits = 0usize;
            for (offset, &line) in lines[c_start..c_end].iter().enumerate() {
                let lower = line.to_ascii_lowercase();
                let phrase_hits = parsed
                    .phrases
                    .iter()
                    .filter(|p| lower.contains(p.as_str()))
                    .count()
                    * 10;
                let term_hits = parsed
                    .positive_terms
                    .iter()
                    .filter(|t| lower.contains(t.as_str()))
                    .count();
                let prefix_hits = parsed
                    .prefix_terms
                    .iter()
                    .filter(|p| lower.contains(p.as_str()))
                    .count();
                let total = phrase_hits + term_hits + prefix_hits;
                if total > best_hits {
                    best_hits = total;
                    best_line_idx = c_start + offset;
                }
            }

            let radius = context_lines.clamp(0, 15);
            let s_idx = best_line_idx.saturating_sub(radius).max(c_start);
            let e_idx = (best_line_idx + radius + 1).min(c_end);

            let snippet = format_numbered_lines(&lines[s_idx..e_idx], s_idx + 1, 240);
            hits.push(SearchHit {
                page_id: chunk.page_id.clone(),
                label: meta.label.clone(),
                format: meta.format,
                start_line: s_idx + 1,
                end_line: e_idx,
                score,
                snippet,
            });
            if hits.len() >= limit {
                break;
            }
        }

        Ok(hits)
    }

    fn search_regex(
        &self,
        pattern: &str,
        target_ids: &[String],
        limit: usize,
        context_lines: usize,
    ) -> Result<Vec<SearchHit>, String> {
        let re = Regex::new(pattern).map_err(|e| format!("Invalid regex '{pattern}': {e}"))?;
        let mut hits = Vec::new();
        let radius = context_lines.clamp(0, 15);

        for pid in target_ids {
            let Some(meta) = self.manifest.pages.get(pid) else {
                return Err(format!("Page not found: {pid}"));
            };
            let raw = self.load_raw(pid)?;
            let lines: Vec<&str> = raw.lines().collect();

            let mut idx = 0;
            while idx < lines.len() && hits.len() < limit {
                if re.is_match(lines[idx]) {
                    let s_idx = idx.saturating_sub(radius);
                    let e_idx = (idx + radius + 1).min(lines.len());
                    let snippet = format_numbered_lines(&lines[s_idx..e_idx], s_idx + 1, 240);
                    hits.push(SearchHit {
                        page_id: pid.clone(),
                        label: meta.label.clone(),
                        format: meta.format,
                        start_line: s_idx + 1,
                        end_line: e_idx,
                        score: 1.0,
                        snippet,
                    });
                    idx = e_idx;
                } else {
                    idx += 1;
                }
            }
            if hits.len() >= limit {
                break;
            }
        }
        Ok(hits)
    }

    pub fn read_slice(
        &mut self,
        page_id: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
        json_path: Option<&str>,
        as_markdown: bool,
        max_tokens: usize,
    ) -> Result<ReadSlice, String> {
        self.read_page(
            page_id,
            &ReadOptions {
                start_line,
                end_line,
                tail_lines: None,
                json_path,
                grep: None,
                as_markdown,
                redact: false,
                max_tokens,
            },
        )
    }

    pub fn read_page(
        &mut self,
        page_id: &str,
        opts: &ReadOptions<'_>,
    ) -> Result<ReadSlice, String> {
        self.refresh()?;
        let meta = self
            .manifest
            .pages
            .get(page_id)
            .cloned()
            .ok_or_else(|| format!("Page not found: {page_id}"))?;
        let raw = self.load_raw(page_id)?;
        let max_tokens = opts.max_tokens.clamp(64, 16_000);
        let should_redact = opts.redact || self.limits.redact_secrets;

        if let Some(path) = opts.json_path {
            let val = query_json_path(&raw, path)?;
            let mut pretty = serde_json::to_string_pretty(&val)
                .map_err(|e| format!("Failed to serialize JSON query result: {e}"))?;
            if should_redact {
                pretty = redact_text(&pretty).text;
            }
            let (content, truncated, delivered_tokens) = cap_to_tokens(&pretty, max_tokens);
            self.record_delivered_tokens(delivered_tokens)?;
            return Ok(ReadSlice {
                page_id: meta.id,
                label: meta.label,
                format: meta.format,
                start_line: 1,
                end_line: content.lines().count().max(1),
                total_lines: meta.line_count,
                delivered_tokens,
                truncated,
                content,
            });
        }

        let effective = if opts.as_markdown {
            crate::analyzer::html_to_markdown(&raw)
        } else {
            raw
        };
        let lines: Vec<&str> = effective.lines().collect();
        let total_lines = lines.len();
        if total_lines == 0 {
            return Ok(ReadSlice {
                page_id: meta.id,
                label: meta.label,
                format: meta.format,
                start_line: 1,
                end_line: 0,
                total_lines: 0,
                delivered_tokens: 0,
                truncated: false,
                content: String::new(),
            });
        }

        let (actual_start, actual_end, truncated, out_lines) = if let Some(grep_pat) = opts.grep {
            let re = Regex::new(grep_pat)
                .map_err(|e| format!("Invalid grep regex '{grep_pat}': {e}"))?;
            let s_line = opts.start_line.unwrap_or(1).max(1).min(total_lines);
            let e_line = opts
                .end_line
                .unwrap_or(total_lines)
                .max(s_line)
                .min(total_lines);

            let mut out = Vec::new();
            let mut used_tokens = 0usize;
            let mut first_kept = s_line;
            let mut last_kept = 0usize;
            let mut trunc = false;

            for (offset, &line) in lines[s_line - 1..e_line].iter().enumerate() {
                if !re.is_match(line) {
                    continue;
                }
                let line_no = s_line + offset;
                let (formatted, line_clipped) =
                    clip_line_to_token_budget(&format!("{line_no}: {line}"), max_tokens);
                let cost = estimate_tokens(&formatted) + 1;
                if used_tokens + cost > max_tokens && !out.is_empty() {
                    trunc = true;
                    break;
                }
                if out.is_empty() {
                    first_kept = line_no;
                }
                out.push(formatted);
                used_tokens += cost;
                last_kept = line_no;
                if line_clipped {
                    trunc = true;
                    break;
                }
            }
            if out.is_empty() {
                (s_line, 0, false, out)
            } else {
                (first_kept, last_kept, trunc, out)
            }
        } else if let Some(tail) = opts.tail_lines {
            let n = tail.max(1).min(total_lines);
            let s_line = total_lines - n + 1;
            let mut rev_lines = Vec::new();
            let mut used_tokens = 0usize;
            let mut first_kept = total_lines;
            let mut trunc = false;

            for line_no in (s_line..=total_lines).rev() {
                let (formatted, line_clipped) = clip_line_to_token_budget(
                    &format!("{line_no}: {}", lines[line_no - 1]),
                    max_tokens,
                );
                let cost = estimate_tokens(&formatted) + 1;
                if used_tokens + cost > max_tokens && !rev_lines.is_empty() {
                    trunc = true;
                    break;
                }
                rev_lines.push(formatted);
                used_tokens += cost;
                first_kept = line_no;
                if line_clipped {
                    trunc = true;
                    break;
                }
            }
            rev_lines.reverse();
            (first_kept, total_lines, trunc, rev_lines)
        } else {
            let s_line = opts.start_line.unwrap_or(1).max(1).min(total_lines);
            let e_line = opts
                .end_line
                .unwrap_or((s_line + 79).min(total_lines))
                .max(s_line)
                .min(total_lines);

            let mut out = Vec::new();
            let mut used_tokens = 0usize;
            let mut end_kept = s_line.saturating_sub(1);
            let mut trunc = false;

            for (offset, &line) in lines[s_line - 1..e_line].iter().enumerate() {
                let line_no = s_line + offset;
                let (formatted, line_clipped) =
                    clip_line_to_token_budget(&format!("{line_no}: {line}"), max_tokens);
                let cost = estimate_tokens(&formatted) + 1;
                if used_tokens + cost > max_tokens && !out.is_empty() {
                    trunc = true;
                    break;
                }
                out.push(formatted);
                used_tokens += cost;
                end_kept = line_no;
                if line_clipped {
                    trunc = true;
                    break;
                }
            }
            (s_line, end_kept, trunc, out)
        };

        let mut content = out_lines.join("\n");
        if should_redact {
            content = redact_text(&content).text;
        }
        let delivered_tokens = estimate_tokens(&content);
        self.record_delivered_tokens(delivered_tokens)?;

        Ok(ReadSlice {
            page_id: meta.id,
            label: meta.label,
            format: meta.format,
            start_line: actual_start,
            end_line: actual_end,
            total_lines,
            delivered_tokens,
            truncated,
            content,
        })
    }

    pub fn delete_page(&mut self, page_id: &str) -> Result<bool, String> {
        let removed = {
            let _lock = ManifestLock::acquire(&self.root)?;
            self.manifest = read_manifest(&self.root)?;
            let existed = self.manifest.pages.remove(page_id).is_some();
            if existed {
                self.persist_manifest_locked()?;
            }
            existed
        };

        if !removed {
            return Ok(false);
        }

        self.remove_page_files(page_id);
        self.page_indices.remove(page_id);
        Ok(true)
    }

    pub fn clear_all(&mut self) -> Result<usize, String> {
        let (count, ids) = {
            let _lock = ManifestLock::acquire(&self.root)?;
            self.manifest = read_manifest(&self.root)?;
            let ids: Vec<String> = self.manifest.pages.keys().cloned().collect();
            let count = ids.len();
            self.manifest.pages.clear();
            self.persist_manifest_locked()?;
            (count, ids)
        };

        for id in &ids {
            self.remove_page_files(id);
        }
        let legacy_idx = self.root.join("index.json");
        if legacy_idx.exists() {
            let _ = fs::remove_file(legacy_idx);
        }
        self.page_indices.clear();
        self.legacy_index = None;
        Ok(count)
    }

    /// Prune oldest pages first according to `older_than` and/or `max_bytes`.
    pub fn gc(&mut self, opts: &GcOptions) -> Result<GcReport, String> {
        self.gc_with_protected(opts, None)
    }

    fn gc_with_protected(
        &mut self,
        opts: &GcOptions,
        protected_id: Option<&str>,
    ) -> Result<GcReport, String> {
        if opts.max_bytes.is_none() && opts.older_than.is_none() {
            return Err(
                "Specify at least one GC policy: --max-mb <N> and/or --older-than <7d|24h|30m>"
                    .to_string(),
            );
        }

        let _lock = if opts.dry_run {
            None
        } else {
            Some(ManifestLock::acquire(&self.root)?)
        };
        self.manifest = read_manifest(&self.root)?;

        let now_ms = now_unix_ms();
        let scanned_pages = self.manifest.pages.len();

        let mut entries: Vec<(String, String, u128, u64)> = self
            .manifest
            .pages
            .values()
            .map(|p| {
                let disk = self.page_disk_bytes(&p.id);
                (p.id.clone(), p.label.clone(), p.created_unix_ms, disk)
            })
            .collect();

        // Oldest pages first; tie-break deterministically by page_id.
        entries.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));

        let mut removed_pages = Vec::new();
        let mut kept: Vec<(String, String, u128, u64)> = Vec::with_capacity(entries.len());

        if let Some(older_than) = opts.older_than {
            let max_age_ms = older_than.as_millis();
            for entry in entries {
                let is_protected = protected_id == Some(entry.0.as_str());
                if !is_protected && now_ms.saturating_sub(entry.2) >= max_age_ms {
                    removed_pages.push(GcRemovedPage {
                        id: entry.0,
                        label: entry.1,
                        created_unix_ms: entry.2,
                        disk_bytes: entry.3,
                        reason: "older_than",
                    });
                } else {
                    kept.push(entry);
                }
            }
        } else {
            kept = entries;
        }

        let mut remaining_bytes: u64 = kept.iter().map(|e| e.3).sum();
        let mut final_kept: Vec<(String, String, u128, u64)> = Vec::with_capacity(kept.len());

        if let Some(max_bytes) = opts.max_bytes {
            for entry in kept {
                let is_protected = protected_id == Some(entry.0.as_str());
                if !is_protected && remaining_bytes > max_bytes {
                    remaining_bytes = remaining_bytes.saturating_sub(entry.3);
                    removed_pages.push(GcRemovedPage {
                        id: entry.0,
                        label: entry.1,
                        created_unix_ms: entry.2,
                        disk_bytes: entry.3,
                        reason: "max_size",
                    });
                } else {
                    final_kept.push(entry);
                }
            }
        } else {
            final_kept = kept;
        }

        let freed_bytes: u64 = removed_pages.iter().map(|p| p.disk_bytes).sum();
        let remaining_pages = final_kept.len();

        if !opts.dry_run && !removed_pages.is_empty() {
            for p in &removed_pages {
                self.manifest.pages.remove(&p.id);
            }
            self.persist_manifest_locked()?;
            drop(_lock);

            for p in &removed_pages {
                self.remove_page_files(&p.id);
                self.page_indices.remove(&p.id);
            }
        }

        Ok(GcReport {
            dry_run: opts.dry_run,
            scanned_pages,
            removed_pages,
            freed_bytes,
            remaining_pages,
            remaining_bytes,
        })
    }

    pub fn telemetry(&self) -> SavingsTelemetry {
        let active_pages = self.manifest.pages.len();
        let total_raw_bytes: usize = self.manifest.pages.values().map(|p| p.raw_bytes).sum();
        let total_compressed_bytes: usize = self
            .manifest
            .pages
            .values()
            .map(|p| p.compressed_bytes)
            .sum();
        let disk_compression_ratio = if total_compressed_bytes > 0 {
            ((total_raw_bytes as f64 / total_compressed_bytes as f64) * 100.0).round() / 100.0
        } else {
            1.0
        };

        let raw_tok = self.manifest.total_raw_tokens_ever;
        let deliv_tok = self.manifest.total_delivered_tokens_ever;
        let tokens_saved = raw_tok.saturating_sub(deliv_tok);
        let reduction_pct = compute_reduction_pct(raw_tok, deliv_tok);

        let est_3 = ((tokens_saved as f64 / 1_000_000.0) * 3.0 * 10_000.0).round() / 10_000.0;
        let est_15 = ((tokens_saved as f64 / 1_000_000.0) * 15.0 * 10_000.0).round() / 10_000.0;

        SavingsTelemetry {
            total_ingested_pages: self.manifest.total_ingested_pages,
            active_pages,
            total_raw_bytes,
            total_compressed_bytes,
            disk_compression_ratio,
            total_raw_tokens: raw_tok,
            total_delivered_tokens: deliv_tok,
            tokens_saved,
            reduction_pct,
            estimated_usd_saved_at_3_per_m: est_3,
            estimated_usd_saved_at_15_per_m: est_15,
        }
    }

    fn page_file(&self, id: &str) -> PathBuf {
        self.root.join("pages").join(format!("{id}.zlib"))
    }

    /// Verify SHA-256 integrity of every stored `.zlib` payload, `.idx.zlib` index,
    /// and detect orphan files under `pages/`. When `repair` is true, rebuilds missing/corrupt
    /// indices from valid payloads, removes unrecoverable manifest entries, and cleans orphans.
    pub fn fsck(&mut self, repair: bool) -> Result<FsckReport, String> {
        let _lock = if repair {
            Some(ManifestLock::acquire(&self.root)?)
        } else {
            None
        };
        self.manifest = read_manifest(&self.root)?;

        let mut report = FsckReport {
            checked_pages: self.manifest.pages.len(),
            ..Default::default()
        };

        let mut broken_ids: Vec<String> = Vec::new();
        let mut rebuild_ids: Vec<(String, String)> = Vec::new();

        for (id, meta) in &self.manifest.pages {
            let payload_path = self.page_file(id);
            if !payload_path.exists() {
                report.missing_payloads.push(id.clone());
                broken_ids.push(id.clone());
                continue;
            }
            let max_dec = self.max_decompress_bytes();
            let raw_text = match fs::read(&payload_path)
                .map_err(|e| e.to_string())
                .and_then(|bytes| decompress_zlib_bounded(&bytes, max_dec))
                .and_then(|raw| String::from_utf8(raw).map_err(|e| e.to_string()))
            {
                Ok(text) => {
                    let actual_sha = sha256_hex(text.as_bytes());
                    if actual_sha != meta.sha256 {
                        report.sha256_mismatches.push(id.clone());
                        broken_ids.push(id.clone());
                        continue;
                    }
                    text
                }
                Err(_) => {
                    report.sha256_mismatches.push(id.clone());
                    broken_ids.push(id.clone());
                    continue;
                }
            };

            let idx_path = self.page_index_file(id);
            let idx_ok = idx_path.exists()
                && fs::read(&idx_path)
                    .ok()
                    .and_then(|c| decompress_zlib_bounded(&c, max_dec).ok())
                    .and_then(|raw| serde_json::from_slice::<PageIndex>(&raw).ok())
                    .is_some();
            if !idx_ok {
                report.missing_or_corrupt_indices.push(id.clone());
                if repair {
                    rebuild_ids.push((id.clone(), raw_text));
                }
            } else {
                report.ok_pages += 1;
            }
        }

        // Scan `pages/` for orphan files not belonging to any active page in manifest.json.
        let mut expected_files: HashSet<String> = HashSet::new();
        for id in self.manifest.pages.keys() {
            expected_files.insert(format!("{id}.zlib"));
            expected_files.insert(format!("{id}.idx.zlib"));
        }
        let pages_dir = self.root.join("pages");
        let mut orphan_paths: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = fs::read_dir(&pages_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && let Some(name) = path.file_name().and_then(|n| n.to_str())
                    && !expected_files.contains(name)
                {
                    report.orphan_files.push(name.to_string());
                    orphan_paths.push(path);
                }
            }
        }
        report.orphan_files.sort();

        if repair {
            for (id, raw_text) in rebuild_ids {
                let rebuilt = PageIndex::build(&id, &raw_text);
                let idx_json = serde_json::to_vec(&rebuilt)
                    .map_err(|e| format!("Failed to serialize rebuilt index {id}: {e}"))?;
                let compressed_idx = compress_zlib(&idx_json)?;
                atomic_write(&self.page_index_file(&id), &compressed_idx)?;
                self.page_indices.insert(id, rebuilt);
                report.repaired_indices += 1;
                report.ok_pages += 1;
            }

            if !broken_ids.is_empty() {
                for id in &broken_ids {
                    self.manifest.pages.remove(id);
                    self.remove_page_files(id);
                    self.page_indices.remove(id);
                    report.removed_broken_pages += 1;
                }
                self.persist_manifest_locked()?;
            }

            for path in orphan_paths {
                if fs::remove_file(&path).is_ok() {
                    report.removed_orphans += 1;
                }
            }
        }

        Ok(report)
    }

    fn max_decompress_bytes(&self) -> usize {
        self.limits
            .max_ingest_bytes
            .max(DEFAULT_MAX_INGEST_BYTES)
            .saturating_mul(2)
            .min(256 * 1024 * 1024)
    }

    fn page_index_file(&self, id: &str) -> PathBuf {
        self.root.join("pages").join(format!("{id}.idx.zlib"))
    }

    fn remove_page_files(&self, id: &str) {
        if !is_valid_page_id(id) {
            return;
        }
        let data_path = self.page_file(id);
        if data_path.exists() {
            let _ = fs::remove_file(data_path);
        }
        let idx_path = self.page_index_file(id);
        if idx_path.exists() {
            let _ = fs::remove_file(idx_path);
        }
    }

    fn record_delivered_tokens(&mut self, delta: usize) -> Result<(), String> {
        let _lock = ManifestLock::acquire(&self.root)?;
        self.manifest = read_manifest(&self.root)?;
        self.manifest.total_delivered_tokens_ever += delta;
        self.persist_manifest_locked()
    }

    fn persist_manifest_locked(&mut self) -> Result<(), String> {
        self.manifest.schema_version = SCHEMA_VERSION;
        let json = serde_json::to_vec_pretty(&self.manifest)
            .map_err(|e| format!("Failed to serialize manifest: {e}"))?;
        atomic_write_durable(&self.root.join("manifest.json"), &json)?;
        self.manifest_stamp = manifest_file_stamp(&self.root);
        Ok(())
    }
}

pub(crate) fn is_valid_page_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn normalize_tags(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let cleaned = item.trim().to_ascii_lowercase();
        if cleaned.is_empty() || cleaned.len() > 48 {
            continue;
        }
        if !out.contains(&cleaned) {
            out.push(cleaned);
            if out.len() >= 16 {
                break;
            }
        }
    }
    out
}

/// Parse human duration strings like `7d`, `24h`, `30m`, `45s`, `2w`.
pub fn parse_duration_spec(spec: &str) -> Result<Duration, String> {
    let trimmed = spec.trim();
    let Some((split_idx, _)) = trimmed.char_indices().next_back() else {
        return Err(format!(
            "Invalid duration '{spec}'. Expected <number><unit> (e.g. 7d, 24h, 30m, 45s)"
        ));
    };
    if split_idx == 0 {
        return Err(format!(
            "Invalid duration '{spec}'. Expected <number><unit> (e.g. 7d, 24h, 30m, 45s)"
        ));
    }
    let (num_part, unit_part) = trimmed.split_at(split_idx);
    let value: u64 = num_part.parse().map_err(|_| {
        format!("Invalid duration '{spec}'. Expected a non-negative integer followed by s/m/h/d/w")
    })?;

    let multiplier: u64 = match unit_part.to_ascii_lowercase().as_str() {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => {
            return Err(format!(
                "Unknown duration unit '{unit_part}' in '{spec}'. Valid units: s, m, h, d, w"
            ));
        }
    };

    let secs = value
        .checked_mul(multiplier)
        .ok_or_else(|| format!("Duration '{spec}' overflows supported range"))?;
    Ok(Duration::from_secs(secs))
}

/// Read a UTF-8 text file (transparently decompressing `.gz` / gzip magic header)
/// while enforcing a strict maximum byte limit to avoid OOM or gzip bombs.
pub fn read_text_file_bounded(path: &Path, max_bytes: usize) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|e| format!("Failed to read file {}: {e}", path.display()))?;

    let mut magic = [0u8; 2];
    let mut n = 0usize;
    while n < magic.len() {
        match file.read(&mut magic[n..]) {
            Ok(0) => break,
            Ok(read) => n += read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("Failed to read file {}: {e}", path.display())),
        }
    }
    let is_gzip = (n == 2 && magic == [0x1f, 0x8b])
        || path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("gz"));

    let combined = io::Cursor::new(&magic[..n]).chain(file);
    let limit_u64 = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();

    if is_gzip {
        let mut decoder = MultiGzDecoder::new(combined).take(limit_u64);
        decoder
            .read_to_end(&mut buf)
            .map_err(|e| format!("Failed to decompress gzip file {}: {e}", path.display()))?;
    } else {
        let mut limited = combined.take(limit_u64);
        limited
            .read_to_end(&mut buf)
            .map_err(|e| format!("Failed to read file {}: {e}", path.display()))?;
    }

    if buf.len() > max_bytes {
        return Err(format!(
            "File {} exceeds max ingest limit of {} bytes (override with --max-ingest-mb or CTXPAGE_MAX_INGEST_MB)",
            path.display(),
            max_bytes
        ));
    }

    String::from_utf8(buf).map_err(|e| format!("File {} is not valid UTF-8: {e}", path.display()))
}

fn manifest_file_stamp(root: &Path) -> Option<(u64, Option<SystemTime>)> {
    let meta = fs::metadata(root.join("manifest.json")).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

fn read_manifest(root: &Path) -> Result<StoreManifest, String> {
    let manifest_path = root.join("manifest.json");
    if manifest_path.exists() {
        let data = fs::read_to_string(&manifest_path)
            .map_err(|e| format!("Failed to read manifest: {e}"))?;
        if data.trim().is_empty() {
            return Ok(StoreManifest::default());
        }
        let manifest: StoreManifest = serde_json::from_str(&data).map_err(|e| {
            format!(
                "Corrupt manifest {}: {e} (refusing to overwrite existing store metadata)",
                manifest_path.display()
            )
        })?;
        for (key, meta) in &manifest.pages {
            if !is_valid_page_id(key) || !is_valid_page_id(&meta.id) || key != &meta.id {
                return Err(format!(
                    "Invalid page_id '{}' in manifest {} (possible tampering or path traversal)",
                    key,
                    manifest_path.display()
                ));
            }
        }
        Ok(manifest)
    } else {
        Ok(StoreManifest::default())
    }
}

fn now_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut s = String::with_capacity(64);
    for b in digest {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn compress_zlib(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder
        .write_all(data)
        .map_err(|e| format!("Compression error: {e}"))?;
    encoder
        .finish()
        .map_err(|e| format!("Compression finish error: {e}"))
}

fn decompress_zlib_bounded(data: &[u8], max_bytes: usize) -> Result<Vec<u8>, String> {
    let limit = (max_bytes as u64).saturating_add(1);
    let mut decoder = ZlibDecoder::new(data).take(limit);
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| format!("Decompression error: {e}"))?;
    if out.len() > max_bytes {
        return Err(format!(
            "Decompressed payload exceeds safety limit of {max_bytes} bytes"
        ));
    }
    Ok(out)
}

pub(crate) fn restrict_dir_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn restrict_file_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    atomic_write_inner(path, bytes, false)
}

pub(crate) fn atomic_write_durable(path: &Path, bytes: &[u8]) -> Result<(), String> {
    atomic_write_inner(path, bytes, true)
}

fn atomic_write_inner(path: &Path, bytes: &[u8], sync: bool) -> Result<(), String> {
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ctxpage");
    let tmp = path.with_file_name(format!(".{base_name}.{pid}.{seq}.tmp"));

    let write_res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        restrict_file_permissions(&tmp);
        f.write_all(bytes)?;
        if sync {
            f.sync_all()?;
        }
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Write failed for {}: {err}", tmp.display()));
    }

    let mut attempts = 0;
    loop {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied && attempts < 3 => {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(err) => {
                let _ = fs::remove_file(&tmp);
                return Err(format!("Rename failed for {}: {err}", path.display()));
            }
        }
    }
}

fn clip_line_to_token_budget(line: &str, max_tokens: usize) -> (String, bool) {
    if estimate_tokens(line) <= max_tokens {
        return (line.to_string(), false);
    }
    // Conservative char budget (~3.5 chars/token, leaving room for truncation notice).
    let max_chars = max_tokens.saturating_mul(3).max(64);
    let clipped: String = line.chars().take(max_chars).collect();
    (
        format!("{clipped}... [line truncated at ~{max_tokens} token cap]"),
        true,
    )
}

fn format_numbered_lines(lines: &[&str], start_line: usize, max_chars_per_line: usize) -> String {
    let mut out = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let clipped: String = if line.chars().count() > max_chars_per_line {
            let mut s: String = line.chars().take(max_chars_per_line).collect();
            s.push_str("...");
            s
        } else {
            (*line).to_string()
        };
        out.push(format!("{}: {clipped}", start_line + i));
    }
    out.join("\n")
}

fn cap_to_tokens(text: &str, max_tokens: usize) -> (String, bool, usize) {
    let total = estimate_tokens(text);
    if total <= max_tokens {
        return (text.to_string(), false, total);
    }
    let mut out = Vec::new();
    let mut used = 0usize;
    for line in text.lines() {
        let (clipped, was_clipped) = clip_line_to_token_budget(line, max_tokens);
        let cost = estimate_tokens(&clipped) + 1;
        if used + cost > max_tokens && !out.is_empty() {
            break;
        }
        out.push(clipped);
        used += cost;
        if was_clipped {
            break;
        }
    }
    let joined = format!(
        "{}\n... [truncated at ~{max_tokens} token cap]",
        out.join("\n")
    );
    let final_tok = estimate_tokens(&joined);
    (joined, true, final_tok)
}

pub fn compute_reduction_pct(raw_tokens: usize, delivered_tokens: usize) -> f64 {
    if raw_tokens == 0 {
        return 0.0;
    }
    let saved = raw_tokens.saturating_sub(delivered_tokens) as f64;
    ((saved / raw_tokens as f64) * 10_000.0).round() / 100.0
}
