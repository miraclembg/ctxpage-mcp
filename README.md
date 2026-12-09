# ctxpage-mcp

Local MCP server and CLI in safe Rust for disk-backed paging and search over large logs, JSON, HTML, diffs, and source files.

Single 2.8 MB binary. No Node.js, no Python, no `unsafe` Rust (`#![forbid(unsafe_code)]`), and no API proxy intercepting provider keys.

## What it does

Large command outputs, logs, API dumps, and DOM snapshots fill up an LLM context window quickly. `ctxpage-mcp` stores those payloads compressed on local disk, returns a short structural summary and `page_id`, and lets the model pull back only the matching lines, JSON paths, or cleaned Markdown slices it actually needs.

- **Logs:** normalizes timestamps, UUIDs, IPs, hex values, and numbers to group repeated lines into unique patterns with counts and line ranges.
- **JSON / JSONL:** prints a compact schema and supports dot/bracket/wildcard `json_path` lookups (`items[4210]`, `users.*.email`).
- **HTML:** strips `<script>`, `<style>`, `<svg>`, `<noscript>`, and comments, extracts headings, and supports `page_read(..., as_markdown=true)`.
- **Diffs, code, Markdown, CSV:** lists changed files, symbol definitions, headings, or columns.
- **Search:** pure-Rust BM25 over 64-line overlapping chunks, plus regex search.

Works with any MCP client (Claude Code, Cursor, Gemini CLI, Codex CLI, OpenCode, or local `llama.cpp` / Ollama hosts).

## Install

Build from source (Rust 1.85+):

```bash
git clone https://github.com/miraclembg/ctxpage-mcp.git
cd ctxpage-mcp
./scripts/install.sh
```

Or with Cargo:

```bash
cargo build --release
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
```

## Synthetic benchmark

Run `./target/release/ctxpage-mcp bench` to reproduce locally. These inputs are synthetic (repetitive logs, generated JSON/code/HTML with one buried needle per workload) and test ingest latency, query latency, compression, and exact needle recall.

Measured on Intel Xeon @ 2.30GHz (2 vCPU, Linux x86_64), 2.8 MB release binary, ~45 MB peak RSS:

| Workload | Raw Tokens | Delivered Tokens | Saved | Ingest | Query | Disk Ratio | Needle Recall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | :---: |
| Synthetic server log (52K lines) | 3,104,413 | 804 | 99.97% | 587.1 ms | 27.41 ms | 8.4x | PASS |
| Synthetic JSON dump (6K objects) | 270,020 | 196 | 99.93% | 91.6 ms | 10.29 ms | 18.3x | PASS |
| Synthetic Rust source (1.2K fns) | 82,711 | 370 | 99.55% | 50.2 ms | 0.63 ms | 25.7x | PASS |
| Synthetic HTML DOM (600 cards + scripts) | 41,970 | 528 | 98.74% | 35.4 ms | 0.44 ms | 21.1x | PASS |

Total across the four synthetic workloads: 3,499,114 estimated raw tokens to 1,898 delivered tokens (99.95% reduction), 4/4 needles recalled.

## Limits and trade-offs

- **Synthetic benchmark caveat:** Real-world savings depend on how much of a file the task actually needs. If a task requires reading an entire file sequentially, paging adds an extra tool round-trip rather than saving tokens.
- **Approximate token counts:** `estimate_tokens` uses a fast BPE-like heuristic (~4 chars/token on identifiers, ~2 chars/token on symbols) instead of shipping model-specific tokenizer tables.
- **Store scale:** The BM25 inverted index is serialized to `index.json` on ingest and delete. It is built for per-session or per-project stores (up to a few million tokens), not multi-gigabyte archives.
- **Lexical search only:** Retrieval uses BM25 and regex, not semantic embeddings.

## Security

- Runs 100% locally with zero outbound network calls and no telemetry.
- `page_exec` is off by default; pass `--allow-exec` to opt in.
- HTTP transport is off by default; bind to `127.0.0.1` or use `--auth-token`.
- Details in [SECURITY.md](SECURITY.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## License

MIT. See [LICENSE](LICENSE).
