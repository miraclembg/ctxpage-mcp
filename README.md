# ctxpage-mcp

Local MCP server and CLI in safe Rust for disk-backed paging and search over large logs, JSON, HTML, diffs, and source files.

Single 2.9 MB binary. No Node.js, no Python, no `unsafe` Rust (`#![forbid(unsafe_code)]`), and no API proxy intercepting provider keys.

## What it does

Large command outputs, logs, API dumps, and DOM snapshots fill up an LLM context window quickly. `ctxpage-mcp` stores those payloads compressed on local disk, returns a short structural summary and `page_id`, and lets the model pull back only the matching lines, JSON paths, or cleaned Markdown slices it actually needs.

- **Logs:** normalizes timestamps, UUIDs, IPs, hex values, and numbers to group repeated lines into unique patterns with counts and line ranges.
- **JSON / JSONL:** prints a compact schema and supports dot/bracket/wildcard `json_path` lookups (`items[4210]`, `users.*.email`).
- **HTML:** strips `<script>`, `<style>`, `<svg>`, `<noscript>`, and comments, extracts headings, and supports `page_read(..., as_markdown=true)`.
- **Diffs, code, Markdown, CSV:** lists changed files, symbol definitions, headings, or columns.
- **Search:** pure-Rust BM25 stored as per-page compressed indices (`pages/<id>.idx.zlib`) over 64-line overlapping chunks, plus regex search.
- **Maintenance:** bounded-disk garbage collection (`ctxpage-mcp gc`) and cooperative `manifest.lock` locking for concurrent CLI/MCP access.

Works with any MCP client (Claude Code, Cursor, Gemini CLI, Codex CLI, OpenCode, or local `llama.cpp` / Ollama hosts).

## Install

Prebuilt binary (Linux `x86_64`/`aarch64`, macOS `x86_64`/`aarch64`, verifies `SHA256SUMS.txt` before extracting to `~/.local/bin`):

```bash
curl -fsSL https://raw.githubusercontent.com/miraclembg/ctxpage-mcp/main/scripts/install-release.sh | sh
```

Pin a specific release or target directory with `VERSION=v0.3.0` and `INSTALL_DIR=/path/to/bin`. Windows `x86_64` archives and checksums are available on [GitHub Releases](https://github.com/miraclembg/ctxpage-mcp/releases), and a Homebrew formula is included at [Formula/ctxpage-mcp.rb](Formula/ctxpage-mcp.rb).

From [crates.io](https://crates.io/crates/ctxpage-mcp) (Rust 1.85+):

```bash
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

# Configure specific agents (add --allow-exec to enable the shell tool)
ctxpage-mcp setup --agent claude --agent cursor

# Check binary, store, and agent registration status
ctxpage-mcp doctor

# Remove entries
ctxpage-mcp setup --remove
```

Existing config files are copied to `*.ctxpage.bak` before modification.

### Manual MCP config

Stdio mode (default, 6 read-only/storage tools):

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
| `page_ingest` | Store text or a local `file_path` compressed on disk; return a short structural summary and `page_id`. |
| `page_search` | Search one or all pages with `bm25` or `regex` and return line-numbered snippets. |
| `page_read` | Read a line range, `json_path`, or cleaned Markdown (`as_markdown=true`) up to `max_tokens` (default `1500`). |
| `page_list` | List stored pages with format, line count, token estimate, and disk size. |
| `page_stats` | Report raw vs. delivered token counts, reduction percentage, and compression ratio. |
| `page_delete` | Delete one page by `page_id` or clear the store with `clear_all: true`. |
| `page_exec` | Opt-in (`--allow-exec`). Run a shell command, auto-page large output, and return exit code plus summary. |

Stored pages are also exposed as MCP resources under `ctxpage://pages/<page_id>`.

## CLI usage

```bash
ctxpage-mcp ingest /var/log/app.log
cat response.json | ctxpage-mcp ingest - --label orders.json

ctxpage-mcp search "deadlock timeout" --mode bm25 -n 5
ctxpage-mcp search "ERR_[A-Z0-9_]+" --mode regex

ctxpage-mcp read pg_abc123def456 --start-line 31410 --end-line 31425
ctxpage-mcp read pg_html12345678 --markdown --start-line 1 --end-line 40
ctxpage-mcp read pg_9876543210ab --json-path "items[4210]"

ctxpage-mcp list
ctxpage-mcp stats

# Prune oldest pages first (deletes .zlib and .idx.zlib, updates manifest)
ctxpage-mcp gc --older-than 7d --dry-run
ctxpage-mcp gc --max-mb 100 --older-than 24h

# Benchmark built-in synthetic workloads or a real file/directory
ctxpage-mcp bench
ctxpage-mcp bench --path /var/log/app.log
ctxpage-mcp bench --path ./src
```

## Benchmarks

Measured locally on Intel Xeon @ 2.30GHz (2 vCPU, Linux x86_64), 2.9 MB stripped release binary. Disk ratio counts total on-disk bytes per page (`pages/<id>.zlib` + `pages/<id>.idx.zlib`).

### Synthetic benchmark (`./target/release/ctxpage-mcp bench`)

These inputs are synthetic (repetitive logs, generated JSON/code/HTML with one buried needle per workload) and test ingest latency, query latency, total disk ratio, and exact needle recall:

| Workload | Raw Tokens | Delivered Tokens | Saved | Ingest | Query | Disk Ratio | Needle Recall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | :---: |
| Synthetic server log (52K lines) | 3,104,413 | 804 | 99.97% | 570.9 ms | 24.87 ms | 3.2x | PASS |
| Synthetic JSON dump (6K objects) | 270,020 | 196 | 99.93% | 35.2 ms | 10.54 ms | 10.0x | PASS |
| Synthetic Rust source (1.2K fns) | 82,711 | 370 | 99.55% | 12.0 ms | 1.28 ms | 9.5x | PASS |
| Synthetic HTML DOM (600 cards + scripts) | 41,970 | 528 | 98.74% | 9.3 ms | 1.18 ms | 11.0x | PASS |

Total across the four synthetic workloads: 3,499,114 estimated raw tokens to 1,898 delivered tokens (99.95% reduction), 4/4 needles recalled.

### Real-world benchmark (`./target/release/ctxpage-mcp bench --path .`)

Run against this repository itself (25 text files, 210,446 B raw -> 125,874 B on disk, 1.67x total disk ratio, 37.1 ms total ingest, 15.65 ms total query, 77,319 raw tokens -> 5,985 delivered tokens, 92.26% overall reduction). Selected rows showing both large and small files:

| File | Format | Raw Tokens | Delivered Tokens | Reduction | Ingest | Query | Disk Ratio |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `src/store.rs` | code | 12,787 | 406 | 96.82% | 4.0 ms | 0.76 ms | 1.91x |
| `src/analyzer.rs` | code | 10,495 | 459 | 95.63% | 2.8 ms | 0.75 ms | 1.87x |
| `tests/integration.rs` | code | 9,177 | 297 | 96.76% | 2.7 ms | 0.55 ms | 1.68x |
| `Cargo.lock` | markdown | 4,275 | 180 | 95.79% | 1.6 ms | 0.40 ms | 1.63x |
| `README.md` | markdown | 2,212 | 367 | 83.41% | 1.5 ms | 0.57 ms | 0.94x |
| `scripts/install.sh` | code | 178 | 202 | -13.48% | 0.8 ms | 0.64 ms | 0.79x |
| `src/lib.rs` | code | 57 | 137 | -140.35% | 1.1 ms | 0.58 ms | 0.51x |
| `.gitignore` | text | 17 | 74 | -335.29% | 1.6 ms | 0.68 ms | 0.19x |

As the small-file rows show, paging has fixed overhead (summary + search snippet) and loses tokens on files smaller than ~300 tokens. It is intended for large outputs, logs, and files where only a subset of lines is needed.

## Limits and trade-offs

- **Not for tiny files or full-file reads:** If a file is only a few hundred tokens, or a task requires reading the entire file sequentially, paging adds summary/tool overhead instead of saving tokens.
- **Approximate token counts:** `estimate_tokens` uses a fast BPE-like heuristic (~4 chars/token on identifiers, ~2 chars/token on symbols) instead of shipping model-specific tokenizer tables.
- **Cross-page BM25 search:** Ingest and delete are O(1) with respect to other pages via per-page `pages/<id>.idx.zlib` files, but searching across all pages without `page_id` loads each active page's index on first use. Use `ctxpage-mcp gc` to keep the active store bounded.
- **Lexical search only:** Retrieval uses BM25 and regex, not semantic embeddings.

## Security

- Runs 100% locally with zero outbound network calls and no telemetry.
- `page_exec` is off by default; pass `--allow-exec` to opt in.
- HTTP transport is off by default; bind to `127.0.0.1` or use `--auth-token`.
- Details in [SECURITY.md](SECURITY.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## License

MIT. See [LICENSE](LICENSE).
