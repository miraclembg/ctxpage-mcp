# Changelog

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
