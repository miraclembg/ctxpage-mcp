# ctxpage-mcp v1.0 Specification & Stability Contract

This document defines the stable on-disk layout, MCP interface contract, and security boundaries guaranteed across all `1.x` releases of `ctxpage-mcp`.

## 1. Semantic versioning guarantees (`1.x`)

- **On-disk compatibility:** `manifest.json` (`schema_version: 1`) and `checkpoints/<session>.json` (`schema_version: 1`) remain forward- and backward-compatible across `1.x`. Stores created by `0.2.x`–`0.5.x` remain readable without manual migration.
- **MCP tool contract:** Existing tool names (`page_ingest`, `page_search`, `page_read`, `page_list`, `page_stats`, `page_delete`, `page_checkpoint`, and opt-in `page_exec`) and their required parameters will not break in `1.x`. New optional fields may be added with safe defaults.
- **CLI contract:** Existing subcommands (`serve`, `setup`, `doctor`, `fsck`, `ingest`, `hook`, `checkpoint`, `search`, `read`, `list`, `stats`, `clear`, `gc`, `bench`) and exit behavior remain stable in `1.x`.

## 2. On-disk storage format (`schema_version = 1`)

```text
<data_dir>/
  manifest.json            # StoreManifest JSON (schema_version = 1)
  manifest.lock            # Transient atomic lockfile (create_new)
  pages/
    <page_id>.zlib         # Pure-Rust zlib-compressed UTF-8 payload
    <page_id>.idx.zlib     # Pure-Rust zlib-compressed per-page BM25+ PageIndex JSON
  checkpoints/
    <session>.json         # SessionCheckpoint JSON (schema_version = 1)
```

- **Addressing:** `page_id` is `pg_<first 12 lowercase hex chars of SHA-256(payload)>`.
- **Atomicity:** Every write to `manifest.json`, `pages/<id>.zlib`, `pages/<id>.idx.zlib`, and `checkpoints/<session>.json` uses a unique sibling `.tmp` file followed by `rename`.
- **Integrity:** `ctxpage-mcp fsck` verifies every manifest page's `.zlib` payload SHA-256 against `PageMeta.sha256`, validates `.idx.zlib` decompression/JSON parsing, and reports orphan files under `pages/`. `ctxpage-mcp fsck --repair` rebuilds corrupt/missing indices from valid payloads, drops unrecoverable entries, and deletes orphans.
- **Concurrency:** Mutations acquire `manifest.lock` using pure-stdlib `OpenOptions::create_new(true)` with bounded backoff up to 10s and stale-lock recovery (>30s) via `manifest.lock.recover`.

## 3. MCP protocol contract (`2025-03-26`)

- **Transports:**
  - `stdio`: newline-delimited JSON-RPC 2.0 (single requests, notifications, and JSON-RPC 2.0 batch arrays).
  - Streamable HTTP (`--http <addr>`): concurrent worker threads (capped at 64), `POST /mcp`, `DELETE /mcp` (`204 No Content`), `GET /health`, `Mcp-Session-Id` header generation/propagation, optional constant-time `Authorization: Bearer <token>`, 30s socket I/O timeouts, header caps, and `Origin` DNS-rebinding rejection (`403 Forbidden` for non-loopback origins).
- **Capabilities:**
  - `tools`: 7 default tools + opt-in `page_exec` (`--allow-exec`), each declaring MCP `annotations` (`title`, `readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`).
  - `resources`: `resources/list`, `resources/read`, and `resources/templates/list` for `ctxpage://pages/{page_id}` and `ctxpage://checkpoints/{session}`.
  - `prompts`: `prompts/list` and `prompts/get` (`investigate-log`, `analyze-har`, `inspect-database`, `resume-checkpoint`).

## 4. Security boundaries

- `#![forbid(unsafe_code)]` enforced at both crate and `Cargo.toml` level; zero native C/C++ bindings.
- Zero outbound network calls and zero telemetry.
- `page_exec` is disabled unless `--allow-exec` is explicitly passed.
- Optional deterministic secret redaction (`--redact-secrets`, `CTXPAGE_REDACT_SECRETS=1`, or per-call `redact: true`) masks PEM private keys, AWS/GitHub/API keys, JWTs, Bearer/Cookie headers, DB URL passwords, and sensitive query parameters with `[REDACTED:<KIND>:<6hex>]` before persisting to disk, returning slices, or returning inline `page_exec` output. HAR summaries always mask sensitive URL query parameters.
- Store files use Unix `0o700`/`0o600` permissions, durable `sync_all` atomic renames for `manifest.json` and checkpoints, strict `page_id` validation, and bounded decompression. See [SECURITY.md](../SECURITY.md) for the complete hardening model and non-goals.
