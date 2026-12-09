# ctxpage-mcp

Local MCP server and CLI in safe Rust for disk-backed paging, search, binary inspection, and compaction checkpoints over large logs, JSON/JSONL, HAR traces, SQLite/Parquet/PDF files, HTML, diffs, and source files.

Single 3.3 MB binary. No Node.js, no Python, no `unsafe` Rust (`#![forbid(unsafe_code)]`), and no API proxy intercepting provider keys.

## What it does

Large command outputs, logs, HAR network dumps, database files, PDFs, and DOM snapshots fill up an LLM context window quickly. `ctxpage-mcp` stores those payloads compressed on local disk, returns a short structural summary and `page_id`, and lets the model pull back only the matching lines, tail lines, JSON/JSONL paths, or cleaned Markdown slices it actually needs.

- **Logs (plain or `.gz`):** transparently decompresses single- or multi-member `.gz` files and normalizes timestamps, UUIDs, IPs, hex values, and numbers into unique patterns with counts and line ranges.
- **HAR network traces (`.har` or JSON `log.entries`):** summarizes status buckets (`2xx`/`3xx`/`4xx`/`5xx`/errors), top hosts, failed requests (`entries[i]`), slowest requests, and deduplicated `:id`-normalized JSON API payload schemas; supports `json_path` lookups (`log.entries[0].response.content.text`).
- **Pure-Rust binary inspectors (no Python/SQLite/Poppler needed):**
  - **SQLite 3 (`.sqlite`, `.sqlite3`, `.db`):** reads header metadata, `sqlite_schema` DDL (tables, views, indexes, triggers), row counts, and sample rows (`rowid` + `WITHOUT ROWID` tables + overflow pages).
  - **Apache Parquet (`.parquet`):** reads the Thrift Compact Protocol footer in `O(footer)` time to report schema trees, row counts, row groups, per-column codecs, compressed/uncompressed sizes, null counts, and key-value metadata.
  - **PDF (`.pdf`):** extracts PDF version, `/Info` metadata, `/Type /ObjStm` object streams, bounded `/FlateDecode` streams, `/Pages` `/Kids` page ordering, `/ToUnicode` CMaps, and per-page text.
- **JSON / JSONL:** prints a compact schema and supports dot/bracket/wildcard `json_path` lookups on both JSON (`items[4210]`, `users.*.email`) and JSONL (`[1].err`, `user.name`).
- **HTML, diffs, code, Markdown, CSV:** converts HTML to cleaned Markdown (`as_markdown=true`), lists changed diff files, code symbols, ATX Markdown headings (ignoring code fences), or CSV columns.
- **Search:** pure-Rust BM25 stored as per-page compressed indices (`pages/<id>.idx.zlib`) over 64-line overlapping chunks with `snake_case`, `kebab-case`, and `CamelCase`/acronym tokenization, plus regex search.
- **Session checkpoints & hooks:** disk-backed compaction memory (`page_checkpoint` / `ctxpage-mcp checkpoint`) storing goal, decisions, active files, next steps, and linked page IDs; `ctxpage-mcp hook` handles Claude Code `PostToolUse` (auto-paging oversized output), `SessionStart` / `PreCompact` (re-injecting checkpoints + stored page IDs), and raw shell pipes.
- **Maintenance:** bounded-disk garbage collection (`ctxpage-mcp gc` or automatic `CTXPAGE_MAX_MB` / `CTXPAGE_TTL`), cooperative `manifest.lock` locking, and ingest size caps (`CTXPAGE_MAX_INGEST_MB`).

Works with any MCP client (Claude Code, Cursor, Gemini CLI, Codex CLI, OpenCode, or local `llama.cpp` / Ollama hosts).

## Install

Prebuilt binary (Linux `x86_64`/`aarch64`, macOS `x86_64`/`aarch64`, verifies `SHA256SUMS.txt` before extracting to `~/.local/bin`):

```bash
curl -fsSL https://raw.githubusercontent.com/miraclembg/ctxpage-mcp/main/scripts/install-release.sh | sh
```

Pin a specific release or target directory with `VERSION=v0.5.0` and `INSTALL_DIR=/path/to/bin`. Windows `x86_64` archives and checksums are available on [GitHub Releases](https://github.com/miraclembg/ctxpage-mcp/releases), and a Homebrew formula is included at [Formula/ctxpage-mcp.rb](Formula/ctxpage-mcp.rb).

Via `cargo-binstall` (prebuilt binary) or [crates.io](https://crates.io/crates/ctxpage-mcp) (Rust 1.85+):

```bash
cargo binstall ctxpage-mcp
# or compile from crates.io:
cargo install ctxpage-mcp
```

Or build from source:

```bash
git clone https://github.com/miraclembg/ctxpage-mcp.git
cd ctxpage-mcp
./scripts/install.sh
```

## Setup with coding agents

```bash
# Preview changes without modifying files
ctxpage-mcp setup --dry-run

# Configure all detected agents (Claude Code, Cursor, Gemini CLI, Codex, OpenCode)
ctxpage-mcp setup

# Configure specific agents (+ optional --allow-exec or --with-hooks for Claude Code)
# --with-hooks registers both PostToolUse (Bash) and SessionStart (compact) in ~/.claude/settings.json
ctxpage-mcp setup --agent claude --with-hooks
ctxpage-mcp setup --agent cursor

# Check binary, store, and agent registration status
ctxpage-mcp doctor

# Remove entries (including Claude Code hooks if present)
ctxpage-mcp setup --remove
```

Existing config files are copied once to `*.ctxpage.bak` before modification (original backups are preserved across re-runs).

### Manual MCP config

Stdio mode (default, 7 tools):

```json
{
  "mcpServers": {
    "ctxpage": {
      "command": "ctxpage-mcp",
      "args": []
    }
  }
}
```

Streamable HTTP mode (`POST /mcp`, `GET /health`):

```bash
ctxpage-mcp serve --http 127.0.0.1:8787 --auth-token "$CTXPAGE_TOKEN"
```

```json
{
  "mcpServers": {
    "ctxpage": {
      "url": "http://127.0.0.1:8787/mcp",
      "headers": {
        "Authorization": "Bearer YOUR_LOCAL_TOKEN"
      }
    }
  }
}
```

## MCP tools

| Tool | Description |
| --- | --- |
| `page_ingest` | Store text or a local `file_path` (plain, `.gz`, `.har`, `.sqlite`/`.db`, `.parquet`, `.pdf`) compressed on disk; return a short structural summary and `page_id`. |
| `page_search` | Search one or all pages with `bm25` or `regex` and return line-numbered snippets (`context_lines` 0..15). |
| `page_read` | Read a line range, `tail_lines`, `json_path` (JSON/JSONL/HAR), or cleaned Markdown (`as_markdown=true`) up to `max_tokens` (default `1500`). |
| `page_list` | List stored pages with format, line count, token estimate, and disk size. |
| `page_stats` | Report raw vs. delivered token counts, reduction percentage, and compression ratio. |
| `page_delete` | Delete one page by `page_id` or clear stored pages with `clear_all: true` (checkpoints are preserved). |
| `page_checkpoint` | Save/merge, load, list, or clear disk-backed session checkpoints (goal, decisions, active files, next steps, linked pages) across context compaction. |
| `page_exec` | Opt-in (`--allow-exec`). Run a shell command, stream stdout/stderr concurrently without pipe deadlocks, auto-page large output, and return exit code plus summary. |

Stored pages and checkpoints are also exposed as MCP resources under `ctxpage://pages/<page_id>` and `ctxpage://checkpoints/<session>`.

## CLI usage

```bash
# Ingest logs (.gz supported), HAR traces, SQLite, Parquet, PDF, or stdin
ctxpage-mcp ingest /var/log/app.log.1.gz
ctxpage-mcp ingest devtools-network.har
ctxpage-mcp ingest app.sqlite
ctxpage-mcp ingest events.parquet
ctxpage-mcp ingest spec.pdf
cat response.json | ctxpage-mcp ingest - --label orders.json

ctxpage-mcp search "pointer exception" --mode bm25 -n 5 -C 0
ctxpage-mcp search "ERR_[A-Z0-9_]+" --mode regex

ctxpage-mcp read pg_abc123def456 --start-line 31410 --end-line 31425
ctxpage-mcp read pg_abc123def456 --tail 50
ctxpage-mcp read pg_html12345678 --markdown --start-line 1 --end-line 40
ctxpage-mcp read pg_9876543210ab --json-path "log.entries[0].response.content.text"

# Save/restore compaction checkpoints
ctxpage-mcp checkpoint save --session auth-fix --goal "Fix 503 retries" \
  --decision "Cap backoff at 5s" --file src/http.rs --next "Add timeout test"
ctxpage-mcp checkpoint load --session auth-fix
ctxpage-mcp checkpoint list

# Auto-page oversized piped output or handle Claude Code PostToolUse / SessionStart hooks
cargo test 2>&1 | ctxpage-mcp hook --inline-max-tokens 400 --label cargo-test

ctxpage-mcp list
ctxpage-mcp stats

# Prune oldest pages first (deletes .zlib and .idx.zlib, updates manifest)
ctxpage-mcp gc --older-than 7d --dry-run
ctxpage-mcp gc --max-mb 100 --older-than 24h

# Automatic bounds via global flags or environment variables
CTXPAGE_MAX_MB=200 CTXPAGE_TTL=7d CTXPAGE_MAX_INGEST_MB=64 ctxpage-mcp serve

# Benchmark built-in synthetic workloads or a real file/directory
ctxpage-mcp bench
ctxpage-mcp bench --path /var/log/app.log
ctxpage-mcp bench --path ./src
```

## Benchmarks

Measured locally on Intel Xeon @ 2.30GHz (2 vCPU, Linux x86_64), 3.3 MB stripped release binary. Disk ratio counts total on-disk bytes per page (`pages/<id>.zlib` + `pages/<id>.idx.zlib`).

### Synthetic benchmark (`./target/release/ctxpage-mcp bench`)

These inputs are synthetic (repetitive logs, generated JSON/code/HTML with one buried needle per workload) and test ingest latency, query latency, total disk ratio, and exact needle recall:

| Workload | Raw Tokens | Delivered Tokens | Saved | Ingest | Query | Disk Ratio | Needle Recall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | :---: |
| Synthetic server log (52K lines) | 3,104,413 | 804 | 99.97% | 590.3 ms | 26.06 ms | 3.2x | PASS |
| Synthetic JSON dump (6K objects) | 270,020 | 196 | 99.93% | 33.7 ms | 11.11 ms | 9.9x | PASS |
| Synthetic Rust source (1.2K fns) | 82,711 | 370 | 99.55% | 12.6 ms | 1.13 ms | 9.4x | PASS |
| Synthetic HTML DOM (600 cards + scripts) | 41,970 | 528 | 98.74% | 9.8 ms | 1.04 ms | 11.0x | PASS |

Total across the four synthetic workloads: 3,499,114 estimated raw tokens to 1,898 delivered tokens (99.95% reduction), 4/4 needles recalled.

### Real-world benchmark (`./target/release/ctxpage-mcp bench --path .`)

Run against this repository itself (30 text files, 411,694 B raw -> 235,377 B on disk, 1.75x total disk ratio, 56.9 ms total ingest, 17.97 ms total query, 150,586 raw tokens -> 7,908 delivered tokens, 94.75% overall reduction). Selected rows showing both large and small files:

| File | Format | Raw Tokens | Delivered Tokens | Reduction | Ingest | Query | Disk Ratio |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `src/inspect.rs` | code | 27,575 | 408 | 98.52% | 6.5 ms | 0.96 ms | 2.20x |
| `tests/integration.rs` | code | 23,451 | 441 | 98.12% | 6.7 ms | 0.91 ms | 1.69x |
| `src/analyzer.rs` | code | 16,450 | 359 | 97.82% | 5.0 ms | 0.69 ms | 1.90x |
| `src/store.rs` | code | 15,331 | 409 | 97.33% | 4.5 ms | 0.83 ms | 1.91x |
| `Cargo.lock` | code | 4,275 | 266 | 93.78% | 1.4 ms | 0.45 ms | 1.64x |
| `README.md` | markdown | 3,702 | 392 | 89.41% | 1.7 ms | 0.44 ms | 0.97x |
| `scripts/install.sh` | code | 178 | 202 | -13.48% | 0.7 ms | 0.71 ms | 0.79x |
| `src/lib.rs` | code | 75 | 138 | -84.00% | 1.5 ms | 0.60 ms | 0.61x |
| `.gitignore` | text | 17 | 74 | -335.29% | 1.7 ms | 0.60 ms | 0.19x |

As the small-file rows show, paging has fixed overhead (summary + search snippet) and loses tokens on files smaller than ~300 tokens. It is intended for large outputs, logs, HAR traces, and files where only a subset of lines is needed.

## Limits and trade-offs

- **Not for tiny files or full-file reads:** If a file is only a few hundred tokens, or a task requires reading the entire file sequentially, paging adds summary/tool overhead instead of saving tokens.
- **Pure-Rust binary inspectors:** Read-only and dependency-free. Scanned image-only or encrypted PDFs cannot be OCR'd or decrypted; Parquet reads footer metadata/schemas/column stats rather than decompressing row-group data pages.
- **Approximate token counts:** `estimate_tokens` uses a fast BPE-like heuristic (~4 chars/token on identifiers, ~2 chars/token on symbols) instead of shipping model-specific tokenizer tables.
- **Ingest cap:** Single-input ingest defaults to 64 MiB (`--max-ingest-mb` / `CTXPAGE_MAX_INGEST_MB`) to avoid OOM on accidental multi-gigabyte dumps or gzip bombs.
- **Cross-page BM25 search:** Ingest and delete are O(1) with respect to other pages via per-page `pages/<id>.idx.zlib` files, while unfiltered cross-page search loads each active page's index on first use. Use `ctxpage-mcp gc` or `CTXPAGE_MAX_MB` / `CTXPAGE_TTL` to keep the active store bounded.
- **Lexical search only:** Retrieval uses BM25 and regex, not semantic embeddings.

## Security

- Runs 100% locally with zero outbound network calls and no telemetry.
- `page_exec` is off by default; pass `--allow-exec` to opt in.
- HTTP transport is off by default; bind to `127.0.0.1` or use `--auth-token` (constant-time Bearer check, 30s socket timeouts, bounded headers).
- Details in [SECURITY.md](SECURITY.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## License

MIT. See [LICENSE](LICENSE).
