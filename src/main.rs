#![forbid(unsafe_code)]

use clap::{Parser, Subcommand};
use ctxpage_mcp::bench::run_1m_benchmark;
use ctxpage_mcp::http::{HttpMcpConfig, serve_http};
use ctxpage_mcp::mcp::McpServer;
use ctxpage_mcp::setup::{AgentKind, SetupOptions, run_doctor, run_setup};
use ctxpage_mcp::store::PageStore;
use std::io::Read;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "ctxpage-mcp",
    version,
    about = "Single-binary Rust 1M-context virtual memory MCP server & CLI (lossless format-aware paging)."
)]
struct Cli {
    /// Directory for compressed page store & BM25 index (default: $CTXPAGE_DIR or ~/.ctxpage)
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    /// Enable the `page_exec` shell tool in MCP mode (disabled by default for strict read-only safety)
    #[arg(long, global = true, default_value_t = false)]
    allow_exec: bool,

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
    /// Ingest a file (or stdin if '-' / omitted) into the lossless page store
    Ingest {
        /// File path to ingest, or '-' for stdin
        #[arg(default_value = "-")]
        input: String,
        #[arg(short, long)]
        label: Option<String>,
        #[arg(short, long)]
        format: Option<String>,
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
    /// Read an exact line slice, clean Markdown (for HTML), or JSON path from a stored page
    Read {
        page_id: String,
        #[arg(long)]
        start_line: Option<usize>,
        #[arg(long)]
        end_line: Option<usize>,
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
    /// Run the built-in reproducible 1M+ token benchmark suite
    Bench,
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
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

fn run() -> Result<(), String> {
    let cli = Cli::parse();
    let data_dir = cli.data_dir.unwrap_or_else(default_data_dir);

    match cli.command.unwrap_or(Commands::Serve {
        http: None,
        auth_token: None,
    }) {
        Commands::Serve { http, auth_token } => {
            let store = PageStore::open(&data_dir)?;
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
                    println!(
                        "{:12} {:16} {}",
                        "",
                        if remove { "skill removed" } else { "skill" },
                        sp.display()
                    );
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
            let mut store = PageStore::open(&data_dir)?;
            let res = if input == "-" {
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .map_err(|e| format!("Failed to read stdin: {e}"))?;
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
        Commands::Search {
            query,
            page_id,
            mode,
            limit,
            context_lines,
        } => {
            let mut store = PageStore::open(&data_dir)?;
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
            json_path,
            markdown,
            max_tokens,
        } => {
            let mut store = PageStore::open(&data_dir)?;
            let slice = store.read_slice(
                &page_id,
                start_line,
                end_line,
                json_path.as_deref(),
                markdown,
                max_tokens,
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
        Commands::Bench => {
            let bench_dir =
                std::env::temp_dir().join(format!("ctxpage-bench-{}", std::process::id()));
            let rows = run_1m_benchmark(&bench_dir)?;
            let _ = std::fs::remove_dir_all(&bench_dir);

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
