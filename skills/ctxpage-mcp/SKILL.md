---
name: ctxpage-mcp
description: Store large logs, JSON payloads, HTML snapshots, diffs, and source files on disk via ctxpage-mcp instead of pasting them into context, then retrieve only matching lines or paths.
---

# Using `ctxpage-mcp`

When a file, log, API response, or command output is larger than a few kilobytes, keep the raw bytes out of the conversation context:

1. Call `page_ingest(file_path=...)` (or `page_exec(command=...)` if enabled) to store the payload on disk and read its short structural summary and `page_id`.
2. Call `page_search(query=..., page_id=..., mode="bm25" | "regex")` to locate the relevant line numbers.
3. Call `page_read(page_id=..., start_line=..., end_line=...)`, `page_read(page_id=..., json_path="...")`, or `page_read(page_id=..., as_markdown=true)` (for HTML) to fetch only the slice you need.
4. Call `page_stats()` if you want to check raw vs. delivered token counts for the current store.
