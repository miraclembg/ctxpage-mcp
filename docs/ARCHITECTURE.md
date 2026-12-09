# Architecture

`ctxpage-mcp` runs locally as a stdio MCP server, an optional concurrent Streamable HTTP MCP endpoint (`POST/DELETE /mcp`, `GET /health`), a coding-agent hook (`PostToolUse`, `SessionStart`, `PreCompact`, or shell pipe via `ctxpage-mcp hook`), or a standalone CLI. It does not intercept outbound LLM API traffic or touch provider API keys. See [SPEC.md](SPEC.md) for the `1.x` stability contract.

## On-disk layout (`schema_version = 1`)

```text
<data_dir>/
  manifest.json              # Page metadata (schema_version=1, tags) and cumulative token telemetry
  manifest.lock              # Transient cooperative lockfile during manifest/checkpoint mutations
  pages/
    <page_id>.zlib           # Raw UTF-8 payload compressed with pure-Rust zlib
    <page_id>.idx.zlib       # Per-page BM25+ inverted index compressed with zlib
  checkpoints/
    <session>.json           # Disk-backed session checkpoint memory (schema_version=1)
```

Stores created by `0.2.x`–`0.5.x` remain readable: if `pages/<id>.idx.zlib` is absent for an existing page, `PageStore` falls back to extracting its chunks from legacy `index.json` (or rebuilding from `pages/<id>.zlib`). New ingests and deletes never rewrite `index.json`.

## Data flow

1. **Ingest, secret redaction, and pure-Rust binary inspection (`src/store.rs`, `src/redact.rs`, `src/inspect.rs`, `src/analyzer.rs`)**
   - `ingest_file_with_options` first checks magic bytes for supported read-only binary formats (`src/inspect.rs`, `#![forbid(unsafe_code)]`, zero extra crate dependencies):
     - **SQLite 3** (`SQLite format 3\0`): reads page 1 header and `sqlite_schema` via `File::seek`, traverses table (`0x0d`/`0x05`) and `WITHOUT ROWID` index (`0x0a`/`0x02`) B-trees with overflow chains and cycle/page budgets, and extracts `CREATE` DDL, row counts, and up to 3 sample rows (preserving `rowid`) per table.
     - **Apache Parquet** (`PAR1` header + trailing footer length + `PAR1`): seeks directly to the footer (`O(footer)`), decodes Thrift Compact Protocol `FileMetaData` (including Parquet 2.x `LogicalType` and `distinct_count`) with bounds checks, and extracts the nested schema tree, row counts, row groups, per-column codecs, compressed/uncompressed sizes, null/distinct counts, and key-value metadata.
     - **PDF** (`%PDF-`): parses indirect objects and PDF 1.5+ `/Type /ObjStm` compressed object streams, decodes `/FlateDecode`, `/ASCIIHexDecode`, `/ASCII85Decode`, and chained filter pipelines under the `max_ingest_bytes` budget, walks the `/Pages` `/Kids` tree for page order, applies `/ToUnicode` CMaps (`beginbfchar` and scalar/array `beginbfrange`), and extracts `/Info` metadata plus per-page text (`Tj`, `TJ`, `'`, `"`).
   - Non-binary files are checked for gzip magic bytes (`0x1f 0x8b`) or `.gz` extension and transparently decoded via `MultiGzDecoder` up to `max_ingest_bytes` (default 64 MiB) to prevent OOM or gzip bombs.
   - When `--redact-secrets` / `CTXPAGE_REDACT_SECRETS=1` or per-call `redact=true` is enabled, `src/redact.rs` masks PEM private keys, AWS/GitHub/API keys, JWTs, `Authorization`/`Cookie` headers, DB URL passwords, and sensitive query parameters with deterministic `[REDACTED:<KIND>:<6hex>]` tags *before* hashing, compressing, summarizing, or indexing.
   - Content is hashed with SHA-256 (`pg_<12hex>`), compressed with pure-Rust zlib (`flate2` + `miniz_oxide`), and written atomically (unique per-write `.tmp` file then `rename`) to `<data_dir>/pages/<id>.zlib`.
   - Format detection picks `har`, `sqlite`, `parquet`, `pdf`, `log`, `json`, `jsonl`, `html`, `diff`, `code`, `markdown`, `csv`, or `text` and builds a short structural summary:
     - **HAR** (`summarize_har`): status breakdown (`2xx`/`3xx`/`4xx`/`5xx`/`err`), `p50`/`p95`/`p99`/`max` latency percentiles, MIME transfer breakdown, top hosts, failed requests (`entries[i]`, with sensitive URL query parameters automatically masked), slowest requests, and deduplicated JSON API payload schemas with numeric/UUID path segments normalized to `:id`.
     - **Logs, JSON/JSONL, HTML, diffs, code, Markdown, CSV**: deduplicated log patterns, JSON/JSONL schemas, HTML-to-Markdown outlines, diff file lists, code symbols, or ATX Markdown outlines ignoring code fences.
   - A self-contained per-page `PageIndex` is built over 64-line chunks (8-line overlap) using a `snake_case`/`kebab-case`/`CamelCase` tokenizer, compressed with zlib, and written atomically to `<data_dir>/pages/<id>.idx.zlib`.
   - `manifest.json` is updated in a read-modify-write critical section guarded by `manifest.lock`. Ingest and delete work is O(1) with respect to other stored pages.
2. **Concurrency & integrity (`ManifestLock`, `refresh()`, `fsck()` in `src/store.rs`)**
   - Cooperative locking uses pure Rust stdlib (`#![forbid(unsafe_code)]`) `OpenOptions::create_new(true)` on `manifest.lock` with bounded backoff up to 10s and stale-lock recovery (>30s) via `manifest.lock.recover`.
   - Long-running `McpServer` instances track `manifest.json` `(len, mtime)` and reload automatically via `PageStore::refresh()` when external CLI/hook processes mutate the store.
   - `ctxpage-mcp fsck [--repair]` and `doctor --verify-store` verify SHA-256 integrity of every `.zlib` payload and `.idx.zlib` index, rebuild missing/corrupt indices from valid payloads, remove unrecoverable manifest entries, and clean orphan files under `pages/`.
3. **Search (`src/index.rs`, `src/store.rs`)**
   - `page_search` filters candidate pages by `page_id`, `format`, and/or `tag` before loading only matching `pages/<id>.idx.zlib` files, then scores chunks with BM25+ (`k1 = 1.5`, `b = 0.75`, `delta = 0.5`).
   - Query syntax supports `"exact phrase"` matching, `-exclude` negation, and `prefix*` wildcard expansion. Results zoom into the highest-matching line within each chunk plus `context_lines` (`0..=15`) around it.
4. **Recall, MCP protocol, checkpoints, hooks, and GC (`src/mcp.rs`, `src/http.rs`, `src/checkpoint.rs`, `src/hook.rs`)**
   - `page_read` slices exact line ranges, `tail_lines`, regex-filtered lines (`grep`), evaluates `json_path` on JSON/JSONL/HAR, or runs `html_to_markdown` when `as_markdown` is set, capped by `max_tokens` (default `1500`).
   - `src/mcp.rs` implements MCP `2025-03-26`: tool `annotations`, JSON-RPC 2.0 batching, `resources/list`, `resources/read`, `resources/templates/list`, `prompts/list`, and `prompts/get`.
   - `src/http.rs` handles concurrent Streamable HTTP connections (up to 64 worker threads) with `Mcp-Session-Id`, `DELETE /mcp`, CORS headers, constant-time Bearer auth, 30s timeouts, and `Origin` DNS-rebinding rejection (`403 Forbidden` for non-loopback origins).
   - `page_checkpoint` (`src/checkpoint.rs`) persists session state atomically under `manifest.lock` and exposes `ctxpage://checkpoints/<session>`.
   - `ctxpage-mcp hook` handles Claude Code `PostToolUse`, `SessionStart` / `PreCompact`, and raw shell pipes.
   - `ctxpage-mcp gc` evicts oldest pages first by `--older-than` and/or `--max-mb`.

## Constraints and trade-offs

- **Index granularity:** Per-page `.idx.zlib` eliminates O(N) rewrites on ingest and delete. Unfiltered cross-page search loads every active page's index on first query; use `format`/`tag` filters or `ctxpage-mcp gc` / auto-GC to keep active stores bounded.
- **Pure-Rust binary inspectors:** Read-only and dependency-free. Scanned image-only or encrypted PDFs cannot be OCR'd or decrypted; Parquet reads footer metadata/schemas/column stats rather than decompressing row-group data pages.
- **Token counts:** `estimate_tokens` is a heuristic calibrated near BPE averages (~4 chars/token on prose and identifiers) rather than shipping model-specific tokenizer tables.
- **Memory safety & execution boundaries:** `#![forbid(unsafe_code)]` is enforced crate-wide; `page_exec` is disabled unless `--allow-exec` is passed explicitly.
