# ctxpage-mcp

Local MCP server and CLI in safe Rust for disk-backed paging, BM25+ search, pure-Rust binary inspection, secret redaction, and compaction checkpoints over large logs, JSON/JSONL, HAR traces, SQLite/Parquet/PDF files, HTML, diffs, and source files.

Single 3.6 MB binary. No Node.js, no Python, no `unsafe` Rust (`#![forbid(unsafe_code)]`), and no API proxy intercepting provider keys. See [docs/SPEC.md](docs/SPEC.md) for the `1.x` stability contract and [SECURITY.md](SECURITY.md) for the hardening model.

## What it does

Large command outputs, logs, HAR network dumps, database files, PDFs, and DOM snapshots fill up an LLM context window quickly. `ctxpage-mcp` stores those payloads compressed on local disk, returns a short structural summary and `page_id`, and lets the model pull back only the matching lines, tail lines, regex-filtered lines (`grep`), JSON/JSONL/HAR paths, or cleaned Markdown slices it actually needs.

- **Logs (plain or `.gz`):** transparently decompresses single- or multi-member `.gz` files and normalizes timestamps, UUIDs, IPs, hex values, and numbers into unique patterns with counts and line ranges.
- **HAR network traces (`.har` or JSON `log.entries`):** summarizes status buckets (`2xx`/`3xx`/`4xx`/`5xx`/errors), `p50`/`p95`/`p99`/`max` latency percentiles, MIME transfer breakdown, top hosts, failed requests (`entries[i]` with URL query tokens automatically masked), slowest requests, and deduplicated `:id`-normalized JSON API payload schemas; supports `json_path` lookups (`log.entries[0].response.content.text`).
- **Pure-Rust binary inspectors (no Python/SQLite/Poppler needed):**
  - **SQLite 3 (`.sqlite`, `.sqlite3`, `.db`):** reads header metadata, `sqlite_schema` DDL (tables, views, indexes, triggers), row counts, and sample rows (`rowid` + `WITHOUT ROWID` tables + overflow pages).
  - **Apache Parquet (`.parquet`):** reads the Thrift Compact Protocol footer in `O(footer)` time to report schema trees (including Parquet 2.x `LogicalType`), row counts, row groups, per-column codecs, compressed/uncompressed sizes, null/distinct counts, and key-value metadata.
  - **PDF (`.pdf`):** extracts PDF version, `/Info` metadata, `/Type /ObjStm` object streams, bounded `/FlateDecode` / `/ASCIIHexDecode` / `/ASCII85Decode` (including chained filters), `/Pages` `/Kids` page ordering, `/ToUnicode` CMaps, and per-page text.
- **JSON / JSONL:** prints a compact schema and supports dot/bracket/wildcard `json_path` lookups on JSON (`items[4210]`, `users.*.email`), JSONL (`[1].err`, `user.name`), and HAR.
- **HTML, diffs, code, Markdown, CSV:** converts HTML to cleaned Markdown (`as_markdown=true`), lists changed diff files, code symbols, ATX Markdown headings (ignoring code fences), or CSV columns.
- **BM25+ search & tagging:** per-page compressed indices (`pages/<id>.idx.zlib`) over 64-line overlapping chunks with `snake_case`, `kebab-case`, and `CamelCase`/acronym tokenization, `"exact phrase"` matching, `-exclude` negation, `prefix*` wildcards, `format`/`tag` filters, plus regex search.
- **Deterministic secret redaction:** optional `--redact-secrets` / `CTXPAGE_REDACT_SECRETS=1` or per-call `redact: true` masks PEM private keys, AWS/GitHub/API keys, JWTs, `Authorization`/`Cookie` headers, DB URL passwords, and sensitive query parameters with deterministic `[REDACTED:<KIND>:<6hex>]` correlation tags before writing to disk or returning slices.
- **Session checkpoints & hooks:** disk-backed compaction memory (`page_checkpoint` / `ctxpage-mcp checkpoint`) storing goal, decisions, active files, next steps, and linked page IDs; `ctxpage-mcp hook` handles Claude Code `PostToolUse` (auto-paging oversized output), `SessionStart` / `PreCompact` (re-injecting checkpoints + stored page IDs), and raw shell pipes.
- **Maintenance & integrity:** SHA-256 verification and repair (`ctxpage-mcp fsck [--repair]`, `doctor --verify-store`), bounded-disk garbage collection (`ctxpage-mcp gc` or automatic `CTXPAGE_MAX_MB` / `CTXPAGE_TTL`), cooperative `manifest.lock` locking, and ingest size caps (`CTXPAGE_MAX_INGEST_MB`).

Works with any MCP client — `ctxpage-mcp setup` natively configures **20 AI agents and IDEs** (Claude Code, Claude Desktop, Google Antigravity, Hermes Agent, OpenClaw, Cursor, Windsurf, VS Code, Gemini CLI, Codex CLI, OpenCode, Zed, Goose, Kiro, Amazon Q Developer, Amp, Factory Droid, Qwen Code, Cline, Roo Code), plus generic JSON/YAML/TOML/HTTP snippets (`--print-config`) for any other MCP host.

## Install

Prebuilt binary (Linux `x86_64`/`aarch64`, macOS `x86_64`/`aarch64`, verifies `SHA256SUMS.txt` before extracting to `~/.local/bin`):

```bash
curl -fsSL https://raw.githubusercontent.com/miraclembg/ctxpage-mcp/main/scripts/install-release.sh | sh
```

Pin a specific release or target directory with `VERSION=v1.1.2` and `INSTALL_DIR=/path/to/bin`. Windows `x86_64` archives and checksums are available on [GitHub Releases](https://github.com/miraclembg/ctxpage-mcp/releases).

Via Homebrew (macOS & Linux):

```bash
brew install miraclembg/tap/ctxpage-mcp
```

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

## Setup with AI agents

```bash
# List all 20 supported AI agents, detection status, and config paths
ctxpage-mcp setup --list-agents

# Preview changes without modifying files
ctxpage-mcp setup --dry-run

# Auto-detect and configure all installed AI agents
ctxpage-mcp setup

# Configure specific agents (repeatable or comma-separated)
ctxpage-mcp setup --agent hermes,antigravity,openclaw
ctxpage-mcp setup --agent claude --with-hooks
ctxpage-mcp setup --agent cursor --agent vscode --agent windsurf --agent zed

# Print generic JSON / YAML / TOML / HTTP snippets for any other MCP client
ctxpage-mcp setup --print-config

# Check binary, store integrity, and registration across all 20 agents
ctxpage-mcp doctor --verify-store

# Remove entries (including skills and Claude Code hooks if present)
ctxpage-mcp setup --remove
```

Existing config files are copied once to `*.ctxpage.bak` before modification (original backups are preserved across re-runs). JSONC comments/trailing commas (Zed, OpenClaw, OpenCode, Amp) and existing YAML sections (`mcp_servers:` in Hermes, `extensions:` in Goose) are merged in place without overwriting other entries.

### Supported AI agents (20 built-in)

| Agent (`--agent`) | Config path | Format / key | Auto-installed `SKILL.md` |
| --- | --- | --- | --- |
| `claude` (`claude-code`) | `~/.claude.json` (+ `~/.claude/settings.json` with `--with-hooks`) | JSON `mcpServers` | `~/.claude/skills/ctxpage-mcp/SKILL.md` |
| `claude-desktop` | macOS `~/Library/Application Support/Claude/claude_desktop_config.json`, Linux `~/.config/Claude/...`, Windows `~/AppData/Roaming/Claude/...` | JSON `mcpServers` | — |
| `antigravity` (`agy`) | `~/.gemini/config/mcp_config.json` | JSON `mcpServers` | `~/.gemini/config/skills/ctxpage-mcp/SKILL.md` |
| `hermes` (`hermes-agent`) | `~/.hermes/config.yaml` | YAML `mcp_servers` | `~/.hermes/skills/ctxpage-mcp/SKILL.md` |
| `openclaw` (`claw`) | `~/.openclaw/openclaw.json` | JSON `mcp.servers` | — |
| `cursor` | `~/.cursor/mcp.json` | JSON `mcpServers` | — |
| `windsurf` (`codeium`) | `~/.codeium/windsurf/mcp_config.json` | JSON `mcpServers` | — |
| `vscode` (`copilot`) | `~/.vscode/mcp.json` | JSON `servers` (`stdio`) | — |
| `gemini` (`gemini-cli`) | `~/.gemini/settings.json` | JSON `mcpServers` | — |
| `codex` | `~/.codex/config.toml` | TOML `[mcp_servers.ctxpage]` | `~/.codex/skills/ctxpage-mcp/SKILL.md` |
| `opencode` | `~/.config/opencode/opencode.json` | JSON `mcp` (`local`) | `~/.config/opencode/skills/ctxpage-mcp/SKILL.md` |
| `zed` | `~/.config/zed/settings.json` | JSON `context_servers` | — |
| `goose` (`block-goose`) | `~/.config/goose/config.yaml` (Windows: `~/AppData/Roaming/Block/goose/config/config.yaml`) | YAML `extensions` (`stdio`) | — |
| `kiro` | `~/.kiro/settings/mcp.json` | JSON `mcpServers` | — |
| `amazonq` (`amazon-q`) | `~/.aws/amazonq/mcp.json` | JSON `mcpServers` | — |
| `amp` (`sourcegraph-amp`) | `~/.config/amp/settings.json` | JSON `amp.mcpServers` | — |
| `factory` (`droid`) | `~/.factory/mcp.json` | JSON `mcpServers` | — |
| `qwen` (`qwen-code`) | `~/.qwen/settings.json` | JSON `mcpServers` | — |
| `cline` | VS Code globalStorage `saoudrizwan.claude-dev/settings/cline_mcp_settings.json` (or `~/.cline/data/settings/cline_mcp_settings.json`) | JSON `mcpServers` | — |
| `roo` (`roo-code`) | VS Code globalStorage `rooveterinaryinc.roo-cline/settings/mcp_settings.json` | JSON `mcpServers` | — |

### Manual MCP config

Stdio mode (default, 7 tools with MCP `2025-03-26` tool annotations, JSON-RPC 2.0 batching, resource templates, and prompts):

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

Streamable HTTP mode (concurrent workers, `POST/DELETE /mcp`, `GET /health`, `Mcp-Session-Id`, `Origin` DNS-rebinding protection):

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

## MCP tools, resources, and prompts

| Tool | Annotations | Description |
| --- | --- | --- |
| `page_ingest` | write, idempotent | Store text or `file_path` (plain, `.gz`, `.har`, `.sqlite`/`.db`, `.parquet`, `.pdf`) with optional `tags` and `redact: true`; return summary + `page_id`. |
| `page_search` | read-only, idempotent | BM25+ (`"phrase"`, `-exclude`, `prefix*`) or `regex` search with `page_id`, `format`, `tag`, and `redact` options. |
| `page_read` | read-only, idempotent | Read a line range, `tail_lines`, `grep` regex filter, `json_path` (JSON/JSONL/HAR), or cleaned Markdown (`as_markdown=true`) up to `max_tokens`. |
| `page_list` | read-only, idempotent | List stored pages (filterable by `format` and `tag`) with token estimates, tags, and disk sizes. |
| `page_stats` | read-only, idempotent | Report raw vs. delivered token counts, reduction percentage, and compression ratio. |
| `page_delete` | destructive, idempotent | Delete one page by `page_id` or clear stored pages with `clear_all: true` (checkpoints are preserved). |
| `page_checkpoint` | write, idempotent | Save/merge, load, list, or clear disk-backed session checkpoints across context compaction. |
| `page_exec` | destructive (opt-in) | Opt-in (`--allow-exec`). Run a shell command with concurrent pipe draining and auto-page large output. |

- **Resources & templates:** `ctxpage://pages/{page_id}` and `ctxpage://checkpoints/{session}` (`resources/list`, `resources/read`, `resources/templates/list`).
- **Prompts (`prompts/list`, `prompts/get`):** `investigate-log`, `analyze-har`, `inspect-database`, and `resume-checkpoint`.

## CLI usage

```bash
# Ingest logs (.gz supported), HAR traces, SQLite, Parquet, PDF, or stdin with tags & redaction
ctxpage-mcp ingest /var/log/app.log.1.gz --tag prod --redact
ctxpage-mcp ingest devtools-network.har --redact
ctxpage-mcp ingest app.sqlite
ctxpage-mcp ingest events.parquet
ctxpage-mcp ingest spec.pdf
cat response.json | ctxpage-mcp ingest - --label orders.json

# BM25+ search with exact phrases, negation, prefix wildcards, and metadata filters
ctxpage-mcp search '"connection refused" -healthcheck auth*' --tag prod --mode bm25 -n 5 -C 0
ctxpage-mcp search "ERR_[A-Z0-9_]+" --format log --mode regex

# Read slices, tail lines, regex-filtered lines, Markdown, or JSON/HAR paths
ctxpage-mcp read pg_abc123def456 --start-line 31410 --end-line 31425
ctxpage-mcp read pg_abc123def456 --tail 50
ctxpage-mcp read pg_abc123def456 --grep "ERROR|FATAL" --redact
ctxpage-mcp read pg_html12345678 --markdown --start-line 1 --end-line 40
ctxpage-mcp read pg_9876543210ab --json-path "log.entries[0].response.content.text"

# Save/restore compaction checkpoints
ctxpage-mcp checkpoint save --session auth-fix --goal "Fix 503 retries" \
  --decision "Cap backoff at 5s" --file src/http.rs --next "Add timeout test"
ctxpage-mcp checkpoint load --session auth-fix
ctxpage-mcp checkpoint list

# Auto-page oversized piped output or handle Claude Code PostToolUse / SessionStart hooks
cargo test 2>&1 | ctxpage-mcp hook --inline-max-tokens 400 --label cargo-test

ctxpage-mcp list --tag prod
ctxpage-mcp stats

# Verify SHA-256 integrity of stored pages/indices and repair orphans
ctxpage-mcp fsck
ctxpage-mcp fsck --repair

# Prune oldest pages first (deletes .zlib and .idx.zlib, updates manifest)
ctxpage-mcp gc --older-than 7d --dry-run
ctxpage-mcp gc --max-mb 100 --older-than 24h

# Automatic bounds & secret redaction via global flags or environment variables
CTXPAGE_REDACT_SECRETS=1 CTXPAGE_MAX_MB=200 CTXPAGE_TTL=7d CTXPAGE_MAX_INGEST_MB=64 ctxpage-mcp serve

# Benchmark built-in synthetic workloads or a real file/directory
ctxpage-mcp bench
ctxpage-mcp bench --path /var/log/app.log
ctxpage-mcp bench --path ./src
```

## Benchmarks

Measured locally on Intel Xeon @ 2.30GHz (2 vCPU, Linux x86_64), 3.5 MB stripped release binary. Disk ratio counts total on-disk bytes per page (`pages/<id>.zlib` + `pages/<id>.idx.zlib`).

### Synthetic benchmark (`./target/release/ctxpage-mcp bench`)

These inputs are synthetic (repetitive logs, generated JSON/code/HTML with one buried needle per workload) and test ingest latency, query latency, total disk ratio, and exact needle recall:

| Workload | Raw Tokens | Delivered Tokens | Saved | Ingest | Query | Disk Ratio | Needle Recall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | :---: |
| Synthetic server log (52K lines) | 3,104,413 | 804 | 99.97% | 625.1 ms | 28.41 ms | 3.2x | PASS |
| Synthetic JSON dump (6K objects) | 270,020 | 196 | 99.93% | 37.0 ms | 12.03 ms | 10.0x | PASS |
| Synthetic Rust source (1.2K fns) | 82,711 | 370 | 99.55% | 13.3 ms | 1.05 ms | 9.5x | PASS |
| Synthetic HTML DOM (600 cards + scripts) | 41,970 | 528 | 98.74% | 10.0 ms | 0.96 ms | 11.0x | PASS |

Total across the four synthetic workloads: 3,499,114 estimated raw tokens to 1,898 delivered tokens (99.95% reduction), 4/4 needles recalled.

### Real-world benchmark (`./target/release/ctxpage-mcp bench --path .`)

Run against this repository itself (32 text files, 499,677 B raw -> 284,884 B on disk, 1.75x total disk ratio, 71.2 ms total ingest, 23.25 ms total query, 182,252 raw tokens -> 9,169 delivered tokens, 94.97% overall reduction). Selected rows showing both large and small files:

| File | Format | Raw Tokens | Delivered Tokens | Reduction | Ingest | Query | Disk Ratio |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `src/inspect.rs` | code | 30,162 | 337 | 98.88% | 8.2 ms | 1.09 ms | 2.21x |
| `tests/integration.rs` | code | 29,991 | 556 | 98.15% | 8.5 ms | 1.30 ms | 1.69x |
| `src/store.rs` | code | 20,039 | 478 | 97.61% | 6.4 ms | 1.24 ms | 1.99x |
| `src/analyzer.rs` | code | 17,118 | 428 | 97.50% | 5.1 ms | 0.79 ms | 1.89x |
| `src/mcp.rs` | code | 16,431 | 428 | 97.40% | 4.6 ms | 0.81 ms | 2.07x |
| `README.md` | markdown | 4,570 | 537 | 88.25% | 2.0 ms | 0.51 ms | 1.00x |
| `scripts/install.sh` | code | 178 | 202 | -13.48% | 0.6 ms | 0.46 ms | 0.79x |
| `src/lib.rs` | code | 81 | 139 | -71.60% | 1.2 ms | 0.56 ms | 0.64x |
| `.gitignore` | text | 17 | 74 | -335.29% | 1.6 ms | 0.86 ms | 0.19x |

As the small-file rows show, paging has fixed overhead (summary + search snippet) and loses tokens on files smaller than ~300 tokens. It is intended for large outputs, logs, HAR traces, and files where only a subset of lines is needed.

## Limits and trade-offs

- **Not for tiny files or full-file reads:** If a file is only a few hundred tokens, or a task requires reading the entire file sequentially, paging adds summary/tool overhead instead of saving tokens.
- **Pure-Rust binary inspectors:** Read-only and dependency-free. Scanned image-only or encrypted PDFs cannot be OCR'd or decrypted; Parquet reads footer metadata/schemas/column stats rather than decompressing row-group data pages.
- **Approximate token counts:** `estimate_tokens` uses a fast BPE-like heuristic (~4 chars/token on identifiers, ~2 chars/token on symbols) instead of shipping model-specific tokenizer tables.
- **Ingest cap:** Single-input ingest defaults to 64 MiB (`--max-ingest-mb` / `CTXPAGE_MAX_INGEST_MB`) to avoid OOM on accidental multi-gigabyte dumps or gzip bombs.
- **Cross-page BM25+ search:** Ingest and delete are O(1) with respect to other pages via per-page `pages/<id>.idx.zlib` files, while unfiltered cross-page search loads each active page's index on first use. Use `format`/`tag` filters, `ctxpage-mcp gc`, or `CTXPAGE_MAX_MB` / `CTXPAGE_TTL` to keep active stores bounded.
- **Lexical search only:** Retrieval uses BM25+ and regex, not semantic embeddings.

## Security

- Runs 100% locally with zero outbound network calls and no telemetry.
- `page_exec` is off by default; pass `--allow-exec` to opt in.
- HTTP transport is off by default; bind to `127.0.0.1` or use `--auth-token` (constant-time Bearer check, 30s socket timeouts, bounded headers, and `Origin` DNS-rebinding rejection).
- Secret redaction is pattern-based and defense-in-depth (`--redact-secrets` / `redact: true`); custom internal secret formats should still be scrubbed before sharing outside trusted machines.
- Details in [SECURITY.md](SECURITY.md), [docs/SPEC.md](docs/SPEC.md), and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Registry & links

- Official MCP Registry: `mcp-name: io.github.miraclembg/ctxpage-mcp`
- crates.io: [crates.io/crates/ctxpage-mcp](https://crates.io/crates/ctxpage-mcp)
- Homebrew tap: [miraclembg/homebrew-tap](https://github.com/miraclembg/homebrew-tap)
- Spec & security: [docs/SPEC.md](docs/SPEC.md), [SECURITY.md](SECURITY.md)

## License

MIT. See [LICENSE](LICENSE).
