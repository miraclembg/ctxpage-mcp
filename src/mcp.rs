use crate::analyzer::estimate_tokens;
use crate::checkpoint::{
    CheckpointUpdate, clear_checkpoint, list_checkpoints, load_checkpoint,
    render_checkpoint_markdown, save_checkpoint,
};
use crate::store::{IngestOptions, PageStore, ReadOptions, SearchOptions};
use crate::types::FormatKind;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

pub struct McpServer {
    store: PageStore,
    allow_exec: bool,
}

impl McpServer {
    pub fn new(store: PageStore, allow_exec: bool) -> Self {
        Self { store, allow_exec }
    }

    pub fn run_stdio(&mut self) -> Result<(), String> {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let mut reader = BufReader::new(stdin.lock());
        let mut writer = BufWriter::new(stdout.lock());
        let mut line = String::new();

        loop {
            line.clear();
            let bytes = reader
                .read_line(&mut line)
                .map_err(|e| format!("Failed to read stdin: {e}"))?;
            if bytes == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            if let Some(reply) = self.handle_raw_json(trimmed) {
                let encoded = serde_json::to_string(&reply)
                    .map_err(|e| format!("Failed to encode response: {e}"))?;
                writeln!(writer, "{encoded}")
                    .map_err(|e| format!("Failed to write stdout: {e}"))?;
                writer
                    .flush()
                    .map_err(|e| format!("Failed to flush stdout: {e}"))?;
            }
        }
        Ok(())
    }

    /// Process a single JSON-RPC 2.0 message or batch array (used by stdio, HTTP, and tests).
    pub fn handle_raw_json(&mut self, raw: &str) -> Option<Value> {
        let parsed: Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(err) => {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("Parse error: {err}") }
                }));
            }
        };

        const MAX_JSONRPC_BATCH: usize = 64;
        if let Some(batch) = parsed.as_array() {
            if batch.is_empty() {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32600, "message": "Invalid Request: empty JSON-RPC batch" }
                }));
            }
            if batch.len() > MAX_JSONRPC_BATCH {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": {
                        "code": -32600,
                        "message": format!("Invalid Request: JSON-RPC batch size {} exceeds limit of {MAX_JSONRPC_BATCH}", batch.len())
                    }
                }));
            }
            let mut replies = Vec::new();
            for item in batch {
                match serde_json::from_value::<JsonRpcRequest>(item.clone()) {
                    Ok(req) => {
                        if let Some(resp) = self.handle_request(req)
                            && let Ok(val) = serde_json::to_value(resp)
                        {
                            replies.push(val);
                        }
                    }
                    Err(err) => {
                        replies.push(json!({
                            "jsonrpc": "2.0",
                            "id": null,
                            "error": { "code": -32600, "message": format!("Invalid Request: {err}") }
                        }));
                    }
                }
            }
            return if replies.is_empty() {
                None
            } else {
                Some(Value::Array(replies))
            };
        }

        let req: JsonRpcRequest = match serde_json::from_value(parsed) {
            Ok(r) => r,
            Err(err) => {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32600, "message": format!("Invalid Request: {err}") }
                }));
            }
        };
        self.handle_request(req)
            .and_then(|r| serde_json::to_value(r).ok())
    }

    fn handle_request(&mut self, req: JsonRpcRequest) -> Option<JsonRpcResponse> {
        // Notifications have no `id` and expect no reply
        let id = req.id?;

        let outcome: Result<Value, (i64, String)> = match req.method.as_str() {
            "initialize" => Ok(self.handle_initialize(&req.params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(self.handle_tools_list()),
            "tools/call" => self.handle_tools_call(&req.params),
            "resources/list" => Ok(self.handle_resources_list()),
            "resources/templates/list" => Ok(self.handle_resource_templates_list()),
            "resources/read" => self.handle_resources_read(&req.params),
            "prompts/list" => Ok(self.handle_prompts_list()),
            "prompts/get" => self.handle_prompts_get(&req.params),
            other => Err((-32601, format!("Method not found: {other}"))),
        };

        Some(match outcome {
            Ok(result) => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(result),
                error: None,
            },
            Err((code, message)) => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: None,
                error: Some(JsonRpcError { code, message }),
            },
        })
    }

    fn handle_initialize(&self, params: &Value) -> Value {
        let proto = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or("2025-03-26");

        json!({
            "protocolVersion": proto,
            "capabilities": {
                "tools": { "listChanged": false },
                "resources": { "subscribe": false, "listChanged": false },
                "prompts": { "listChanged": false }
            },
            "serverInfo": {
                "name": "ctxpage-mcp",
                "version": env!("CARGO_PKG_VERSION")
            },
            "instructions": "ctxpage-mcp keeps massive logs, JSON/JSONL, HAR traces, SQLite/Parquet/PDF files, diffs, and source files out of your context window. Use page_ingest or page_exec to store large outputs on disk, page_search (BM25+ with \"phrases\", -exclude, prefix*, or regex) to find exact lines, page_read (line range, tail_lines, grep, or json_path) to inspect slices, and page_checkpoint to persist decisions and active files across context compaction."
        })
    }

    fn handle_tools_list(&self) -> Value {
        let mut tools = vec![
            json!({
                "name": "page_ingest",
                "description": "Store large text or a local file (plain text, .gz, .har, .sqlite/.db, .parquet, .pdf) in the compressed page store, index it for BM25+/regex search, and return a compact (<1 KB) format-aware structural summary + page_id.",
                "annotations": {
                    "title": "Ingest Page",
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "content": { "type": "string", "description": "Raw text content to ingest (mutually exclusive with file_path)." },
                        "file_path": { "type": "string", "description": "Local file path to ingest directly from disk (supports plain text, .gz, .har, .sqlite/.db, .parquet, .pdf)." },
                        "label": { "type": "string", "description": "Human-readable label (defaults to file_path or 'stdin')." },
                        "format": { "type": "string", "enum": ["log", "json", "jsonl", "har", "sqlite", "parquet", "pdf", "diff", "code", "markdown", "html", "csv", "text"], "description": "Optional format hint; auto-detected if omitted." },
                        "tags": { "type": "array", "items": { "type": "string" }, "description": "Optional tags for organizing and filtering stored pages (e.g. ['prod', 'checkout'])." },
                        "redact": { "type": "boolean", "default": false, "description": "Mask high-confidence secrets (Bearer/API keys, JWTs, AWS/GitHub tokens, DB passwords, PEM keys) before persisting to disk." }
                    }
                }
            }),
            json!({
                "name": "page_search",
                "description": "Search across one or all stored pages using BM25+ (supports \"exact phrase\", -exclude, prefix*) or regex, returning only high-signal snippets with exact line numbers.",
                "annotations": {
                    "title": "Search Pages",
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string", "description": "Search keywords (BM25+: supports \"exact phrase\", -exclude, prefix*) or regular expression (regex mode)." },
                        "page_id": { "type": "string", "description": "Optional page_id to restrict search to a single page." },
                        "format": { "type": "string", "enum": ["log", "json", "jsonl", "har", "sqlite", "parquet", "pdf", "diff", "code", "markdown", "html", "csv", "text"], "description": "Optional format filter across stored pages." },
                        "tag": { "type": "string", "description": "Optional tag filter across stored pages." },
                        "mode": { "type": "string", "enum": ["bm25", "regex"], "default": "bm25" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 5 },
                        "context_lines": { "type": "integer", "minimum": 0, "maximum": 15, "default": 3 },
                        "redact": { "type": "boolean", "default": false, "description": "Mask high-confidence secrets in returned snippets." }
                    }
                }
            }),
            json!({
                "name": "page_read",
                "description": "Losslessly read an exact line range, tail lines, regex-filtered lines (grep), clean Markdown (for HTML pages), or JSON/JSONL/HAR path from a stored page, capped to a safe token budget.",
                "annotations": {
                    "title": "Read Page Slice",
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "required": ["page_id"],
                    "properties": {
                        "page_id": { "type": "string", "description": "Target page_id returned by page_ingest / page_exec / page_list." },
                        "start_line": { "type": "integer", "minimum": 1, "description": "1-based starting line number (default: 1)." },
                        "end_line": { "type": "integer", "minimum": 1, "description": "1-based inclusive end line number (default: start_line + 79)." },
                        "tail_lines": { "type": "integer", "minimum": 1, "description": "Read the last N lines of the page (like `tail -n N`); overrides start_line/end_line." },
                        "grep": { "type": "string", "description": "Optional regex pattern to return only matching numbered lines within start_line..end_line (capped by max_tokens)." },
                        "json_path": { "type": "string", "description": "Optional JSON/JSONL/HAR path query (e.g. 'items[0].error', 'log.entries[0].response.content.text', 'users.*.email')." },
                        "as_markdown": { "type": "boolean", "default": false, "description": "For HTML pages, convert raw HTML to clean Markdown before slicing lines." },
                        "redact": { "type": "boolean", "default": false, "description": "Mask high-confidence secrets in returned content." },
                        "max_tokens": { "type": "integer", "minimum": 64, "maximum": 16000, "default": 1500 }
                    }
                }
            }),
            json!({
                "name": "page_list",
                "description": "List stored pages with IDs, labels, detected format, tags, raw token counts, and compressed disk sizes.",
                "annotations": {
                    "title": "List Stored Pages",
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "format": { "type": "string", "enum": ["log", "json", "jsonl", "har", "sqlite", "parquet", "pdf", "diff", "code", "markdown", "html", "csv", "text"], "description": "Optional format filter." },
                        "tag": { "type": "string", "description": "Optional tag filter." }
                    }
                }
            }),
            json!({
                "name": "page_stats",
                "description": "Return session & store token-savings telemetry: raw vs delivered tokens, % context reduction, disk compression ratio, and estimated API cost saved.",
                "annotations": {
                    "title": "Page Store Statistics",
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            }),
            json!({
                "name": "page_delete",
                "description": "Delete a specific stored page by page_id, or clear all stored pages with clear_all=true (session checkpoints are preserved).",
                "annotations": {
                    "title": "Delete Page",
                    "readOnlyHint": false,
                    "destructiveHint": true,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "page_id": { "type": "string", "description": "Specific page_id to remove." },
                        "clear_all": { "type": "boolean", "default": false, "description": "Set true to delete all stored pages." }
                    }
                }
            }),
            json!({
                "name": "page_checkpoint",
                "description": "Save, load, list, or clear disk-backed session checkpoints (goal, key decisions, active files, next steps, linked page IDs) so context survives compaction.",
                "annotations": {
                    "title": "Session Checkpoint",
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["load", "save", "list", "clear"], "default": "load" },
                        "session": { "type": "string", "default": "default", "description": "Session/workspace name (default: 'default')." },
                        "goal": { "type": "string", "description": "Current objective (for action='save')." },
                        "decisions": { "type": "array", "items": { "type": "string" }, "description": "Key technical decisions made so far." },
                        "active_files": { "type": "array", "items": { "type": "string" }, "description": "Relevant file paths currently being worked on." },
                        "open_questions": { "type": "array", "items": { "type": "string" }, "description": "Unresolved questions or blockers." },
                        "next_steps": { "type": "array", "items": { "type": "string" }, "description": "Immediate next actions." },
                        "notes": { "type": "array", "items": { "type": "string" }, "description": "Additional compact context notes." },
                        "linked_pages": { "type": "array", "items": { "type": "string" }, "description": "Stored ctxpage page_ids relevant to this session." },
                        "replace": { "type": "boolean", "default": false, "description": "Replace existing checkpoint instead of merging." }
                    }
                }
            }),
        ];

        if self.allow_exec {
            tools.push(json!({
                "name": "page_exec",
                "description": "Run a local shell command and automatically page-out large stdout/stderr into the lossless page store, returning only exit code + compact structural summary + page_id so noisy test/build/log output never bloats context.",
                "annotations": {
                    "title": "Execute Command with Auto-Paging",
                    "readOnlyHint": false,
                    "destructiveHint": true,
                    "idempotentHint": false,
                    "openWorldHint": true
                },
                "inputSchema": {
                    "type": "object",
                    "required": ["command"],
                    "properties": {
                        "command": { "type": "string", "description": "Shell command to run via `sh -c`." },
                        "cwd": { "type": "string", "description": "Optional working directory." },
                        "label": { "type": "string", "description": "Optional label for the stored page." },
                        "inline_max_tokens": { "type": "integer", "minimum": 50, "maximum": 4000, "default": 300, "description": "Outputs smaller than this are returned inline; larger outputs are auto-paged." },
                        "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 300, "default": 30 }
                    }
                }
            }));
        }

        json!({ "tools": tools })
    }

    fn handle_tools_call(&mut self, params: &Value) -> Result<Value, (i64, String)> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| (-32602, "Missing tool 'name'".to_string()))?;
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));

        let res: Result<String, String> = match name {
            "page_ingest" => self.tool_ingest(&args),
            "page_search" => self.tool_search(&args),
            "page_read" => self.tool_read(&args),
            "page_list" => self.tool_list(&args),
            "page_stats" => self.tool_stats(),
            "page_delete" => self.tool_delete(&args),
            "page_checkpoint" => self.tool_checkpoint(&args),
            "page_exec" => {
                if !self.allow_exec {
                    Err(
                        "page_exec is disabled (start server with --allow-exec to enable)"
                            .to_string(),
                    )
                } else {
                    self.tool_exec(&args)
                }
            }
            unknown => Err(format!("Unknown tool: {unknown}")),
        };

        Ok(match res {
            Ok(text) => json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false
            }),
            Err(err) => json!({
                "content": [{ "type": "text", "text": err }],
                "isError": true
            }),
        })
    }

    fn tool_ingest(&mut self, args: &Value) -> Result<String, String> {
        let label_opt = args.get("label").and_then(Value::as_str);
        let format_hint = args.get("format").and_then(Value::as_str);
        let tags: Vec<String> = args
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let redact = args.get("redact").and_then(Value::as_bool).unwrap_or(false);
        let opts = IngestOptions {
            tags: &tags,
            redact,
        };

        let res = if let Some(path) = args.get("file_path").and_then(Value::as_str) {
            self.store
                .ingest_file_with_options(path, label_opt, format_hint, &opts)?
        } else if let Some(content) = args.get("content").and_then(Value::as_str) {
            let label = label_opt.unwrap_or("inline");
            self.store
                .ingest_with_options(content, label, format_hint, &opts)?
        } else {
            return Err("Provide either 'content' or 'file_path'".to_string());
        };

        let status = if res.deduplicated {
            "deduplicated (already stored)"
        } else {
            "stored"
        };
        let redact_note = if res.redacted_secrets > 0 {
            format!("\nredacted_secrets: {}", res.redacted_secrets)
        } else {
            String::new()
        };
        let tags_note = if !res.page.tags.is_empty() {
            format!("\ntags: {}", res.page.tags.join(", "))
        } else {
            String::new()
        };
        Ok(format!(
            "page_id: {} ({status})\nraw_tokens: {} -> summary_tokens: {} ({:.2}% context saved)\ndisk: {} B raw -> {} B compressed{redact_note}{tags_note}\n\n{}",
            res.page.id,
            res.page.raw_tokens,
            res.summary_tokens,
            res.reduction_pct,
            res.page.raw_bytes,
            res.page.compressed_bytes,
            res.page.summary
        ))
    }

    fn tool_search(&mut self, args: &Value) -> Result<String, String> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing required argument 'query'".to_string())?;
        let page_id = args.get("page_id").and_then(Value::as_str);
        let mode = args.get("mode").and_then(Value::as_str).unwrap_or("bm25");
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(5) as usize;
        let context_lines = args
            .get("context_lines")
            .and_then(Value::as_u64)
            .unwrap_or(3) as usize;
        let format = args
            .get("format")
            .and_then(Value::as_str)
            .and_then(FormatKind::parse_hint);
        let tag = args.get("tag").and_then(Value::as_str);
        let redact = args.get("redact").and_then(Value::as_bool).unwrap_or(false);

        let hits = self.store.search_with_options(
            query,
            &SearchOptions {
                page_id,
                mode,
                limit,
                context_lines,
                format,
                tag,
                redact,
            },
        )?;

        if hits.is_empty() {
            return Ok(format!(
                "No matches found for query '{query}' (mode={mode})."
            ));
        }

        let mut out = format!(
            "Found {} match(es) for '{query}' (mode={mode}):\n",
            hits.len()
        );
        for (i, hit) in hits.iter().enumerate() {
            out.push_str(&format!(
                "\n[#{idx}] page={} ({}, {}) L{}..L{} score={:.3}\n{}\n",
                hit.page_id,
                hit.label,
                hit.format.as_str(),
                hit.start_line,
                hit.end_line,
                hit.score,
                hit.snippet,
                idx = i + 1
            ));
        }
        Ok(out)
    }

    fn tool_read(&mut self, args: &Value) -> Result<String, String> {
        let page_id = args
            .get("page_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing required argument 'page_id'".to_string())?;
        let start_line = args
            .get("start_line")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let end_line = args
            .get("end_line")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let tail_lines = args
            .get("tail_lines")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let json_path = args.get("json_path").and_then(Value::as_str);
        let grep = args.get("grep").and_then(Value::as_str);
        let as_markdown = args
            .get("as_markdown")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let redact = args.get("redact").and_then(Value::as_bool).unwrap_or(false);
        let max_tokens = args
            .get("max_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(1500) as usize;

        let slice = self.store.read_page(
            page_id,
            &ReadOptions {
                start_line,
                end_line,
                tail_lines,
                json_path,
                grep,
                as_markdown,
                redact,
                max_tokens,
            },
        )?;
        let trunc_note = if slice.truncated {
            " [TRUNCATED at max_tokens cap]"
        } else {
            ""
        };
        Ok(format!(
            "page={} ({}) lines={}..{}/{} delivered_tokens={}{trunc_note}\n\n{}",
            slice.page_id,
            slice.label,
            slice.start_line,
            slice.end_line,
            slice.total_lines,
            slice.delivered_tokens,
            slice.content
        ))
    }

    pub fn telemetry_json(&mut self) -> Value {
        let _ = self.store.refresh();
        serde_json::to_value(self.store.telemetry()).unwrap_or_else(|_| json!({}))
    }

    fn tool_list(&mut self, args: &Value) -> Result<String, String> {
        self.store.refresh()?;
        let format = args
            .get("format")
            .and_then(Value::as_str)
            .and_then(FormatKind::parse_hint);
        let tag = args.get("tag").and_then(Value::as_str);
        let pages = self.store.list_pages_filtered(format, tag);
        if pages.is_empty() {
            return Ok("No matching pages stored.".to_string());
        }
        let mut out = format!("Stored pages ({}):\n", pages.len());
        for p in pages {
            let tag_str = if p.tags.is_empty() {
                String::new()
            } else {
                format!(" | tags=[{}]", p.tags.join(","))
            };
            out.push_str(&format!(
                "- {} | {} | format={} | lines={} | raw_tokens={} | disk={} B (raw {} B){tag_str}\n",
                p.id,
                p.label,
                p.format.as_str(),
                p.line_count,
                p.raw_tokens,
                p.compressed_bytes,
                p.raw_bytes
            ));
        }
        Ok(out)
    }

    fn tool_stats(&mut self) -> Result<String, String> {
        self.store.refresh()?;
        let t = self.store.telemetry();
        serde_json::to_string_pretty(&t).map_err(|e| format!("Serialize error: {e}"))
    }

    fn tool_delete(&mut self, args: &Value) -> Result<String, String> {
        if args
            .get("clear_all")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let n = self.store.clear_all()?;
            return Ok(format!("Cleared {n} page(s)."));
        }
        let page_id = args
            .get("page_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "Provide 'page_id' or 'clear_all: true'".to_string())?;
        let removed = self.store.delete_page(page_id)?;
        if removed {
            Ok(format!("Deleted page {page_id}."))
        } else {
            Ok(format!("Page {page_id} not found."))
        }
    }

    fn tool_exec(&mut self, args: &Value) -> Result<String, String> {
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing required argument 'command'".to_string())?;
        let cwd = args.get("cwd").and_then(Value::as_str);
        let label = args.get("label").and_then(Value::as_str).unwrap_or(command);
        let inline_max_tokens = args
            .get("inline_max_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(300) as usize;
        let timeout_secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(30)
            .clamp(1, 300);

        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.arg("/C").arg(command);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new("sh");
            c.arg("-c").arg(command);
            c
        };
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }

        let started = Instant::now();
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn command: {e}"))?;

        // Drain stdout and stderr concurrently with a memory cap so large outputs never deadlock or OOM.
        let max_bytes = self.store.limits().max_ingest_bytes;
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdout_reader = std::thread::spawn(move || drain_pipe_capped(stdout_pipe, max_bytes));
        let stderr_reader = std::thread::spawn(move || drain_pipe_capped(stderr_pipe, max_bytes));

        let deadline = Duration::from_secs(timeout_secs);
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|e| format!("Wait error: {e}"))? {
                break status;
            }
            if started.elapsed() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(format!("Command timed out after {timeout_secs}s"));
            }
            std::thread::sleep(Duration::from_millis(20));
        };

        let (stdout_bytes, stdout_truncated) = stdout_reader.join().unwrap_or_default();
        let (stderr_bytes, stderr_truncated) = stderr_reader.join().unwrap_or_default();
        let exit_code = status.code().unwrap_or(-1);
        let elapsed_ms = started.elapsed().as_millis();

        let mut combined = String::from_utf8_lossy(&stdout_bytes).into_owned();
        if stdout_truncated {
            combined.push_str("\n... [stdout truncated at max_ingest_bytes cap]\n");
        }
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        if !stderr.is_empty() {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str("--- stderr ---\n");
            combined.push_str(&stderr);
            if stderr_truncated {
                combined.push_str("\n... [stderr truncated at max_ingest_bytes cap]\n");
            }
        }
        if combined.len() > max_bytes {
            let mut cut = max_bytes;
            while cut > 0 && !combined.is_char_boundary(cut) {
                cut -= 1;
            }
            combined.truncate(cut);
        }

        if self.store.limits().redact_secrets {
            combined = crate::redact::redact_text(&combined).text;
        }

        let raw_tokens = estimate_tokens(&combined);
        if raw_tokens <= inline_max_tokens {
            return Ok(format!(
                "exit_code: {exit_code} ({elapsed_ms}ms, {raw_tokens} tokens, inline)\n\n{combined}"
            ));
        }

        let res = self.store.ingest(&combined, label, None)?;
        Ok(format!(
            "exit_code: {exit_code} ({elapsed_ms}ms) -> AUTO-PAGED\npage_id: {}\nraw_tokens: {} -> summary_tokens: {} ({:.2}% context saved)\nUse page_search or page_read with page_id={} for exact lines.\n\n{}",
            res.page.id,
            res.page.raw_tokens,
            res.summary_tokens,
            res.reduction_pct,
            res.page.id,
            res.page.summary
        ))
    }

    fn tool_checkpoint(&mut self, args: &Value) -> Result<String, String> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("load")
            .trim()
            .to_ascii_lowercase();
        let session = args
            .get("session")
            .and_then(Value::as_str)
            .unwrap_or("default");

        match action.as_str() {
            "save" => {
                let get_str_vec = |key: &str| -> Vec<String> {
                    args.get(key)
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(ToString::to_string)
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let update = CheckpointUpdate {
                    session: session.to_string(),
                    goal: args
                        .get("goal")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    decisions: get_str_vec("decisions"),
                    active_files: get_str_vec("active_files"),
                    open_questions: get_str_vec("open_questions"),
                    next_steps: get_str_vec("next_steps"),
                    notes: get_str_vec("notes"),
                    linked_pages: get_str_vec("linked_pages"),
                    replace: args
                        .get("replace")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
                let cp = save_checkpoint(self.store.root(), &update)?;
                Ok(format!(
                    "Checkpoint saved: session={} (decisions={}, active_files={}, next_steps={})\n\n{}",
                    cp.session,
                    cp.decisions.len(),
                    cp.active_files.len(),
                    cp.next_steps.len(),
                    render_checkpoint_markdown(&cp)
                ))
            }
            "load" => match load_checkpoint(self.store.root(), session)? {
                Some(cp) => Ok(render_checkpoint_markdown(&cp)),
                None => Ok(format!("No checkpoint saved for session '{session}'.")),
            },
            "list" => {
                let items = list_checkpoints(self.store.root())?;
                if items.is_empty() {
                    return Ok("No session checkpoints stored yet.".to_string());
                }
                let mut out = format!("Session checkpoints ({}):\n", items.len());
                for cp in items {
                    let goal = cp.goal.as_deref().unwrap_or("(no goal)");
                    out.push_str(&format!(
                        "- {} | decisions={} | files={} | next={} | goal={goal}\n",
                        cp.session,
                        cp.decisions.len(),
                        cp.active_files.len(),
                        cp.next_steps.len()
                    ));
                }
                Ok(out)
            }
            "clear" => {
                let removed = clear_checkpoint(self.store.root(), session)?;
                if removed {
                    Ok(format!("Cleared checkpoint for session '{session}'."))
                } else {
                    Ok(format!("No checkpoint found for session '{session}'."))
                }
            }
            other => Err(format!(
                "Invalid checkpoint action '{other}'. Valid values: load, save, list, clear"
            )),
        }
    }

    fn handle_resources_list(&mut self) -> Value {
        let _ = self.store.refresh();
        let mut resources: Vec<Value> = self
            .store
            .list_pages()
            .into_iter()
            .map(|p| {
                json!({
                    "uri": format!("ctxpage://pages/{}", p.id),
                    "name": p.label,
                    "description": format!("{} ({} tokens, {} lines)", p.format.as_str(), p.raw_tokens, p.line_count),
                    "mimeType": "text/plain"
                })
            })
            .collect();
        if let Ok(checkpoints) = list_checkpoints(self.store.root()) {
            for cp in checkpoints {
                resources.push(json!({
                    "uri": format!("ctxpage://checkpoints/{}", cp.session),
                    "name": format!("checkpoint:{}", cp.session),
                    "description": cp.goal.unwrap_or_else(|| format!(
                        "{} decisions, {} active files",
                        cp.decisions.len(),
                        cp.active_files.len()
                    )),
                    "mimeType": "text/markdown"
                }));
            }
        }
        json!({ "resources": resources })
    }

    fn handle_resources_read(&mut self, params: &Value) -> Result<Value, (i64, String)> {
        let _ = self.store.refresh();
        let uri = params
            .get("uri")
            .and_then(Value::as_str)
            .ok_or_else(|| (-32602, "Missing 'uri'".to_string()))?;
        if let Some(session) = uri.strip_prefix("ctxpage://checkpoints/") {
            let cp = load_checkpoint(self.store.root(), session)
                .map_err(|e| (-32603, e))?
                .ok_or_else(|| (-32002, format!("Checkpoint not found: {session}")))?;
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": render_checkpoint_markdown(&cp)
                }]
            }));
        }
        let page_id = uri
            .strip_prefix("ctxpage://pages/")
            .ok_or_else(|| (-32602, format!("Unsupported resource URI: {uri}")))?;
        let meta = self
            .store
            .get_meta(page_id)
            .ok_or_else(|| (-32002, format!("Page not found: {page_id}")))?;
        Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/plain",
                "text": meta.summary
            }]
        }))
    }

    fn handle_resource_templates_list(&self) -> Value {
        json!({
            "resourceTemplates": [
                {
                    "uriTemplate": "ctxpage://pages/{page_id}",
                    "name": "Stored Page Summary",
                    "description": "Structural summary for any stored page_id in ctxpage-mcp.",
                    "mimeType": "text/plain"
                },
                {
                    "uriTemplate": "ctxpage://checkpoints/{session}",
                    "name": "Session Checkpoint",
                    "description": "Disk-backed compaction checkpoint Markdown for a session name.",
                    "mimeType": "text/markdown"
                }
            ]
        })
    }

    fn handle_prompts_list(&self) -> Value {
        json!({
            "prompts": [
                {
                    "name": "investigate-log",
                    "description": "Ingest a large log file (plain or .gz) with optional redaction, locate errors via BM25+/regex, and read only matching slices.",
                    "arguments": [
                        { "name": "file_path", "description": "Path to the log file to inspect", "required": true },
                        { "name": "query", "description": "Optional initial error keyword or pattern", "required": false }
                    ]
                },
                {
                    "name": "analyze-har",
                    "description": "Ingest a DevTools .har trace, review status/latency/schema summary, and inspect failing entries via json_path.",
                    "arguments": [
                        { "name": "file_path", "description": "Path to the .har network archive", "required": true }
                    ]
                },
                {
                    "name": "inspect-database",
                    "description": "Inspect a SQLite 3 (.sqlite/.db) or Apache Parquet (.parquet) file without loading external tools.",
                    "arguments": [
                        { "name": "file_path", "description": "Path to the .sqlite/.db or .parquet file", "required": true }
                    ]
                },
                {
                    "name": "resume-checkpoint",
                    "description": "Load saved session checkpoint memory and list active stored pages after context compaction.",
                    "arguments": [
                        { "name": "session", "description": "Session name (defaults to 'default')", "required": false }
                    ]
                }
            ]
        })
    }

    fn handle_prompts_get(&self, params: &Value) -> Result<Value, (i64, String)> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| (-32602, "Missing prompt 'name'".to_string()))?;
        let args = params.get("arguments").unwrap_or(&Value::Null);

        let (description, text) = match name {
            "investigate-log" => {
                let file_path = args
                    .get("file_path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| (-32602, "Missing required argument 'file_path'".to_string()))?;
                let query = args
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or("ERROR OR FATAL OR panic");
                (
                    "Investigate a large log file via ctxpage-mcp without flooding context.",
                    format!(
                        "1. Call `page_ingest(file_path=\"{file_path}\", redact=true)` to store and summarize the log.\n2. Inspect the top deduplicated error clusters in the returned summary.\n3. Call `page_search(query=\"{query}\", page_id=<id>, mode=\"bm25\")` or `page_read(page_id=<id>, grep=\"ERROR|WARN\")` to pull only the relevant lines.\n4. Save key findings via `page_checkpoint(action=\"save\", ...)`."
                    ),
                )
            }
            "analyze-har" => {
                let file_path = args
                    .get("file_path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| (-32602, "Missing required argument 'file_path'".to_string()))?;
                (
                    "Analyze a DevTools HAR trace for failed requests, latency spikes, and API payload schemas.",
                    format!(
                        "1. Call `page_ingest(file_path=\"{file_path}\", redact=true)` to compute status buckets, p50/p95/p99 latency, failed `entries[i]`, slowest requests, and deduplicated JSON API schemas.\n2. For any failing `entries[i]`, call `page_read(page_id=<id>, json_path=\"log.entries[i].response.content.text\", redact=true)` to inspect the exact response payload."
                    ),
                )
            }
            "inspect-database" => {
                let file_path = args
                    .get("file_path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| (-32602, "Missing required argument 'file_path'".to_string()))?;
                (
                    "Inspect SQLite or Parquet schema and storage stats in pure Rust.",
                    format!(
                        "1. Call `page_ingest(file_path=\"{file_path}\")` to extract the schema, row counts, sample rows (SQLite) or column codecs/stats (Parquet).\n2. Use `page_search` or `page_read` on the returned `page_id` to inspect specific tables, columns, or row groups."
                    ),
                )
            }
            "resume-checkpoint" => {
                let session = args
                    .get("session")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                (
                    "Restore saved session state after context compaction.",
                    format!(
                        "1. Call `page_checkpoint(action=\"load\", session=\"{session}\")` to restore goal, decisions, active files, next steps, and linked pages.\n2. Call `page_list()` to confirm which stored pages remain available for `page_search` / `page_read`."
                    ),
                )
            }
            other => return Err((-32602, format!("Unknown prompt: {other}"))),
        };

        Ok(json!({
            "description": description,
            "messages": [
                {
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": text
                    }
                }
            ]
        }))
    }
}

fn drain_pipe_capped<R: std::io::Read>(pipe: Option<R>, max_bytes: usize) -> (Vec<u8>, bool) {
    let Some(mut reader) = pipe else {
        return (Vec::new(), false);
    };
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if kept.len() < max_bytes {
                    let room = max_bytes - kept.len();
                    if n <= room {
                        kept.extend_from_slice(&chunk[..n]);
                    } else {
                        kept.extend_from_slice(&chunk[..room]);
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
        }
    }
    (kept, truncated)
}
