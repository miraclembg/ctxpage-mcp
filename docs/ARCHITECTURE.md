# Architecture

`ctxpage-mcp` runs locally as a stdio MCP server, an optional HTTP MCP endpoint (`POST /mcp`, `GET /health`), or a standalone CLI. It does not intercept outbound LLM API traffic or touch provider API keys.

## Data flow

1. **Ingest (`src/store.rs`, `src/analyzer.rs`)**
   - Content is hashed with SHA-256 (`pg_<12hex>`), compressed with pure-Rust zlib (`flate2` + `miniz_oxide`), and written atomically (`*.tmp` then `rename`) to `<data_dir>/pages/<id>.zlib`.
   - Format detection picks `log`, `json`, `jsonl`, `html`, `diff`, `code`, `markdown`, `csv`, or `text` and builds a short summary (deduplicated log patterns, JSON schema, HTML-to-Markdown outline, diff file list, or code symbol list).
2. **Indexing (`src/index.rs`)**
   - Text is split into 64-line chunks with 8-line overlap and added to an inverted index scored with BM25 (`k1 = 1.5`, `b = 0.75`).
   - Search results zoom into the highest-matching line within each chunk plus `context_lines` around it.
3. **Recall (`src/store.rs`)**
   - `page_read` decompresses the stored page and slices exact line ranges, evaluates `json_path`, or runs `html_to_markdown` when `as_markdown` is set.
   - Output is capped by `max_tokens` (default `1500`).

## Constraints and trade-offs

- **Index persistence:** `index.json` is written as JSON on ingest and delete. This keeps dependencies minimal and works well up to a few million tokens per store, but is not intended as a multi-gigabyte search engine.
- **Token counts:** `estimate_tokens` is a heuristic calibrated near BPE averages (~4 chars/token on prose and identifiers). It avoids bundling tokenizer tables, so counts are approximate rather than exact per-model BPE counts.
- **Memory safety:** `#![forbid(unsafe_code)]` is enabled in `Cargo.toml`.
- **Execution boundary:** `page_exec` is disabled unless `--allow-exec` is passed explicitly.
