# Changelog

## 0.2.0 - 2026-12-08

- Added `ctxpage-mcp setup` and `ctxpage-mcp doctor` for Claude Code, Cursor, Gemini CLI, Codex CLI, and OpenCode, with `--dry-run`, `--remove`, and `.ctxpage.bak` config backups.
- Added `FormatKind::Html` detection, HTML-to-Markdown conversion (`<script>`, `<style>`, `<svg>`, `<noscript>`, and comments stripped), and `as_markdown` / `--markdown` slicing in `page_read` and `read`.
- Added opt-in HTTP MCP transport (`ctxpage-mcp serve --http <addr> [--auth-token <token>]`) serving `POST /mcp` and `GET /health`.
- Calibrated `estimate_tokens` closer to BPE token averages and added a synthetic HTML DOM workload to `ctxpage-mcp bench`.

## 0.1.0 - 2026-12-08

- Initial Rust MCP stdio server and CLI (`#![forbid(unsafe_code)]`).
- Format-aware summaries for logs, JSON, JSONL, diffs, source code, Markdown, CSV, and plain text.
- Zlib-compressed content-addressed page store, BM25 chunk index, regex search, JSON path queries, and `ctxpage-mcp bench`.
