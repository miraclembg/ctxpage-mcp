# Architecture

`ctxpage-mcp` runs locally as a stdio MCP server, an optional HTTP MCP endpoint (`POST /mcp`, `GET /health`), or a standalone CLI. It does not intercept outbound LLM API traffic or touch provider API keys.

## On-disk layout

```text
<data_dir>/
  manifest.json            # Page metadata and cumulative token telemetry
  manifest.lock            # Transient cooperative lockfile during manifest mutations
  pages/
    <page_id>.zlib         # Raw UTF-8 payload compressed with pure-Rust zlib
    <page_id>.idx.zlib     # Per-page BM25 inverted index compressed with zlib
```

Stores created by v0.2.0 or earlier that still contain a monolithic `index.json` remain readable: if `pages/<id>.idx.zlib` is absent for an existing page, `PageStore` falls back to extracting its chunks from `index.json` (or rebuilding from `pages/<id>.zlib`). New ingests and deletes never rewrite `index.json`.

## Data flow

1. **Ingest (`src/store.rs`, `src/analyzer.rs`)**
   - Content is hashed with SHA-256 (`pg_<12hex>`), compressed with pure-Rust zlib (`flate2` + `miniz_oxide`), and written atomically (unique per-write `.tmp` file then `rename`) to `<data_dir>/pages/<id>.zlib`.
   - Format detection picks `log`, `json`, `jsonl`, `html`, `diff`, `code`, `markdown`, `csv`, or `text` and builds a short summary (deduplicated log patterns, JSON schema, HTML-to-Markdown outline, diff file list, or code symbol list).
   - A self-contained per-page `PageIndex` is built over 64-line chunks (8-line overlap), compressed with zlib, and written atomically to `<data_dir>/pages/<id>.idx.zlib`.
   - `manifest.json` is updated in a read-modify-write critical section guarded by `manifest.lock`. Ingest and delete work is O(1) with respect to the number of other stored pages.
2. **Concurrency (`ManifestLock` in `src/store.rs`)**
   - Implemented in pure Rust stdlib (`#![forbid(unsafe_code)]`) using atomic `OpenOptions::create_new(true)` on `manifest.lock`.
   - Contending writers retry with bounded backoff up to 10 seconds.
   - Lockfiles older than 30 seconds (by recorded `timestamp_ms` or filesystem mtime fallback) are recovered through a secondary `manifest.lock.recover` atomic guard so crashed processes do not wedge the store.
3. **Search (`src/index.rs`, `src/store.rs`)**
   - `page_search` lazily loads only the requested page's `pages/<id>.idx.zlib` when `page_id` is specified, or all active pages' indices otherwise, and scores chunks with BM25 (`k1 = 1.5`, `b = 0.75`).
   - Search results zoom into the highest-matching line within each chunk plus `context_lines` around it.
4. **Recall and garbage collection (`src/store.rs`)**
   - `page_read` decompresses the stored page and slices exact line ranges, evaluates `json_path`, or runs `html_to_markdown` when `as_markdown` is set. Output is capped by `max_tokens` (default `1500`).
   - `ctxpage-mcp gc` sorts active pages oldest-first by `created_unix_ms`, removes pages matching `--older-than` and/or exceeding `--max-mb` (counting `.zlib` + `.idx.zlib` bytes), updates `manifest.json` under `manifest.lock`, and deletes both files per evicted page.

## Constraints and trade-offs

- **Index granularity:** Per-page `.idx.zlib` eliminates O(N) rewrites on ingest and delete. Unfiltered cross-page search still loads every active page's index on first query, so pruning stale pages with `ctxpage-mcp gc` keeps memory and query latency predictable.
- **Token counts:** `estimate_tokens` is a heuristic calibrated near BPE averages (~4 chars/token on prose and identifiers). It avoids bundling tokenizer tables, so counts are approximate rather than exact per-model BPE counts.
- **Memory safety:** `#![forbid(unsafe_code)]` is enforced at crate and `Cargo.toml` level.
- **Execution boundary:** `page_exec` is disabled unless `--allow-exec` is passed explicitly.
