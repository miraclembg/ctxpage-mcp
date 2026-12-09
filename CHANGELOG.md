# Changelog

## 0.5.0 - 2026-12-09

- Added **HAR (HTTP Archive) & network trace analyzer** (`FormatKind::Har`, auto-detected from `.har` or JSON `log.entries` without double-parsing large payloads): summarizes status buckets (`2xx`/`3xx`/`4xx`/`5xx`/errors), top hosts, failed requests with `entries[i]` indices, slowest requests, and deduplicated normalized-`:id` JSON API payload schemas; supports `page_read` `json_path` lookups (`log.entries[0].response.content.text`).
- Added **pure-Rust read-only binary inspectors** (`src/inspect.rs`, `#![forbid(unsafe_code)]`, zero new crate dependencies), automatically invoked by `page_ingest` / `ctxpage-mcp ingest`:
  - **SQLite 3** (`.sqlite`, `.sqlite3`, `.db`): extracts header metadata, `sqlite_schema` DDL (tables, views, indexes, triggers), row counts, and sample rows (with `rowid` display, overflow page chains, and `WITHOUT ROWID` index B-tree support).
  - **Apache Parquet** (`.parquet`): seeks directly to the Thrift Compact Protocol footer (`O(footer)` with list/map length bounds), extracting nested schema trees, row counts, row groups, per-column codecs, compressed/uncompressed sizes, null counts, and key-value metadata.
  - **PDF** (`.pdf`): extracts PDF version, `/Info` metadata (`/Title`, `/Author`, `/Subject`, `/Creator`, `/Producer`), `/Type /ObjStm` object streams, bounded `/FlateDecode` streams, `/Pages` `/Kids` page ordering, `/ToUnicode` CMaps (`beginbfchar` and scalar/array `beginbfrange`), and per-page text (`Tj`, `TJ`, `'`, `"`).
- Added **disk-backed session checkpoints / compaction memory** (`src/checkpoint.rs`, MCP tool `page_checkpoint`, MCP resources `ctxpage://checkpoints/<session>`, CLI `ctxpage-mcp checkpoint save|load|list|clear`) storing goal, decisions, active files, open questions, next steps, notes, and linked page IDs atomically under `manifest.lock`.
- Extended `ctxpage-mcp hook` to handle Claude Code `SessionStart` / `PreCompact` payloads by injecting the saved session checkpoint and up to 10 recent stored page IDs into `hookSpecificOutput.additionalContext`, and updated `ctxpage-mcp setup --with-hooks` to register/remove both `PostToolUse` (`Bash`) and `SessionStart` (`compact`).

## 0.4.0 - 2026-12-08

- Fixed pipe buffer deadlock in `page_exec` when child commands emit >64 KiB to stdout/stderr by draining both streams concurrently in memory-capped reader threads.
- Added automatic `manifest.json` change detection (`PageStore::refresh`) so long-running MCP servers stay synchronized with concurrent CLI/hook ingests and GC runs, and rejected corrupt non-empty `manifest.json` instead of silently overwriting it.
- Hardened HTTP MCP transport (`src/http.rs`) with 30s socket I/O timeouts, header count/size limits, strict `Content-Length` validation (`400 Bad Request`), and constant-time Bearer token comparison.
- Fixed Markdown outline extraction to ignore `#` comments inside fenced code blocks, detected `.lock` files as `code`, fixed `context_lines=0` clamping in BM25 search, fixed `&amp;` double-unescaping and `<pre>` indentation in `html_to_markdown`, made log cluster tie-breaking deterministic, made wildcard `json_path` queries always return JSON arrays, and preserved original `.ctxpage.bak` backups across repeated `setup` runs.
- Added `CamelCase` and acronym sub-token indexing to `tokenize_terms` (`HTTPServerError`, `NullPointerException`, `getUserById`) while keeping full identifiers indexed.
- Added transparent single- and multi-member `.gz` decompression in `ingest_file` / `page_ingest`, plus configurable `--max-ingest-mb` / `CTXPAGE_MAX_INGEST_MB` (default 64 MiB) and automatic GC via `--max-store-mb` / `CTXPAGE_MAX_MB` and `--ttl` / `CTXPAGE_TTL`.
- Added `tail_lines` / `--tail` support to `page_read` and `read`, plus `json_path` querying over newline-delimited JSONL payloads.
- Added `ctxpage-mcp hook` (Claude Code `PostToolUse` JSON and raw shell-pipe auto-paging) and opt-in `ctxpage-mcp setup --with-hooks`.
- Added `[package.metadata.binstall]` to `Cargo.toml`, `scripts/install-release.sh`, `Formula/ctxpage-mcp.rb`, and cross-platform CI testing across Linux, macOS, and Windows.

## 0.3.0 - 2026-12-08

- Replaced monolithic `index.json` rewrites with per-page compressed BM25 indices (`pages/<id>.idx.zlib`) so ingest and delete are O(1) with respect to other pages, while preserving read fallback for legacy `index.json` stores.
- Added pure-stdlib `manifest.lock` locking (`#![forbid(unsafe_code)]`) with bounded retry backoff, stale-lock recovery, and read-modify-write manifest updates for concurrent CLI/MCP safety.
- Added real-world benchmarking via `ctxpage-mcp bench --path <file_or_dir>` reporting per-file and aggregate raw/delivered tokens, signed reduction %, ingest/query latency, and total on-disk compression ratio.
- Added `ctxpage-mcp gc [--max-mb <N>] [--older-than <7d|24h|30m>] [--dry-run]` to evict oldest pages first (removing `.zlib` and `.idx.zlib` and updating `manifest.json`).
- Added cross-platform GitHub Release workflow (`.github/workflows/release.yml`) building stripped release archives and `SHA256SUMS.txt` on `v*` tags for Linux (`x86_64`, `aarch64`), macOS (`x86_64`, `aarch64`), and Windows (`x86_64`).

## 0.2.0 - 2026-12-08

- Added `ctxpage-mcp setup` and `ctxpage-mcp doctor` for Claude Code, Cursor, Gemini CLI, Codex CLI, and OpenCode, with `--dry-run`, `--remove`, and `.ctxpage.bak` config backups.
- Added `FormatKind::Html` detection, HTML-to-Markdown conversion (`<script>`, `<style>`, `<svg>`, `<noscript>`, and comments stripped), and `as_markdown` / `--markdown` slicing in `page_read` and `read`.
- Added opt-in HTTP MCP transport (`ctxpage-mcp serve --http <addr> [--auth-token <token>]`) serving `POST /mcp` and `GET /health`.
- Calibrated `estimate_tokens` closer to BPE token averages and added a synthetic HTML DOM workload to `ctxpage-mcp bench`.

## 0.1.0 - 2026-12-08

- Initial Rust MCP stdio server and CLI (`#![forbid(unsafe_code)]`).
- Format-aware summaries for logs, JSON, JSONL, diffs, source code, Markdown, CSV, and plain text.
- Zlib-compressed content-addressed page store, BM25 chunk index, regex search, JSON path queries, and `ctxpage-mcp bench`.
