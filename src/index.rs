use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const DEFAULT_CHUNK_LINES: usize = 64;
pub const DEFAULT_OVERLAP_LINES: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkRecord {
    pub page_id: String,
    pub start_line: usize,
    pub end_line: usize,
    pub token_len: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageChunk {
    pub start_line: usize,
    pub end_line: usize,
    pub token_len: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageIndex {
    pub page_id: String,
    pub chunks: Vec<PageChunk>,
    /// term -> list of (local_chunk_idx, term_freq)
    pub postings: HashMap<String, Vec<(usize, u32)>>,
    pub total_chunk_tokens: usize,
}

impl PageIndex {
    /// Split `content` into overlapping line chunks and build a self-contained per-page BM25 index.
    pub fn build(page_id: &str, content: &str) -> Self {
        let lines: Vec<&str> = content.lines().collect();
        let mut idx = Self {
            page_id: page_id.to_string(),
            chunks: Vec::new(),
            postings: HashMap::new(),
            total_chunk_tokens: 0,
        };
        if lines.is_empty() {
            return idx;
        }

        let step = DEFAULT_CHUNK_LINES
            .saturating_sub(DEFAULT_OVERLAP_LINES)
            .max(1);
        let mut start = 0;

        while start < lines.len() {
            let end = (start + DEFAULT_CHUNK_LINES).min(lines.len());
            let mut tf: HashMap<String, u32> = HashMap::new();
            let mut token_len = 0usize;

            for &line in &lines[start..end] {
                for term in tokenize_terms(line) {
                    token_len += 1;
                    *tf.entry(term).or_insert(0) += 1;
                }
            }

            let chunk_idx = idx.chunks.len();
            idx.chunks.push(PageChunk {
                start_line: start + 1,
                end_line: end,
                token_len,
            });
            idx.total_chunk_tokens += token_len;

            for (term, freq) in tf {
                idx.postings
                    .entry(term)
                    .or_default()
                    .push((chunk_idx, freq));
            }

            if end == lines.len() {
                break;
            }
            start += step;
        }

        idx
    }
}

#[derive(Debug, Clone, Default)]
pub struct ParsedQuery {
    pub positive_terms: Vec<String>,
    pub prefix_terms: Vec<String>,
    pub excluded_terms: Vec<String>,
    pub phrases: Vec<String>,
}

/// Parse BM25 search query supporting `"exact phrase"`, `-exclude`, and `prefix*`.
pub fn parse_search_query(query: &str) -> ParsedQuery {
    let mut parsed = ParsedQuery::default();
    let chars: Vec<char> = query.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }

        if chars[i] == '"' {
            i += 1;
            let start = i;
            while i < chars.len() && chars[i] != '"' {
                i += 1;
            }
            let phrase: String = chars[start..i].iter().collect();
            if i < chars.len() && chars[i] == '"' {
                i += 1;
            }
            let trimmed = phrase.trim();
            if !trimmed.is_empty() {
                parsed.phrases.push(trimmed.to_ascii_lowercase());
                parsed.positive_terms.extend(tokenize_terms(trimmed));
            }
            continue;
        }

        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        let raw_tok: String = chars[start..i].iter().collect();

        if let Some(neg) = raw_tok.strip_prefix('-')
            && neg.chars().next().is_some_and(char::is_alphanumeric)
        {
            parsed.excluded_terms.extend(tokenize_terms(neg));
            continue;
        }

        if let Some(stem) = raw_tok.strip_suffix('*')
            && !stem.is_empty()
        {
            let lowered = stem.to_ascii_lowercase();
            let clean: String = lowered.chars().filter(|c| c.is_alphanumeric()).collect();
            if clean.chars().count() >= 2 {
                parsed.prefix_terms.push(clean);
                continue;
            }
        }

        parsed.positive_terms.extend(tokenize_terms(&raw_tok));
    }

    parsed
}

/// BM25+ search across one or more per-page indices, supporting `"exact phrase"`,
/// `-exclude`, and `prefix*`. Returns `(ChunkRecord, score)` sorted descending.
pub fn search_page_indices(
    pages: &[&PageIndex],
    query: &str,
    limit: usize,
) -> Vec<(ChunkRecord, f64)> {
    if pages.is_empty() || limit == 0 {
        return Vec::new();
    }
    let total_chunks: usize = pages.iter().map(|p| p.chunks.len()).sum();
    if total_chunks == 0 {
        return Vec::new();
    }
    let parsed = parse_search_query(query);
    if parsed.positive_terms.is_empty() && parsed.prefix_terms.is_empty() {
        return Vec::new();
    }

    let n_docs = total_chunks as f64;
    let total_tokens: usize = pages.iter().map(|p| p.total_chunk_tokens).sum();
    let avg_dl = (total_tokens as f64 / n_docs).max(1.0);
    let k1 = 1.5_f64;
    let b = 0.75_f64;
    let bm25_plus_delta = 0.5_f64;

    // Expand prefix* terms deterministically (bounded per prefix to keep latency predictable).
    let mut expanded_terms: Vec<String> = parsed.positive_terms;
    for prefix in &parsed.prefix_terms {
        let mut matched: Vec<String> = Vec::new();
        for page in pages {
            for term in page.postings.keys() {
                if term.starts_with(prefix.as_str()) {
                    matched.push(term.clone());
                }
            }
        }
        matched.sort();
        matched.dedup();
        expanded_terms.extend(matched.into_iter().take(32));
    }

    // Identify excluded chunks if `-term` negation was requested.
    let mut excluded_chunks: std::collections::HashSet<(usize, usize)> =
        std::collections::HashSet::new();
    for ex in &parsed.excluded_terms {
        for (page_idx, page) in pages.iter().enumerate() {
            if let Some(posting) = page.postings.get(ex) {
                for &(chunk_idx, _) in posting {
                    excluded_chunks.insert((page_idx, chunk_idx));
                }
            }
        }
    }

    let mut scores: HashMap<(usize, usize), f64> = HashMap::new();
    let mut seen_terms: HashMap<String, ()> = HashMap::new();

    for term in expanded_terms {
        if seen_terms.insert(term.clone(), ()).is_some() {
            continue;
        }
        let df_count: usize = pages
            .iter()
            .filter_map(|p| p.postings.get(&term).map(Vec::len))
            .sum();
        if df_count == 0 {
            continue;
        }
        let df = df_count as f64;
        let idf = ((n_docs - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.01);

        for (page_idx, page) in pages.iter().enumerate() {
            let Some(posting) = page.postings.get(&term) else {
                continue;
            };
            for &(chunk_idx, freq) in posting {
                if excluded_chunks.contains(&(page_idx, chunk_idx)) {
                    continue;
                }
                let Some(chunk) = page.chunks.get(chunk_idx) else {
                    continue;
                };
                let tf = freq as f64;
                let dl = chunk.token_len as f64;
                let denom = tf + k1 * (1.0 - b + b * (dl / avg_dl));
                let delta = idf * (((tf * (k1 + 1.0)) / denom) + bm25_plus_delta);
                *scores.entry((page_idx, chunk_idx)).or_insert(0.0) += delta;
            }
        }
    }

    let mut ranked: Vec<((usize, usize), f64)> = scores.into_iter().collect();
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| pages[a.0.0].page_id.cmp(&pages[b.0.0].page_id))
            .then_with(|| {
                pages[a.0.0].chunks[a.0.1]
                    .start_line
                    .cmp(&pages[b.0.0].chunks[b.0.1].start_line)
            })
    });

    ranked
        .into_iter()
        .take(limit)
        .map(|((page_idx, chunk_idx), sc)| {
            let page = pages[page_idx];
            let chunk = &page.chunks[chunk_idx];
            (
                ChunkRecord {
                    page_id: page.page_id.clone(),
                    start_line: chunk.start_line,
                    end_line: chunk.end_line,
                    token_len: chunk.token_len,
                },
                (sc * 1000.0).round() / 1000.0,
            )
        })
        .collect()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Bm25Index {
    pub chunks: Vec<ChunkRecord>,
    /// term -> list of (chunk_idx, term_freq)
    pub postings: HashMap<String, Vec<(usize, u32)>>,
    pub total_chunk_tokens: usize,
}

impl Bm25Index {
    pub fn new() -> Self {
        Self::default()
    }

    /// Extract a self-contained `PageIndex` for `page_id` from a legacy monolithic `index.json`.
    pub fn extract_page_index(&self, page_id: &str) -> Option<PageIndex> {
        let mut old_to_local: HashMap<usize, usize> = HashMap::new();
        let mut chunks = Vec::new();
        let mut total_chunk_tokens = 0usize;

        for (old_idx, chunk) in self.chunks.iter().enumerate() {
            if chunk.page_id == page_id {
                let local_idx = chunks.len();
                old_to_local.insert(old_idx, local_idx);
                total_chunk_tokens += chunk.token_len;
                chunks.push(PageChunk {
                    start_line: chunk.start_line,
                    end_line: chunk.end_line,
                    token_len: chunk.token_len,
                });
            }
        }

        if chunks.is_empty() {
            return None;
        }

        let mut postings: HashMap<String, Vec<(usize, u32)>> = HashMap::new();
        for (term, list) in &self.postings {
            let mut local_list = Vec::new();
            for &(old_idx, freq) in list {
                if let Some(&local_idx) = old_to_local.get(&old_idx) {
                    local_list.push((local_idx, freq));
                }
            }
            if !local_list.is_empty() {
                postings.insert(term.clone(), local_list);
            }
        }

        Some(PageIndex {
            page_id: page_id.to_string(),
            chunks,
            postings,
            total_chunk_tokens,
        })
    }

    /// Split `content` into overlapping line chunks and index them. Returns number of chunks added.
    pub fn add_page(&mut self, page_id: &str, content: &str) -> usize {
        let lines: Vec<&str> = content.lines().collect();
        if lines.is_empty() {
            return 0;
        }

        let step = DEFAULT_CHUNK_LINES
            .saturating_sub(DEFAULT_OVERLAP_LINES)
            .max(1);
        let mut start = 0;
        let mut added = 0;

        while start < lines.len() {
            let end = (start + DEFAULT_CHUNK_LINES).min(lines.len());
            let mut tf: HashMap<String, u32> = HashMap::new();
            let mut token_len = 0usize;

            for &line in &lines[start..end] {
                for term in tokenize_terms(line) {
                    token_len += 1;
                    *tf.entry(term).or_insert(0) += 1;
                }
            }

            let chunk_idx = self.chunks.len();
            self.chunks.push(ChunkRecord {
                page_id: page_id.to_string(),
                start_line: start + 1,
                end_line: end,
                token_len,
            });
            self.total_chunk_tokens += token_len;

            for (term, freq) in tf {
                self.postings
                    .entry(term)
                    .or_default()
                    .push((chunk_idx, freq));
            }

            added += 1;
            if end == lines.len() {
                break;
            }
            start += step;
        }

        added
    }

    /// Remove all chunks belonging to `page_id` and compact indices.
    pub fn remove_page(&mut self, page_id: &str) {
        let mut old_to_new: Vec<Option<usize>> = Vec::with_capacity(self.chunks.len());
        let mut new_chunks = Vec::with_capacity(self.chunks.len());
        let mut new_total = 0usize;

        for chunk in self.chunks.drain(..) {
            if chunk.page_id == page_id {
                old_to_new.push(None);
            } else {
                let idx = new_chunks.len();
                new_total += chunk.token_len;
                new_chunks.push(chunk);
                old_to_new.push(Some(idx));
            }
        }

        self.chunks = new_chunks;
        self.total_chunk_tokens = new_total;

        self.postings.retain(|_, list| {
            let mut remapped = Vec::with_capacity(list.len());
            for &(old_idx, freq) in list.iter() {
                if let Some(new_idx) = old_to_new.get(old_idx).copied().flatten() {
                    remapped.push((new_idx, freq));
                }
            }
            *list = remapped;
            !list.is_empty()
        });
    }

    pub fn clear(&mut self) {
        self.chunks.clear();
        self.postings.clear();
        self.total_chunk_tokens = 0;
    }

    /// BM25 search over indexed chunks. Returns `(chunk_record, score)` sorted descending.
    pub fn search(
        &self,
        query: &str,
        page_filter: Option<&str>,
        limit: usize,
    ) -> Vec<(&ChunkRecord, f64)> {
        if self.chunks.is_empty() || limit == 0 {
            return Vec::new();
        }
        let q_terms = tokenize_terms(query);
        if q_terms.is_empty() {
            return Vec::new();
        }

        let n_docs = self.chunks.len() as f64;
        let avg_dl = (self.total_chunk_tokens as f64 / n_docs).max(1.0);
        let k1 = 1.5_f64;
        let b = 0.75_f64;

        let mut scores: HashMap<usize, f64> = HashMap::new();
        let mut seen_terms: HashMap<String, ()> = HashMap::new();

        for term in q_terms {
            if seen_terms.insert(term.clone(), ()).is_some() {
                continue;
            }
            let Some(posting) = self.postings.get(&term) else {
                continue;
            };
            let df = posting.len() as f64;
            let idf = ((n_docs - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.01);

            for &(chunk_idx, freq) in posting {
                let chunk = &self.chunks[chunk_idx];
                if let Some(pid) = page_filter
                    && chunk.page_id != pid
                {
                    continue;
                }
                let tf = freq as f64;
                let dl = chunk.token_len as f64;
                let denom = tf + k1 * (1.0 - b + b * (dl / avg_dl));
                let delta = idf * ((tf * (k1 + 1.0)) / denom);
                *scores.entry(chunk_idx).or_insert(0.0) += delta;
            }
        }

        let mut ranked: Vec<(usize, f64)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        ranked
            .into_iter()
            .take(limit)
            .map(|(idx, sc)| (&self.chunks[idx], (sc * 1000.0).round() / 1000.0))
            .collect()
    }
}

/// Fast ASCII/Unicode alphanumeric tokenizer that splits `snake_case`, `kebab-case`,
/// and `CamelCase` / acronym runs (e.g. `HTTPServerError` -> `httpservererror`, `http`, `server`, `error`).
pub fn tokenize_terms(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut raw = Vec::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            raw.push(ch);
        } else if !raw.is_empty() {
            emit_identifier_tokens(&raw, &mut out);
            raw.clear();
        }
    }
    if !raw.is_empty() {
        emit_identifier_tokens(&raw, &mut out);
    }
    out
}

fn emit_identifier_tokens(chars: &[char], out: &mut Vec<String>) {
    let mut full = String::with_capacity(chars.len());
    let mut has_upper = false;
    let mut has_lower = false;
    for &ch in chars {
        if ch.is_uppercase() {
            has_upper = true;
        } else if ch.is_lowercase() {
            has_lower = true;
        }
        for lc in ch.to_lowercase() {
            full.push(lc);
        }
    }

    if full.chars().count() < 2 {
        return;
    }

    // Fast path: all-lowercase, all-uppercase, or numeric runs have no CamelCase boundaries.
    if !(has_upper && has_lower) {
        out.push(full);
        return;
    }

    let mut sub_start = 0usize;
    let mut parts: Vec<(usize, usize)> = Vec::new();
    for i in 1..chars.len() {
        let prev = chars[i - 1];
        let cur = chars[i];
        let next = chars.get(i + 1).copied();
        let boundary = (prev.is_lowercase() && cur.is_uppercase())
            || (prev.is_uppercase() && cur.is_uppercase() && next.is_some_and(char::is_lowercase))
            || (prev.is_ascii_digit() && cur.is_uppercase());
        if boundary {
            parts.push((sub_start, i));
            sub_start = i;
        }
    }
    parts.push((sub_start, chars.len()));

    out.push(full);
    if parts.len() > 1 {
        for (s, e) in parts {
            let mut sub = String::with_capacity(e - s);
            for &ch in &chars[s..e] {
                for lc in ch.to_lowercase() {
                    sub.push(lc);
                }
            }
            if sub.chars().count() >= 2 {
                out.push(sub);
            }
        }
    }
}
