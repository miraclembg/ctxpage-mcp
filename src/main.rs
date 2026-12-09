#![forbid(unsafe_code)]

use clap::{Parser, Subcommand};
use ctxpage_mcp::bench::{run_1m_benchmark, run_path_benchmark};
use ctxpage_mcp::checkpoint::{
    CheckpointUpdate, clear_checkpoint, list_checkpoints, load_checkpoint,
    render_checkpoint_markdown, save_checkpoint,
};
use ctxpage_mcp::hook::process_hook_input;
use ctxpage_mcp::http::{HttpMcpConfig, serve_http};
use ctxpage_mcp::mcp::McpServer;
use ctxpage_mcp::setup::{AgentKind, SetupOptions, run_doctor, run_setup};
use ctxpage_mcp::store::{
    DEFAULT_MAX_INGEST_BYTES, GcOptions, PageStore, ReadOptions, StoreLimits, parse_duration_spec,
};
use std::io::Read;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "ctxpage-mcp",
    version,
    about = "Local MCP server and CLI in safe Rust for disk-backed paging and search over large logs, JSON, HTML, diffs, and code."
)]
struct Cli {
    /// Directory for compressed page store & per-page BM25 index (default: $CTXPAGE_DIR or ~/.ctxpage)
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    /// Enable the `page_exec` shell tool in MCP mode (disabled by default for strict read-only safety)
    #[arg(long, global = true, default_value_t = false)]
    allow_exec: bool,

    /// Maximum single-input ingest size in MiB (default: $CTXPAGE_MAX_INGEST_MB or 64)
    #[arg(long, global = true)]
    max_ingest_mb: Option<f64>,

    /// Optional auto-GC total store cap in MiB on ingest (or $CTXPAGE_MAX_MB)
    #[arg(long, global = true)]
    max_store_mb: Option<f64>,

    /// Optional auto-GC page TTL on ingest, e.g. 7d or 24h (or $CTXPAGE_TTL)
    #[arg(long, global = true)]
    ttl: Option<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Start the MCP JSON-RPC 2.0 server (stdio by default, or Streamable HTTP with --http)
    Serve {
        /// Optional HTTP bind address (e.g. 127.0.0.1:8787) for Streamable HTTP MCP (`POST /mcp`, `GET /health`)
        #[arg(long)]
        http: Option<String>,
        /// Optional Bearer token required in `Authorization: Bearer <TOKEN>` when --http is enabled
        #[arg(long)]
        auth_token: Option<String>,
    },
    /// Register ctxpage-mcp with detected coding agents (Claude Code, Cursor, Gemini CLI, Codex, OpenCode)
    Setup {
        /// Specific agents to configure (repeatable): claude, cursor, gemini, codex, opencode
        #[arg(long = "agent")]
        agents: Vec<String>,
        /// Also install a PostToolUse Bash auto-paging hook for Claude Code (~/.claude/settings.json)
        #[arg(long, default_value_t = false)]
        with_hooks: bool,
        /// Preview changes without writing files
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// Remove ctxpage-mcp entries instead of adding them
        #[arg(long, default_value_t = false)]
        remove: bool,
        /// Skip creating `.ctxpage.bak` backups before editing existing config files
        #[arg(long, default_value_t = false)]
        no_backup: bool,
    },
    /// Check binary, page store health, and which coding agents are configured
    Doctor,
    /// Ingest a file (plain text, `.gz`, `.har`, `.sqlite`, `.parquet`, `.pdf`) or stdin ('-') into the page store
    Ingest {
        /// File path to ingest (plain text, `.gz`, `.har`, `.sqlite`, `.parquet`, `.pdf`), or '-' for stdin
        #[arg(default_value = "-")]
        input: String,
        #[arg(short, long)]
        label: Option<String>,
        #[arg(short, long)]
        format: Option<String>,
    },
    /// Handle Claude Code PostToolUse / SessionStart(compact) hook JSON or raw piped command output on stdin
    Hook {
        /// Outputs at or below this estimated token budget pass through unchanged
        #[arg(long, default_value_t = 1500)]
        inline_max_tokens: usize,
        /// Optional label override for paged output
        #[arg(short, long)]
        label: Option<String>,
    },
    /// Save, load, list, or clear session checkpoints (compaction memory on disk)
    Checkpoint {
        #[command(subcommand)]
        action: CheckpointCommand,
    },
    /// Search stored pages via BM25 or regex
    Search {
        query: String,
        #[arg(short, long)]
        page_id: Option<String>,
        #[arg(short, long, default_value = "bm25")]
        mode: String,
        #[arg(short = 'n', long, default_value_t = 5)]
        limit: usize,
        #[arg(short = 'C', long, default_value_t = 3)]
        context_lines: usize,
    },
    /// Read an exact line slice, tail lines, clean Markdown (for HTML), or JSON/JSONL path from a stored page
    Read {
        page_id: String,
        #[arg(long)]
        start_line: Option<usize>,
        #[arg(long)]
        end_line: Option<usize>,
        /// Read the last N lines of the page (overrides --start-line / --end-line)
        #[arg(long)]
        tail: Option<usize>,
        #[arg(long)]
        json_path: Option<String>,
        /// Convert HTML pages to clean Markdown before slicing
        #[arg(long, default_value_t = false)]
        markdown: bool,
        #[arg(long, default_value_t = 1500)]
        max_tokens: usize,
    },
    /// List all stored pages
    List,
    /// Show token savings & compression telemetry
    Stats,
    /// Delete a single page or all pages
    Clear {
        /// Optional specific page_id; omits to clear all
        page_id: Option<String>,
    },
    /// Prune oldest stored pages by age and/or total store size limit
    Gc {
        /// Maximum total store size in MiB (deletes oldest pages until at or under this limit)
        #[arg(long)]
        max_mb: Option<f64>,
        /// Delete pages older than this duration (e.g. 7d, 24h, 30m, 45s)
        #[arg(long)]
        older_than: Option<String>,
        /// Preview which pages would be deleted without modifying the store
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
    /// Run the built-in synthetic benchmark suite, or benchmark a real file/directory with --path
    Bench {
        /// Real file or directory (logs, JSON, HTML, source code, etc.) to benchmark
        #[arg(long)]
        path: Option<PathBuf>,
        /// Optional search query to run against benchmarked files (auto-selected per file if omitted)
        #[arg(long)]
        query: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum CheckpointCommand {
    /// Save or merge decisions, active files, and next steps into a session checkpoint
    Save {
        #[arg(long, default_value = "default")]
        session: String,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long = "decision")]
        decisions: Vec<String>,
        #[arg(long = "file")]
        active_files: Vec<String>,
        #[arg(long = "question")]
        open_questions: Vec<String>,
        #[arg(long = "next")]
        next_steps: Vec<String>,
        #[arg(long = "note")]
        notes: Vec<String>,
        #[arg(long = "page-id")]
        linked_pages: Vec<String>,
        /// Overwrite existing checkpoint instead of merging
        #[arg(long, default_value_t = false)]
        replace: bool,
    },
    /// Load a saved session checkpoint as compact Markdown (or JSON with --json)
    Load {
        #[arg(long, default_value = "default")]
        session: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// List all saved session checkpoints
    List,
    /// Remove a saved session checkpoint
    Clear {
        #[arg(long, default_value = "default")]
        session: String,
    },
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

fn current_binary_path() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok().or(Some(p)))
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "ctxpage-mcp".to_string())
}

fn default_data_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("CTXPAGE_DIR")
        && !env_dir.trim().is_empty()
    {
        return PathBuf::from(env_dir);
    }
    home_dir().join(".ctxpage")
}

fn parse_env_f64(var: &str) -> Result<Option<f64>, String> {
    match std::env::var(var) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<f64>()
            .map(Some)
            .map_err(|_| format!("Invalid numeric value in {var}: '{raw}'")),
        _ => Ok(None),
    }
}

fn resolve_store_limits(cli: &Cli) -> Result<StoreLimits, String> {
    let max_ingest_mb = match cli.max_ingest_mb {
        Some(v) => Some(v),
        None => parse_env_f64("CTXPAGE_MAX_INGEST_MB")?,
    };
    let max_ingest_bytes = match max_ingest_mb {
        Some(mb) => {
            if !mb.is_finite() || mb <= 0.0 {
                return Err("--max-ingest-mb / CTXPAGE_MAX_INGEST_MB must be > 0".to_string());
            }
            ((mb * 1024.0 * 1024.0).round() as usize).max(1)
        }
        None => DEFAULT_MAX_INGEST_BYTES,
    };

    let max_store_mb = match cli.max_store_mb {
        Some(v) => Some(v),
        None => parse_env_f64("CTXPAGE_MAX_MB")?,
    };
    let auto_gc_max_bytes = match max_store_mb {
        Some(mb) => {
            if !mb.is_finite() || mb < 0.0 {
                return Err("--max-store-mb / CTXPAGE_MAX_MB must be >= 0".to_string());
            }
            Some((mb * 1024.0 * 1024.0).round() as u64)
        }
        None => None,
    };

    let ttl_spec = cli.ttl.clone().or_else(|| {
        std::env::var("CTXPAGE_TTL")
            .ok()
            .filter(|s| !s.trim().is_empty())
    });
    let auto_gc_ttl = match ttl_spec {
        Some(spec) => Some(parse_duration_spec(&spec)?),
        None => None,
    };

    Ok(StoreLimits {
        max_ingest_bytes,
        auto_gc_max_bytes,
        auto_gc_ttl,
    })
}

fn read_stdin_bounded(max_bytes: usize) -> Result<String, String> {
    let mut buf = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    std::io::stdin()
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Failed to read stdin: {e}"))?;
    if buf.len() > max_bytes {
        return Err(format!(
            "stdin exceeds max ingest limit of {max_bytes} bytes (override with --max-ingest-mb or CTXPAGE_MAX_INGEST_MB)"
        ));
    }
    String::from_utf8(buf).map_err(|e| format!("stdin is not valid UTF-8: {e}"))
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();
    let limits = resolve_store_limits(&cli)?;
    let data_dir = cli.data_dir.unwrap_or_else(default_data_dir);

    match cli.command.unwrap_or(Commands::Serve {
        http: None,
        auth_token: None,
    }) {
        Commands::Serve { http, auth_token } => {
            let store = PageStore::open_with_limits(&data_dir, limits)?;
            let mut server = McpServer::new(store, cli.allow_exec);
            if let Some(bind_addr) = http {
                serve_http(
                    &mut server,
                    &HttpMcpConfig {
                        bind_addr,
                        auth_token,
                    },
                )
            } else {
                server.run_stdio()
            }
        }
        Commands::Setup {
            agents,
            with_hooks,
            dry_run,
            remove,
            no_backup,
        } => {
            let mut parsed = Vec::with_capacity(agents.len());
            for a in &agents {
                parsed.push(AgentKind::parse(a)?);
            }
            let opts = SetupOptions {
                home: home_dir(),
                binary_path: current_binary_path(),
                agents: parsed,
                allow_exec: cli.allow_exec,
                with_hooks,
                dry_run,
                remove,
                no_backup,
            };
            let reports = run_setup(&opts)?;
            if reports.is_empty() {
                println!(
                    "No coding agents auto-detected under {}. Pass --agent claude|cursor|gemini|codex|opencode to create a config explicitly.",
                    opts.home.display()
                );
                return Ok(());
            }
            for r in reports {
                println!(
                    "{:12} {:16} {}",
                    r.agent.display_name(),
                    r.action,
                    r.config_path.display()
                );
                if let Some(sp) = r.skill_path {
                    let skill_label = match (remove, dry_run) {
                        (true, true) => "would rm skill",
                        (true, false) => "skill removed",
                        (false, true) => "would add skill",
                        (false, false) => "skill",
                    };
                    println!("{:12} {:16} {}", "", skill_label, sp.display());
                }
                if let Some(hp) = r.hook_path {
                    let hook_label = match (remove, dry_run) {
                        (true, true) => "would rm hook",
                        (true, false) => "hook removed",
                        (false, true) => "would add hook",
                        (false, false) => "hook",
                    };
                    println!("{:12} {:16} {}", "", hook_label, hp.display());
                }
            }
            if !dry_run && !remove {
                println!("\nRestart your agent(s) to load the `ctxpage` MCP server.");
            }
            Ok(())
        }
        Commands::Doctor => {
            let checks = run_doctor(&home_dir(), &data_dir, &current_binary_path());
            for c in &checks {
                let status = if c.ok { "ok  " } else { "warn" };
                println!("{status}  {:14} {}", c.name, c.detail);
            }
            Ok(())
        }
        Commands::Ingest {
            input,
            label,
            format,
        } => {
            let max_bytes = limits.max_ingest_bytes;
            let mut store = PageStore::open_with_limits(&data_dir, limits)?;
            let res = if input == "-" {
                let buf = read_stdin_bounded(max_bytes)?;
                let lbl = label.as_deref().unwrap_or("stdin");
                store.ingest(&buf, lbl, format.as_deref())?
            } else {
                store.ingest_file(&input, label.as_deref(), format.as_deref())?
            };
            println!(
                "page_id: {} (dedup={})\nraw_tokens: {} -> summary_tokens: {} ({:.2}% saved)\ndisk: {} B -> {} B\n\n{}",
                res.page.id,
                res.deduplicated,
                res.page.raw_tokens,
                res.summary_tokens,
                res.reduction_pct,
                res.page.raw_bytes,
                res.page.compressed_bytes,
                res.page.summary
            );
            Ok(())
        }
        Commands::Hook {
            inline_max_tokens,
            label,
        } => {
            let max_bytes = limits.max_ingest_bytes;
            let mut store = PageStore::open_with_limits(&data_dir, limits)?;
            let raw = read_stdin_bounded(max_bytes)?;
            let outcome =
                process_hook_input(&mut store, &raw, inline_max_tokens, label.as_deref())?;
            print!("{}", outcome.output);
            if !outcome.output.is_empty() && !outcome.output.ends_with('\n') {
                println!();
            }
            Ok(())
        }
        Commands::Checkpoint { action } => {
            std::fs::create_dir_all(&data_dir).map_err(|e| {
                format!(
                    "Failed to create store directory {}: {e}",
                    data_dir.display()
                )
            })?;
            match action {
                CheckpointCommand::Save {
                    session,
                    goal,
                    decisions,
                    active_files,
                    open_questions,
                    next_steps,
                    notes,
                    linked_pages,
                    replace,
                } => {
                    let cp = save_checkpoint(
                        &data_dir,
                        &CheckpointUpdate {
                            session,
                            goal,
                            decisions,
                            active_files,
                            open_questions,
                            next_steps,
                            notes,
                            linked_pages,
                            replace,
                        },
                    )?;
                    print!("{}", render_checkpoint_markdown(&cp));
                    Ok(())
                }
                CheckpointCommand::Load { session, json } => {
                    match load_checkpoint(&data_dir, &session)? {
                        Some(cp) => {
                            if json {
                                let s = serde_json::to_string_pretty(&cp)
                                    .map_err(|e| format!("Failed to format checkpoint: {e}"))?;
                                println!("{s}");
                            } else {
                                print!("{}", render_checkpoint_markdown(&cp));
                            }
                        }
                        None => println!("No checkpoint saved for session '{session}'."),
                    }
                    Ok(())
                }
                CheckpointCommand::List => {
                    let items = list_checkpoints(&data_dir)?;
                    if items.is_empty() {
                        println!("No checkpoints stored in {}.", data_dir.display());
                        return Ok(());
                    }
                    for cp in items {
                        println!(
                            "{:20}  decisions={:<3}  files={:<3}  next={:<3}  {}",
                            cp.session,
                            cp.decisions.len(),
                            cp.active_files.len(),
                            cp.next_steps.len(),
                            cp.goal.as_deref().unwrap_or("(no goal)")
                        );
                    }
                    Ok(())
                }
                CheckpointCommand::Clear { session } => {
                    let removed = clear_checkpoint(&data_dir, &session)?;
                    println!("cleared={removed} session={session}");
                    Ok(())
                }
            }
        }
        Commands::Search {
            query,
            page_id,
            mode,
            limit,
            context_lines,
        } => {
            let mut store = PageStore::open_with_limits(&data_dir, limits)?;
            let hits = store.search(&query, page_id.as_deref(), &mode, limit, context_lines)?;
            if hits.is_empty() {
                println!("No matches found.");
                return Ok(());
            }
            for (i, h) in hits.iter().enumerate() {
                println!(
                    "[#{}] {} ({}) L{}..L{} score={:.3}\n{}\n",
                    i + 1,
                    h.page_id,
                    h.label,
                    h.start_line,
                    h.end_line,
                    h.score,
                    h.snippet
                );
            }
            Ok(())
        }
        Commands::Read {
            page_id,
            start_line,
            end_line,
            tail,
            json_path,
            markdown,
            max_tokens,
        } => {
            let mut store = PageStore::open_with_limits(&data_dir, limits)?;
            let slice = store.read_page(
                &page_id,
                &ReadOptions {
                    start_line,
                    end_line,
                    tail_lines: tail,
                    json_path: json_path.as_deref(),
                    as_markdown: markdown,
                    max_tokens,
                },
            )?;
            println!(
                "# {} ({}) L{}..L{}/{} tokens={} truncated={}\n{}",
                slice.page_id,
                slice.label,
                slice.start_line,
                slice.end_line,
                slice.total_lines,
                slice.delivered_tokens,
                slice.truncated,
                slice.content
            );
            Ok(())
        }
        Commands::List => {
            let store = PageStore::open(&data_dir)?;
            let pages = store.list_pages();
            if pages.is_empty() {
                println!("No pages stored in {}.", store.root().display());
                return Ok(());
            }
            for p in pages {
                println!(
                    "{}  {:8}  {:>9} tok  {:>8} B disk  {}",
                    p.id,
                    p.format.as_str(),
                    p.raw_tokens,
                    p.compressed_bytes,
                    p.label
                );
            }
            Ok(())
        }
        Commands::Stats => {
            let store = PageStore::open(&data_dir)?;
            let t = store.telemetry();
            let json = serde_json::to_string_pretty(&t)
                .map_err(|e| format!("Failed to format stats: {e}"))?;
            println!("{json}");
            Ok(())
        }
        Commands::Clear { page_id } => {
            let mut store = PageStore::open(&data_dir)?;
            if let Some(pid) = page_id {
                let removed = store.delete_page(&pid)?;
                println!("deleted={removed} page_id={pid}");
            } else {
                let n = store.clear_all()?;
                println!("Cleared {n} page(s).");
            }
            Ok(())
        }
        Commands::Gc {
            max_mb,
            older_than,
            dry_run,
        } => {
            let max_bytes = match max_mb {
                Some(mb) => {
                    if !mb.is_finite() || mb < 0.0 {
                        return Err("--max-mb must be a non-negative finite number".to_string());
                    }
                    Some((mb * 1024.0 * 1024.0).round() as u64)
                }
                None => None,
            };
            let older_than_dur = match older_than {
                Some(spec) => Some(parse_duration_spec(&spec)?),
                None => None,
            };
            let mut store = PageStore::open(&data_dir)?;
            let report = store.gc(&GcOptions {
                max_bytes,
                older_than: older_than_dur,
                dry_run,
            })?;

            let verb = if report.dry_run {
                "would remove"
            } else {
                "removed"
            };
            for p in &report.removed_pages {
                println!(
                    "{verb}  {}  {:>9} B  ({:<10})  {}",
                    p.id, p.disk_bytes, p.reason, p.label
                );
            }
            let prefix = if report.dry_run { "gc (dry-run)" } else { "gc" };
            println!(
                "{prefix}: {verb} {}/{} page(s), {} B (remaining: {} page(s), {} B)",
                report.removed_pages.len(),
                report.scanned_pages,
                report.freed_bytes,
                report.remaining_pages,
                report.remaining_bytes
            );
            Ok(())
        }
        Commands::Bench { path, query } => {
            let bench_dir =
                std::env::temp_dir().join(format!("ctxpage-bench-{}", std::process::id()));
            if let Some(target) = path {
                let res = run_path_benchmark(&target, &bench_dir, query.as_deref());
                let _ = std::fs::remove_dir_all(&bench_dir);
                let report = res?;

                println!(
                    "| File | Format | Raw Tokens | Delivered Tokens | Reduction | Ingest | Query | Disk Ratio |"
                );
                println!("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |");
                for r in &report.rows {
                    println!(
                        "| {} | {} | {} | {} | {:.2}% | {:.1} ms | {:.2} ms | {:.2}x |",
                        r.path,
                        r.format.as_str(),
                        r.raw_tokens,
                        r.delivered_tokens,
                        r.reduction_pct,
                        r.ingest_ms,
                        r.query_ms,
                        r.compression_ratio,
                    );
                }
                println!(
                    "\nTotal across {} file(s) (skipped {}): {} raw tokens -> {} delivered tokens ({:.2}% reduction), {} B raw -> {} B on disk ({:.2}x ratio), ingest {:.1} ms, query {:.2} ms",
                    report.rows.len(),
                    report.skipped_files,
                    report.total_raw_tokens,
                    report.total_delivered_tokens,
                    report.total_reduction_pct,
                    report.total_raw_bytes,
                    report.total_disk_bytes,
                    report.total_compression_ratio,
                    report.total_ingest_ms,
                    report.total_query_ms,
                );
                return Ok(());
            }

            let res = run_1m_benchmark(&bench_dir);
            let _ = std::fs::remove_dir_all(&bench_dir);
            let rows = res?;

            println!(
                "| Workload | Raw Tokens | Delivered Tokens | Saved | Ingest | Query | Disk Ratio | Needle Recall |"
            );
            println!("| --- | ---: | ---: | ---: | ---: | ---: | ---: | :---: |");
            let mut total_raw = 0usize;
            let mut total_deliv = 0usize;
            for r in &rows {
                total_raw += r.raw_tokens;
                total_deliv += r.delivered_tokens;
                println!(
                    "| {} | {} | {} | {:.2}% | {:.1} ms | {:.2} ms | {:.1}x | {} |",
                    r.workload,
                    r.raw_tokens,
                    r.delivered_tokens,
                    r.reduction_pct,
                    r.ingest_ms,
                    r.query_ms,
                    r.compression_ratio,
                    if r.needle_recalled { "PASS" } else { "FAIL" }
                );
            }
            let total_saved_pct = ctxpage_mcp::store::compute_reduction_pct(total_raw, total_deliv);
            println!(
                "\nTotal across workloads: {} raw tokens -> {} delivered tokens ({:.2}% reduction)",
                total_raw, total_deliv, total_saved_pct
            );
            Ok(())
        }
    }
}

fn main() {
    if let Err(err) = run() {
        eprintln!("ctxpage-mcp error: {err}");
        std::process::exit(1);
    }
}
