# Security

- **Local only:** `ctxpage-mcp` makes no outbound network requests and collects no telemetry.
- **No listening ports by default:** Stdio mode opens no sockets. HTTP mode (`serve --http`) is opt-in; bind to `127.0.0.1` or set `--auth-token` to require `Authorization: Bearer <token>`.
- **No API key access:** Because it runs as an MCP server instead of an API proxy, it never sees model provider credentials.
- **Shell tool off by default:** `page_exec` is unavailable unless `--allow-exec` is passed.
- **Config backups:** `ctxpage-mcp setup` copies existing config files to `*.ctxpage.bak` before editing them.
- **No unsafe Rust:** `#![forbid(unsafe_code)]` is enforced across the crate.

Report vulnerabilities privately through GitHub Security Advisories.
