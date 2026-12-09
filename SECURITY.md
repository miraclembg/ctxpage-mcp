# Security Policy & Hardening Model

## Scope

`ctxpage-mcp` is designed as a **single-user local MCP server and CLI** running on a developer workstation or CI runner. It is not a multi-tenant network daemon.

## Built-in Hardening Controls

- **Local only & zero telemetry:** `ctxpage-mcp` makes no outbound network requests and collects no telemetry. Stdio mode opens no listening sockets, and because it runs as an MCP server rather than an API proxy, it never intercepts model provider API keys.
- **Memory safety & minimal supply chain:** `#![forbid(unsafe_code)]` enforced at the crate level (`Cargo.toml` `[lints.rust]`); 6 direct Rust crates (`clap`, `flate2` pure-Rust backend, `regex`, `serde`, `serde_json`, `sha2`); zero runtime interpreters (no Node.js, Python, SQLite, or Poppler).
- **Config backups:** `ctxpage-mcp setup` copies existing agent config files once to `*.ctxpage.bak` before editing them (preserving original backups across re-runs).
- **Opt-in command execution:** `page_exec` is disabled unless `--allow-exec` is explicitly passed. Child stdout/stderr pipes are drained concurrently in bounded reader threads (`max_ingest_bytes`) with an enforced timeout (`1..=300s`).
- **Deterministic secret redaction:** `--redact-secrets` / `CTXPAGE_REDACT_SECRETS=1` (or per-call `redact: true`) masks PEM private keys, `Authorization`/`Cookie`/API headers, DB URL passwords, query-string secrets, JWTs, AWS keys, GitHub tokens, and common API keys with deterministic `[REDACTED:<KIND>:<6hex>]` tags before writing to disk, returning slices, or returning inline `page_exec` output.
- **Streamable HTTP transport (`--http`):**
  - Loopback-only `Origin` DNS-rebinding enforcement (`localhost`, `127.0.0.1`, `[::1]` with strict `u16` port validation).
  - Optional Bearer authentication (`--auth-token`) using constant-time byte comparison.
  - Bounded request-line (`8 KiB`), per-header (`16 KiB`), total header (`64 KiB`, `128` headers), body (`64 MiB`, read incrementally without up-front allocation), and JSON-RPC batch (`64` items) caps.
  - Rejects conflicting `Content-Length` headers (`400`), unsupported `Transfer-Encoding` (`501`), and malformed `Mcp-Session-Id` headers (`400`).
  - Concurrent worker cap (`64` connections), `30s` socket I/O timeouts, `X-Content-Type-Options: nosniff`, and `Cache-Control: no-store`.
  - If exposing `--http` beyond loopback, place it behind a TLS reverse proxy (Caddy, nginx, or Tailscale) with strong authentication.
- **Storage & decompression safety:**
  - Strict `page_id` validation (`[A-Za-z0-9_-]`, `<= 64` chars) on manifest load and file operations; session names are sanitized to safe filename stems.
  - Bounded `.gz` ingest and bounded `.zlib` payload/index decompression to mitigate decompression bombs.
  - Durable atomic temp-file writes (`sync_all` + rename) for `manifest.json` and session checkpoints, cooperative `manifest.lock` with stale-lock recovery, and Unix `0o700` directory / `0o600` file permissions.
  - Full SHA-256 verification and orphan repair via `ctxpage-mcp fsck [--repair]` and `ctxpage-mcp doctor --verify-store`.
- **Binary parser safety (`src/inspect.rs`):**
  - Pure-Rust SQLite 3, Parquet Thrift Compact, and PDF inspectors enforce bounds on B-tree cycles, varints, schema/row-group/column/object/filter/CMap counts, indentation depth, and decompressed stream budgets, backed by deterministic mutation fuzzing in `tests/fuzz_hardening.rs`.
  - Known non-goals: password-encrypted PDFs (`/Encrypt`, explicitly flagged), scanned-image OCR, SQLite `-wal` replay (explicitly flagged when a companion `-wal` file exists), and Parquet data-page row decoding.

## Reporting a Vulnerability

Open a private GitHub Security Advisory on `miraclembg/ctxpage-mcp` or contact the repository maintainer with reproduction steps and a minimal test input.
