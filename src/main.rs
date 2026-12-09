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
use ctxpage_mcp::setup::{
    AgentKind, SetupOptions, is_agent_registered, render_generic_snippets, run_doctor, run_setup,
};
use ctxpage_mcp::store::{
    DEFAULT_MAX_INGEST_BYTES, GcOptions, IngestOptions, PageStore, ReadOptions, SearchOptions,
    StoreLimits, parse_duration_spec,
};
use ctxpage_mcp::types::FormatKind;
use std::io::Read;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "ctxpage-mcp",
    version,
    about = "Local MCP server and CLI in safe Rust for disk-backed paging, search, binary inspection, and compaction checkpoints."
)]
struct Cli {
    /// Directory for compressed page store & per-page BM25 index (default: $CTXPAGE_DIR or ~/.ctxpage)
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    /// Enable the `page_exec` shell tool in MCP mode (disabled by default for strict read-only safety)
    #[arg(long, global = true, default_value_t = false)]
    allow_exec: bool,

    /// Mask high-confidence secrets (Bearer/API keys, JWTs, AWS/GitHub tokens, DB passwords, PEM keys) on ingest/search/read (or $CTXPAGE_REDACT_SECRETS=1)
    #[arg(long, global = true, default_value_t = false)]
    redact_secrets: bool,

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
        /// Optional HTTP bind address (e.g. 127.0.0.1:8787) for Streamable HTTP MCP (`POST/DELETE /mcp`, `GET /health`)
        #[arg(long)]
        http: Option<String>,
        /// Optional Bearer token required in `Authorization: Bearer <TOKEN>` when --http is enabled
        #[arg(long)]
        auth_token: Option<String>,
    },
    /// Register ctxpage-mcp with detected AI agents (20 supported: Claude, Antigravity, Hermes, OpenClaw, Cursor, Windsurf, VS Code, Gemini, Codex, OpenCode, Zed, Goose, Kiro, Amazon Q, Amp, Factory, Qwen, Cline, Roo)
    Setup {
        /// Specific agents to configure (repeatable or comma-separated; run `--list-agents` for all names)
        #[arg(long = "agent")]
        agents: Vec<String>,
        /// List all 20 supported AI agents, their detection status, and config/skill paths
        #[arg(long, default_value_t = false)]
        list_agents: bool,
        /// Print generic JSON/YAML/TOML/HTTP MCP snippets for any other MCP client
        #[arg(long, default_value_t = false)]
        print_config: bool,
        /// Also install PostToolUse (Bash) and SessionStart (compact) hooks for Claude Code (~/.claude/settings.json)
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
    Doctor {
        /// Also verify SHA-256 payload and index integrity for every stored page
        #[arg(long, default_value_t = false)]
        verify_store: bool,
    },
    /// Verify SHA-256 integrity of stored payloads/indices and optionally repair or remove orphans
    Fsck {
        /// Rebuild missing/corrupt indices, drop broken manifest entries, and delete orphan files
        #[arg(long, default_value_t = false)]
        repair: bool,
        /// Print machine-readable JSON report
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Ingest a file (plain text, `.gz`, `.har`, `.sqlite`, `.parquet`, `.pdf`) or stdin ('-') into the page store
    Ingest {
        /// File path to ingest (plain text, `.gz`, `.har`, `.sqlite`, `.parquet`, `.pdf`), or '-' for stdin
        #[arg(default_value = "-")]
        input: String,
        #[arg(short, long)]
        label: Option<String>,
        #[arg(short, long)]
        format: Option<String>,
        /// Optional tags for organizing and filtering pages (repeatable)
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Mask high-confidence secrets before storing on disk
        #[arg(long, default_value_t = false)]
        redact: bool,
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
    /// Search stored pages via BM25+ (supports "phrase", -exclude, prefix*) or regex
    Search {
        query: String,
        #[arg(short, long)]
        page_id: Option<String>,
        #[arg(long)]
        format: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(short, long, default_value = "bm25")]
        mode: String,
        #[arg(short = 'n', long, default_value_t = 5)]
        limit: usize,
        #[arg(short = 'C', long, default_value_t = 3)]
        context_lines: usize,
        /// Mask high-confidence secrets in returned snippets
        #[arg(long, default_value_t = false)]
        redact: bool,
    },
    /// Read an exact line slice, tail lines, regex-filtered lines (--grep), clean Markdown, or JSON/JSONL/HAR path
    Read {
        page_id: String,
        #[arg(long)]
        start_line: Option<usize>,
        #[arg(long)]
        end_line: Option<usize>,
        /// Read the last N lines of the page (overrides --start-line / --end-line)
        #[arg(long)]
        tail: Option<usize>,
        /// Return only lines matching this regex within start_line..end_line
        #[arg(long)]
        grep: Option<String>,
        #[arg(long)]
        json_path: Option<String>,
        /// Convert HTML pages to clean Markdown before slicing
        #[arg(long, default_value_t = false)]
        markdown: bool,
        /// Mask high-confidence secrets in returned output
        #[arg(long, default_value_t = false)]
        redact: bool,
        #[arg(long, default_value_t = 1500)]
        max_tokens: usize,
    },
    /// List stored pages (optionally filtered by --format and/or --tag)
    List {
        #[arg(long)]
        format: Option<String>,
        #[arg(long)]
        tag: Option<String>,
    },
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

    let env_redact = std::env::var("CTXPAGE_REDACT_SECRETS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

    Ok(StoreLimits {
        max_ingest_bytes,
        auto_gc_max_bytes,
        auto_gc_ttl,
        redact_secrets: cli.redact_secrets || env_redact,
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
                    server,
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
            list_agents,
            print_config,
            with_hooks,
            dry_run,
            remove,
            no_backup,
        } => {
            let home = home_dir();
            let bin = current_binary_path();
            if list_agents {
                println!("{:15} {:15} {:12} CONFIG PATH", "AGENT", "NAME", "STATUS");
                for &agent in AgentKind::all() {
                    let cfg = agent.config_path(&home);
                    let status = if is_agent_registered(agent, &cfg) {
                        "registered"
                    } else if agent.is_detected(&home) {
                        "detected"
                    } else {
                        "not found"
                    };
                    println!(
                        "{:15} {:15} {:12} {}",
                        agent.cli_name(),
                        agent.display_name(),
                        status,
                        cfg.display()
                    );
                }
                return Ok(());
            }
            if print_config {
                print!("{}", render_generic_snippets(&bin, cli.allow_exec));
                return Ok(());
            }

            let mut parsed = Vec::new();
            for raw in &agents {
                for part in raw.split(',') {
                    let part = part.trim();
                    if part.is_empty() {
                        continue;
                    }
                    let kind = AgentKind::parse(part)?;
                    if !parsed.contains(&kind) {
                        parsed.push(kind);
                    }
                }
            }
            let opts = SetupOptions {
                home,
                binary_path: bin,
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
                    "No AI agents auto-detected under {}. Pass --agent <name> (run `ctxpage-mcp setup --list-agents` to see all 20 supported agents, or `--print-config` for generic snippets).",
                    opts.home.display()
                );
                return Ok(());
            }
            for r in reports {
                println!(
                    "{:15} {:16} {}",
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
                    println!("{:15} {:16} {}", "", skill_label, sp.display());
                }
                if let Some(hp) = r.hook_path {
                    let hook_label = match (remove, dry_run) {
                        (true, true) => "would rm hook",
                        (true, false) => "hook removed",
                        (false, true) => "would add hook",
                        (false, false) => "hook",
                    };
                    println!("{:15} {:16} {}", "", hook_label, hp.display());
                }
            }
            if !dry_run && !remove {
                println!("\nRestart your agent(s) to load the `ctxpage` MCP server.");
            }
            Ok(())
        }
        Commands::Doctor { verify_store } => {
            let checks = run_doctor(&home_dir(), &data_dir, &current_binary_path());
            for c in &checks {
                let status = if c.ok { "ok  " } else { "warn" };
                println!("{status}  {:14} {}", c.name, c.detail);
            }
            if verify_store {
                let mut store = PageStore::open_with_limits(&data_dir, limits)?;
                let rep = store.fsck(false)?;
                let status = if rep.is_healthy() { "ok  " } else { "warn" };
                println!(
                    "{status}  {:14} checked={} ok={} missing_payload={} sha256_mismatch={} bad_idx={} orphans={}",
                    "store_fsck",
                    rep.checked_pages,
                    rep.ok_pages,
                    rep.missing_payloads.len(),
                    rep.sha256_mismatches.len(),
                    rep.missing_or_corrupt_indices.len(),
                    rep.orphan_files.len()
                );
                if !rep.is_healthy() {
                    return Err(
                        "Store integrity check found issues (run `ctxpage-mcp fsck --repair`)"
                            .to_string(),
                    );
                }
            }
            Ok(())
        }
        Commands::Fsck { repair, json } => {
            let mut store = PageStore::open_with_limits(&data_dir, limits)?;
            let rep = store.fsck(repair)?;
            if json {
                let encoded = serde_json::to_string_pretty(&rep)
                    .map_err(|e| format!("Failed to encode fsck JSON: {e}"))?;
                println!("{encoded}");
            } else {
                println!(
                    "fsck (repair={repair}): checked={} ok={} missing_payload={} sha256_mismatch={} bad_idx={} orphans={}",
                    rep.checked_pages,
                    rep.ok_pages,
                    rep.missing_payloads.len(),
                    rep.sha256_mismatches.len(),
                    rep.missing_or_corrupt_indices.len(),
                    rep.orphan_files.len()
                );
                if repair {
                    println!(
                        "repaired: rebuilt_indices={} removed_broken_pages={} removed_orphans={}",
                        rep.repaired_indices, rep.removed_broken_pages, rep.removed_orphans
                    );
                }
            }
            if !repair && !rep.is_healthy() {
                return Err(
                    "Store integrity issues detected. Run `ctxpage-mcp fsck --repair` to fix."
                        .to_string(),
                );
            }
            Ok(())
        }
        Commands::Ingest {
            input,
            label,
            format,
            tags,
            redact,
        } => {
            let max_bytes = limits.max_ingest_bytes;
            let mut store = PageStore::open_with_limits(&data_dir, limits)?;
            let opts = IngestOptions {
                tags: &tags,
                redact,
            };
            let res = if input == "-" {
                let buf = read_stdin_bounded(max_bytes)?;
                let lbl = label.as_deref().unwrap_or("stdin");
                store.ingest_with_options(&buf, lbl, format.as_deref(), &opts)?
            } else {
                store.ingest_file_with_options(
                    &input,
                    label.as_deref(),
                    format.as_deref(),
                    &opts,
                )?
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
            println!(
                "page_id: {} (dedup={})\nraw_tokens: {} -> summary_tokens: {} ({:.2}% saved)\ndisk: {} B -> {} B{redact_note}{tags_note}\n\n{}",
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
            format,
            tag,
            mode,
            limit,
            context_lines,
            redact,
        } => {
            let mut store = PageStore::open_with_limits(&data_dir, limits)?;
            let fmt_kind = match format.as_deref() {
                Some(f) => Some(
                    FormatKind::parse_hint(f)
                        .ok_or_else(|| format!("Unknown format filter '{f}'"))?,
                ),
                None => None,
            };
            let hits = store.search_with_options(
                &query,
                &SearchOptions {
                    page_id: page_id.as_deref(),
                    mode: &mode,
                    limit,
                    context_lines,
                    format: fmt_kind,
                    tag: tag.as_deref(),
                    redact,
                },
            )?;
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
            grep,
            json_path,
            markdown,
            redact,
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
                    grep: grep.as_deref(),
                    as_markdown: markdown,
                    redact,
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
        Commands::List { format, tag } => {
            let store = PageStore::open(&data_dir)?;
            let fmt_kind = match format.as_deref() {
                Some(f) => Some(
                    FormatKind::parse_hint(f)
                        .ok_or_else(|| format!("Unknown format filter '{f}'"))?,
                ),
                None => None,
            };
            let pages = store.list_pages_filtered(fmt_kind, tag.as_deref());
            if pages.is_empty() {
                println!("No pages stored in {}.", store.root().display());
                return Ok(());
            }
            for p in pages {
                let tag_str = if p.tags.is_empty() {
                    String::new()
                } else {
                    format!("  [{}]", p.tags.join(","))
                };
                println!(
                    "{}  {:8}  {:>9} tok  {:>8} B disk  {}{tag_str}",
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
