---
name: ctxpage-mcp
description: Store large logs, JSON/JSONL, HAR traces, SQLite/Parquet/PDF files, HTML snapshots, diffs, and source files on disk via ctxpage-mcp, search/read only matching slices, and persist session checkpoints across context compaction.
---

# Using `ctxpage-mcp`

When a file, log, API dump, `.har` trace, `.sqlite`/`.parquet`/`.pdf`, or command output is larger than a few kilobytes, keep the raw bytes out of the conversation context:

1. Call `page_ingest(file_path=..., tags=[...], redact=true)` (supports plain text, `.gz`, `.har`, `.sqlite`/`.db`, `.parquet`, `.pdf`) or `page_exec(command=...)` (if enabled) to store the payload on disk and read its short structural summary and `page_id`. Pass `redact=true` for logs or HAR traces that may contain credentials.
2. Call `page_search(query=..., page_id=..., format=..., tag=..., mode="bm25" | "regex")` to locate exact line numbers. BM25+ supports `"exact phrase"`, `-exclude`, and `prefix*`.
3. Call `page_read(page_id=..., start_line=..., end_line=...)`, `page_read(page_id=..., tail_lines=50)`, `page_read(page_id=..., grep="ERROR|WARN")`, `page_read(page_id=..., json_path="...")`, or `page_read(page_id=..., as_markdown=true)` (for HTML) to fetch only the slice you need.
4. Before long tasks or context compaction, call `page_checkpoint(action="save", goal=..., decisions=[...], active_files=[...], next_steps=[...])` so key decisions and active files survive compaction; call `page_checkpoint(action="load")` to resume.
5. Call `page_stats()` if you want to check raw vs. delivered token counts for the current store.
