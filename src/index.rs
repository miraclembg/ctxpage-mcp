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

/// Fast ASCII/Unicode alphanumeric lowercasing tokenizer (splits snake_case & camelCase-adjacent symbols).
pub fn tokenize_terms(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                buf.push(lc);
            }
        } else if !buf.is_empty() {
            if buf.len() >= 2 {
                out.push(std::mem::take(&mut buf));
            } else {
                buf.clear();
            }
        }
    }
    if buf.len() >= 2 {
        out.push(buf);
    }
    out
}
