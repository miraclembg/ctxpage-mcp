use crate::analyzer::{detect_format, estimate_tokens, query_json_path, summarize_content};
use crate::index::Bm25Index;
use crate::types::{IngestResult, PageMeta, ReadSlice, SavingsTelemetry, SearchHit};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoreManifest {
    pages: BTreeMap<String, PageMeta>,
    total_ingested_pages: usize,
    total_raw_tokens_ever: usize,
    total_delivered_tokens_ever: usize,
}

pub struct PageStore {
    root: PathBuf,
    manifest: StoreManifest,
    index: Bm25Index,
}

impl PageStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self, String> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(root.join("pages"))
            .map_err(|e| format!("Failed to create store directory {}: {e}", root.display()))?;

        let manifest_path = root.join("manifest.json");
        let manifest: StoreManifest = if manifest_path.exists() {
            let data = fs::read_to_string(&manifest_path)
                .map_err(|e| format!("Failed to read manifest: {e}"))?;
            serde_json::from_str(&data).unwrap_or_default()
        } else {
            StoreManifest::default()
        };

        let index_path = root.join("index.json");
        let index: Bm25Index = if index_path.exists() {
            let data = fs::read_to_string(&index_path)
                .map_err(|e| format!("Failed to read index: {e}"))?;
            serde_json::from_str(&data).unwrap_or_default()
        } else {
            Bm25Index::new()
        };

        Ok(Self {
            root,
            manifest,
            index,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn ingest(
        &mut self,
        content: &str,
        label: &str,
        format_hint: Option<&str>,
    ) -> Result<IngestResult, String> {
        let sha = sha256_hex(content.as_bytes());
        let id = format!("pg_{}", &sha[..12]);

        if let Some(existing) = self.manifest.pages.get(&id).cloned() {
            let summary_tokens = estimate_tokens(&existing.summary);
            let reduction_pct = compute_reduction_pct(existing.raw_tokens, summary_tokens);
            self.manifest.total_delivered_tokens_ever += summary_tokens;
            self.persist_manifest()?;
            return Ok(IngestResult {
                page: existing,
                deduplicated: true,
                summary_tokens,
                reduction_pct,
            });
        }

        let format = detect_format(content, label, format_hint);
        let raw_bytes = content.len();
        let raw_tokens = estimate_tokens(content);
        let line_count = content.lines().count();
        let summary = summarize_content(content, format, label);
        let summary_tokens = estimate_tokens(&summary);

        let compressed = compress_zlib(content.as_bytes())?;
        let compressed_bytes = compressed.len();
        let page_path = self.page_file(&id);
        atomic_write(&page_path, &compressed)?;

        let chunk_count = self.index.add_page(&id, content);

        let created_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);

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
        };

        self.manifest.pages.insert(id, meta.clone());
        self.manifest.total_ingested_pages += 1;
        self.manifest.total_raw_tokens_ever += raw_tokens;
        self.manifest.total_delivered_tokens_ever += summary_tokens;
        self.persist_all()?;

        let reduction_pct = compute_reduction_pct(raw_tokens, summary_tokens);
        Ok(IngestResult {
            page: meta,
            deduplicated: false,
            summary_tokens,
            reduction_pct,
        })
    }

    pub fn ingest_file(
        &mut self,
        file_path: impl AsRef<Path>,
        label: Option<&str>,
        format_hint: Option<&str>,
    ) -> Result<IngestResult, String> {
        let path = file_path.as_ref();
        let content = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read file {}: {e}", path.display()))?;
        let derived_label = label
            .map(ToString::to_string)
            .unwrap_or_else(|| path.display().to_string());
        self.ingest(&content, &derived_label, format_hint)
    }

    pub fn list_pages(&self) -> Vec<PageMeta> {
        self.manifest.pages.values().cloned().collect()
    }

    pub fn get_meta(&self, page_id: &str) -> Option<&PageMeta> {
        self.manifest.pages.get(page_id)
    }

    pub fn load_raw(&self, page_id: &str) -> Result<String, String> {
        if !self.manifest.pages.contains_key(page_id) {
            return Err(format!("Page not found: {page_id}"));
        }
        let data = fs::read(self.page_file(page_id))
            .map_err(|e| format!("Failed to read page {page_id}: {e}"))?;
        let raw = decompress_zlib(&data)?;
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
        let limit = limit.clamp(1, 50);
        let hits = match mode.to_ascii_lowercase().as_str() {
            "regex" => self.search_regex(query, page_id, limit, context_lines)?,
            _ => self.search_bm25(query, page_id, limit, context_lines)?,
        };

        let delivered: usize = hits.iter().map(|h| estimate_tokens(&h.snippet)).sum();
        self.manifest.total_delivered_tokens_ever += delivered;
        self.persist_manifest()?;
        Ok(hits)
    }

    fn search_bm25(
        &self,
        query: &str,
        page_id: Option<&str>,
        limit: usize,
        context_lines: usize,
    ) -> Result<Vec<SearchHit>, String> {
        let ranked = self.index.search(query, page_id, limit);
        let mut page_cache: BTreeMap<String, String> = BTreeMap::new();
        let mut hits = Vec::with_capacity(ranked.len());
        let q_lower: Vec<String> = crate::index::tokenize_terms(query);

        for (chunk, score) in ranked {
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

            // Focus snippet around the highest-matching line inside this chunk to minimize tokens
            let mut best_line_idx = c_start;
            let mut best_hits = 0usize;
            for (offset, &line) in lines[c_start..c_end].iter().enumerate() {
                let lower = line.to_ascii_lowercase();
                let count = q_lower
                    .iter()
                    .filter(|t| lower.contains(t.as_str()))
                    .count();
                if count > best_hits {
                    best_hits = count;
                    best_line_idx = c_start + offset;
                }
            }

            let radius = context_lines.clamp(1, 15);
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
        }

        Ok(hits)
    }

    fn search_regex(
        &self,
        pattern: &str,
        page_id: Option<&str>,
        limit: usize,
        context_lines: usize,
    ) -> Result<Vec<SearchHit>, String> {
        let re = Regex::new(pattern).map_err(|e| format!("Invalid regex '{pattern}': {e}"))?;
        let mut hits = Vec::new();
        let radius = context_lines.clamp(0, 15);

        let target_ids: Vec<String> = match page_id {
            Some(pid) => vec![pid.to_string()],
            None => self.manifest.pages.keys().cloned().collect(),
        };

        for pid in target_ids {
            let Some(meta) = self.manifest.pages.get(&pid) else {
                return Err(format!("Page not found: {pid}"));
            };
            let raw = self.load_raw(&pid)?;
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
        let meta = self
            .manifest
            .pages
            .get(page_id)
            .cloned()
            .ok_or_else(|| format!("Page not found: {page_id}"))?;
        let raw = self.load_raw(page_id)?;
        let max_tokens = max_tokens.clamp(64, 16_000);

        if let Some(path) = json_path {
            let val = query_json_path(&raw, path)?;
            let pretty = serde_json::to_string_pretty(&val)
                .map_err(|e| format!("Failed to serialize JSON query result: {e}"))?;
            let (content, truncated, delivered_tokens) = cap_to_tokens(&pretty, max_tokens);
            self.manifest.total_delivered_tokens_ever += delivered_tokens;
            self.persist_manifest()?;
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

        let effective = if as_markdown {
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

        let s_line = start_line.unwrap_or(1).max(1).min(total_lines);
        let e_line = end_line
            .unwrap_or((s_line + 79).min(total_lines))
            .max(s_line)
            .min(total_lines);

        let mut out_lines = Vec::new();
        let mut used_tokens = 0usize;
        let mut actual_end = s_line.saturating_sub(1);
        let mut truncated = false;

        for (offset, &line) in lines[s_line - 1..e_line].iter().enumerate() {
            let line_no = s_line + offset;
            let formatted = format!("{line_no}: {line}");
            let cost = estimate_tokens(&formatted) + 1;
            if used_tokens + cost > max_tokens && !out_lines.is_empty() {
                truncated = true;
                break;
            }
            out_lines.push(formatted);
            used_tokens += cost;
            actual_end = line_no;
        }

        let content = out_lines.join("\n");
        let delivered_tokens = estimate_tokens(&content);
        self.manifest.total_delivered_tokens_ever += delivered_tokens;
        self.persist_manifest()?;

        Ok(ReadSlice {
            page_id: meta.id,
            label: meta.label,
            format: meta.format,
            start_line: s_line,
            end_line: actual_end,
            total_lines,
            delivered_tokens,
            truncated,
            content,
        })
    }

    pub fn delete_page(&mut self, page_id: &str) -> Result<bool, String> {
        if self.manifest.pages.remove(page_id).is_none() {
            return Ok(false);
        }
        let path = self.page_file(page_id);
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        self.index.remove_page(page_id);
        self.persist_all()?;
        Ok(true)
    }

    pub fn clear_all(&mut self) -> Result<usize, String> {
        let count = self.manifest.pages.len();
        for id in self.manifest.pages.keys() {
            let path = self.page_file(id);
            if path.exists() {
                let _ = fs::remove_file(path);
            }
        }
        self.manifest.pages.clear();
        self.index.clear();
        self.persist_all()?;
        Ok(count)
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

    fn persist_manifest(&self) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(&self.manifest)
            .map_err(|e| format!("Failed to serialize manifest: {e}"))?;
        atomic_write(&self.root.join("manifest.json"), &json)
    }

    fn persist_all(&self) -> Result<(), String> {
        self.persist_manifest()?;
        let idx = serde_json::to_vec(&self.index)
            .map_err(|e| format!("Failed to serialize index: {e}"))?;
        atomic_write(&self.root.join("index.json"), &idx)
    }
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

fn decompress_zlib(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoder = ZlibDecoder::new(data);
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| format!("Decompression error: {e}"))?;
    Ok(out)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes).map_err(|e| format!("Write failed for {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("Rename failed for {}: {e}", path.display()))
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
        let cost = estimate_tokens(line) + 1;
        if used + cost > max_tokens && !out.is_empty() {
            break;
        }
        out.push(line);
        used += cost;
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
