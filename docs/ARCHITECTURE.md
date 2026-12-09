# Architecture

`ctxpage-mcp` runs locally as a stdio MCP server, an optional HTTP MCP endpoint (`POST /mcp`, `GET /health`), a coding-agent hook (`PostToolUse`, `SessionStart`, `PreCompact`, or shell pipe via `ctxpage-mcp hook`), or a standalone CLI. It does not intercept outbound LLM API traffic or touch provider API keys.

## On-disk layout

```text
<data_dir>/
  manifest.json              # Page metadata and cumulative token telemetry
  manifest.lock              # Transient cooperative lockfile during manifest/checkpoint mutations
  pages/
    <page_id>.zlib           # Raw UTF-8 payload compressed with pure-Rust zlib
    <page_id>.idx.zlib       # Per-page BM25 inverted index compressed with zlib
  checkpoints/
    <session>.json           # Disk-backed session checkpoint memory (goal, decisions, active files, next steps)
```

Stores created by v0.2.0 or earlier that still contain a monolithic `index.json` remain readable: if `pages/<id>.idx.zlib` is absent for an existing page, `PageStore` falls back to extracting its chunks from `index.json` (or rebuilding from `pages/<id>.zlib`). New ingests and deletes never rewrite `index.json`.

## Data flow

1. **Ingest and pure-Rust binary inspection (`src/store.rs`, `src/inspect.rs`, `src/analyzer.rs`)**
   - `ingest_file` first checks magic bytes for supported read-only binary formats (`src/inspect.rs`, `#![forbid(unsafe_code)]`, zero extra crate dependencies):
     - **SQLite 3** (`SQLite format 3\0`): reads page 1 header and `sqlite_schema` via `File::seek`, traverses table (`0x0d`/`0x05`) and `WITHOUT ROWID` index (`0x0a`/`0x02`) B-trees with overflow chains and cycle/page budgets, and extracts `CREATE` DDL, row counts, and up to 3 sample rows (preserving `rowid`) per table.
     - **Apache Parquet** (`PAR1` header + trailing footer length + `PAR1`): seeks directly to the footer (`O(footer)`), decodes Thrift Compact Protocol `FileMetaData` with bounds checks, and extracts the nested schema tree, row counts, row groups, per-column codecs, compressed/uncompressed sizes, null counts, and key-value metadata.
     - **PDF** (`%PDF-`): parses indirect objects and PDF 1.5+ `/Type /ObjStm` compressed object streams, decompresses `/FlateDecode` streams under the `max_ingest_bytes` budget, walks the `/Pages` `/Kids` tree for page order, applies `/ToUnicode` CMaps (`beginbfchar` and scalar/array `beginbfrange`), and extracts `/Info` metadata plus per-page text (`Tj`, `TJ`, `'`, `"`).
   - Non-binary files are checked for gzip magic bytes (`0x1f 0x8b`) or `.gz` extension and transparently decoded via `MultiGzDecoder` up to `max_ingest_bytes` (default 64 MiB) to prevent OOM or gzip bombs.
   - Content is hashed with SHA-256 (`pg_<12hex>`), compressed with pure-Rust zlib (`flate2` + `miniz_oxide`), and written atomically (unique per-write `.tmp` file then `rename`) to `<data_dir>/pages/<id>.zlib`.
   - Format detection picks `har`, `sqlite`, `parquet`, `pdf`, `log`, `json`, `jsonl`, `html`, `diff`, `code`, `markdown`, `csv`, or `text` and builds a short structural summary:
     - **HAR** (`summarize_har`): status breakdown (`2xx`/`3xx`/`4xx`/`5xx`/`err`), top hosts, failed requests (`entries[i]`), slowest requests, and deduplicated JSON API payload schemas with numeric/UUID path segments normalized to `:id`.
     - **Logs, JSON/JSONL, HTML, diffs, code, Markdown, CSV**: deduplicated log patterns, JSON/JSONL schemas, HTML-to-Markdown outlines, diff file lists, code symbols, or ATX Markdown outlines ignoring code fences.
   - A self-contained per-page `PageIndex` is built over 64-line chunks (8-line overlap) using a `snake_case`/`kebab-case`/`CamelCase` tokenizer, compressed with zlib, and written atomically to `<data_dir>/pages/<id>.idx.zlib`.
   - `manifest.json` is updated in a read-modify-write critical section guarded by `manifest.lock`. Ingest and delete work is O(1) with respect to other stored pages. If `CTXPAGE_MAX_MB` / `CTXPAGE_TTL` (or `--max-store-mb` / `--ttl`) is configured, auto-GC prunes older pages after ingest while preserving the newly ingested page.
2. **Concurrency (`ManifestLock` and `refresh()` in `src/store.rs`)**
   - Implemented in pure Rust stdlib (`#![forbid(unsafe_code)]`) using atomic `OpenOptions::create_new(true)` on `manifest.lock`.
   - Contending writers retry with bounded backoff up to 10 seconds; lockfiles older than 30 seconds are recovered through a secondary `manifest.lock.recover` atomic guard.
   - Long-running `McpServer` instances track `manifest.json` `(len, mtime)` and reload automatically via `PageStore::refresh()` when external CLI/hook processes mutate the store. Corrupt non-empty `manifest.json` files fail explicitly instead of being overwritten.
3. **Search (`src/index.rs`, `src/store.rs`)**
   - `page_search` lazily loads only the requested page's `pages/<id>.idx.zlib` when `page_id` is specified, or all active pages' indices otherwise, and scores chunks with BM25 (`k1 = 1.5`, `b = 0.75`).
   - Search results zoom into the highest-matching line within each chunk plus `context_lines` (`0..=15`) around it.
4. **Recall, session checkpoints, hooks, and garbage collection (`src/store.rs`, `src/checkpoint.rs`, `src/hook.rs`, `src/mcp.rs`)**
   - `page_read` decompresses the stored page and slices exact line ranges, `tail_lines` from the end of the file, evaluates `json_path` on JSON/JSONL/HAR (`log.entries[0].response.content.text`), or runs `html_to_markdown` when `as_markdown` is set. Output is capped by `max_tokens` (default `1500`).
   - `page_checkpoint` (`src/checkpoint.rs`) and `ctxpage-mcp checkpoint` save, merge/deduplicate, load, list, or clear session checkpoints atomically under `manifest.lock` and expose them as MCP resources (`ctxpage://checkpoints/<session>`). `page_delete(clear_all=true)` clears stored pages without deleting checkpoints.
   - `page_exec` (opt-in `--allow-exec`) drains child stdout and stderr concurrently in capped reader threads so large outputs (>64 KiB pipe buffer) never deadlock or OOM.
   - `ctxpage-mcp hook` handles Claude Code `PostToolUse` JSON and raw shell pipes (auto-paging oversized outputs) as well as `SessionStart` / `PreCompact` JSON (restoring saved session checkpoint Markdown plus up to 10 active page IDs into `hookSpecificOutput.additionalContext`).
   - `ctxpage-mcp gc` sorts active pages oldest-first by `created_unix_ms`, removes pages matching `--older-than` and/or exceeding `--max-mb` (counting `.zlib` + `.idx.zlib` bytes), updates `manifest.json` under `manifest.lock`, and deletes both files per evicted page.

## Constraints and trade-offs

- **Index granularity:** Per-page `.idx.zlib` eliminates O(N) rewrites on ingest and delete. Unfiltered cross-page search loads every active page's index on first query, so pruning stale pages with `ctxpage-mcp gc` or auto-GC keeps memory and query latency predictable.
- **Pure-Rust binary inspectors:** SQLite, Parquet, and PDF inspection is read-only and dependency-free. Scanned image-only PDFs, encrypted PDFs, or non-Flate compressed PDF text streams cannot be OCR'd or decrypted without external tools; Parquet inspects schema/footer metadata rather than decompressing Snappy/Zstd row-group data pages.
- **Token counts:** `estimate_tokens` is a heuristic calibrated near BPE averages (~4 chars/token on prose and identifiers). It avoids bundling tokenizer tables, so counts are approximate rather than exact per-model BPE counts.
- **Memory safety:** `#![forbid(unsafe_code)]` is enforced at crate and `Cargo.toml` level.
- **Execution & HTTP boundaries:** `page_exec` is disabled unless `--allow-exec` is passed explicitly; HTTP transport is opt-in with 30s I/O timeouts, bounded headers, and constant-time Bearer token validation.
