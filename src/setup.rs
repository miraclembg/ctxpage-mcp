use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub const EMBEDDED_SKILL_MD: &str = include_str!("../skills/ctxpage-mcp/SKILL.md");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    Claude,
    Cursor,
    Windsurf,
    VsCode,
    Gemini,
    Codex,
    OpenCode,
}

impl AgentKind {
    pub fn all() -> &'static [AgentKind] {
        &[
            Self::Claude,
            Self::Cursor,
            Self::Windsurf,
            Self::VsCode,
            Self::Gemini,
            Self::Codex,
            Self::OpenCode,
        ]
    }

    pub fn parse(name: &str) -> Result<Self, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Ok(Self::Claude),
            "cursor" => Ok(Self::Cursor),
            "windsurf" | "codeium" => Ok(Self::Windsurf),
            "vscode" | "vs-code" | "copilot" => Ok(Self::VsCode),
            "gemini" | "gemini-cli" => Ok(Self::Gemini),
            "codex" => Ok(Self::Codex),
            "opencode" => Ok(Self::OpenCode),
            other => Err(format!(
                "Unknown agent '{other}'. Valid values: claude, cursor, windsurf, vscode, gemini, codex, opencode"
            )),
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Cursor => "Cursor",
            Self::Windsurf => "Windsurf",
            Self::VsCode => "VS Code",
            Self::Gemini => "Gemini CLI",
            Self::Codex => "Codex CLI",
            Self::OpenCode => "OpenCode",
        }
    }

    pub fn config_path(&self, home: &Path) -> PathBuf {
        match self {
            Self::Claude => home.join(".claude.json"),
            Self::Cursor => home.join(".cursor").join("mcp.json"),
            Self::Windsurf => home
                .join(".codeium")
                .join("windsurf")
                .join("mcp_config.json"),
            Self::VsCode => home.join(".vscode").join("mcp.json"),
            Self::Gemini => home.join(".gemini").join("settings.json"),
            Self::Codex => home.join(".codex").join("config.toml"),
            Self::OpenCode => home.join(".config").join("opencode").join("opencode.json"),
        }
    }

    pub fn skill_path(&self, home: &Path) -> Option<PathBuf> {
        match self {
            Self::Claude => Some(
                home.join(".claude")
                    .join("skills")
                    .join("ctxpage-mcp")
                    .join("SKILL.md"),
            ),
            Self::Codex => Some(
                home.join(".codex")
                    .join("skills")
                    .join("ctxpage-mcp")
                    .join("SKILL.md"),
            ),
            Self::OpenCode => Some(
                home.join(".config")
                    .join("opencode")
                    .join("skills")
                    .join("ctxpage-mcp")
                    .join("SKILL.md"),
            ),
            Self::Cursor | Self::Windsurf | Self::VsCode | Self::Gemini => None,
        }
    }

    pub fn is_detected(&self, home: &Path) -> bool {
        let cfg = self.config_path(home);
        if cfg.exists() {
            return true;
        }
        match self {
            Self::Claude => home.join(".claude").exists(),
            Self::Cursor => home.join(".cursor").exists(),
            Self::Windsurf => home.join(".codeium").join("windsurf").exists(),
            Self::VsCode => home.join(".vscode").exists(),
            Self::Gemini => home.join(".gemini").exists(),
            Self::Codex => home.join(".codex").exists(),
            Self::OpenCode => home.join(".config").join("opencode").exists(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SetupOptions {
    pub home: PathBuf,
    pub binary_path: String,
    pub agents: Vec<AgentKind>,
    pub allow_exec: bool,
    pub with_hooks: bool,
    pub dry_run: bool,
    pub remove: bool,
    pub no_backup: bool,
}

#[derive(Debug, Clone)]
pub struct SetupActionReport {
    pub agent: AgentKind,
    pub config_path: PathBuf,
    pub skill_path: Option<PathBuf>,
    pub hook_path: Option<PathBuf>,
    pub action: String,
}

#[derive(Debug, Clone, Copy)]
enum JsonMcpSchema {
    Standard,
    OpenCode,
    VsCode,
}

pub fn run_setup(opts: &SetupOptions) -> Result<Vec<SetupActionReport>, String> {
    let targets: Vec<AgentKind> = if opts.agents.is_empty() {
        AgentKind::all()
            .iter()
            .copied()
            .filter(|a| a.is_detected(&opts.home))
            .collect()
    } else {
        opts.agents.clone()
    };

    if targets.is_empty() {
        return Ok(Vec::new());
    }

    let mut reports = Vec::new();
    for agent in targets {
        let cfg_path = agent.config_path(&opts.home);
        let skill_path = agent.skill_path(&opts.home);
        let mut hook_path = None;

        let action_label = |opts: &SetupOptions| -> String {
            if opts.remove {
                if opts.dry_run {
                    "would remove"
                } else {
                    "removed"
                }
            } else if opts.dry_run {
                "would configure"
            } else {
                "configured"
            }
            .to_string()
        };

        let action = match agent {
            AgentKind::Codex => {
                setup_codex_toml(&cfg_path, opts)?;
                action_label(opts)
            }
            AgentKind::OpenCode => {
                setup_json_mcp(&cfg_path, "mcp", JsonMcpSchema::OpenCode, opts)?;
                action_label(opts)
            }
            AgentKind::VsCode => {
                setup_json_mcp(&cfg_path, "servers", JsonMcpSchema::VsCode, opts)?;
                action_label(opts)
            }
            AgentKind::Claude | AgentKind::Cursor | AgentKind::Windsurf | AgentKind::Gemini => {
                setup_json_mcp(&cfg_path, "mcpServers", JsonMcpSchema::Standard, opts)?;
                if agent == AgentKind::Claude && (opts.with_hooks || opts.remove) {
                    let hp = opts.home.join(".claude").join("settings.json");
                    if setup_claude_hook(&hp, opts)? {
                        hook_path = Some(hp);
                    }
                }
                action_label(opts)
            }
        };

        if let Some(ref sp) = skill_path
            && !opts.dry_run
        {
            if opts.remove {
                if sp.exists() {
                    let _ = fs::remove_file(sp);
                }
            } else {
                if let Some(parent) = sp.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        format!("Failed to create skill dir {}: {e}", parent.display())
                    })?;
                }
                fs::write(sp, EMBEDDED_SKILL_MD)
                    .map_err(|e| format!("Failed to write skill {}: {e}", sp.display()))?;
            }
        }

        reports.push(SetupActionReport {
            agent,
            config_path: cfg_path,
            skill_path,
            hook_path,
            action,
        });
    }

    Ok(reports)
}

fn setup_claude_hook(path: &Path, opts: &SetupOptions) -> Result<bool, String> {
    if opts.remove && !path.exists() {
        return Ok(false);
    }

    let mut root: Value = if path.exists() {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        if text.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&text)
                .map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))?
        }
    } else {
        json!({})
    };

    let obj = root
        .as_object_mut()
        .ok_or_else(|| format!("Root of {} must be a JSON object", path.display()))?;

    let is_ctxpage_hook = |entry: &Value| -> bool {
        entry
            .get("hooks")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter().any(|h| {
                    h.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|cmd| cmd.contains("ctxpage-mcp") && cmd.contains(" hook"))
                })
            })
    };

    if opts.remove {
        let Some(hooks_obj) = obj.get_mut("hooks").and_then(Value::as_object_mut) else {
            return Ok(false);
        };
        let mut changed = false;
        for event_key in ["PostToolUse", "SessionStart"] {
            if let Some(arr) = hooks_obj.get_mut(event_key).and_then(Value::as_array_mut) {
                let before = arr.len();
                arr.retain(|entry| !is_ctxpage_hook(entry));
                if arr.len() != before {
                    changed = true;
                }
            }
        }
        if !changed {
            return Ok(false);
        }
    } else {
        let hooks_obj = obj
            .entry("hooks".to_string())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(|| format!("'hooks' in {} is not a JSON object", path.display()))?;

        let cmd = if opts.binary_path.contains(' ') {
            format!("\"{}\" hook", opts.binary_path)
        } else {
            format!("{} hook", opts.binary_path)
        };

        for (event_key, matcher) in [("PostToolUse", "Bash"), ("SessionStart", "compact")] {
            let arr = hooks_obj
                .entry(event_key.to_string())
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(|| {
                    format!(
                        "'hooks.{event_key}' in {} is not a JSON array",
                        path.display()
                    )
                })?;
            let new_entry = json!({
                "matcher": matcher,
                "hooks": [{
                    "type": "command",
                    "command": cmd
                }]
            });
            arr.retain(|entry| !is_ctxpage_hook(entry));
            arr.push(new_entry);
        }
    }

    if opts.dry_run {
        return Ok(true);
    }

    backup_if_needed(path, opts.no_backup)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create dir {}: {e}", parent.display()))?;
    }
    let formatted =
        serde_json::to_string_pretty(&root).map_err(|e| format!("Serialize error: {e}"))?;
    fs::write(path, format!("{formatted}\n"))
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    Ok(true)
}

fn setup_json_mcp(
    path: &Path,
    root_key: &str,
    schema: JsonMcpSchema,
    opts: &SetupOptions,
) -> Result<(), String> {
    let mut root: Value = if path.exists() {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        if text.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&text)
                .map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))?
        }
    } else {
        json!({})
    };

    let obj = root
        .as_object_mut()
        .ok_or_else(|| format!("Root of {} must be a JSON object", path.display()))?;

    if opts.remove {
        if let Some(servers) = obj.get_mut(root_key).and_then(Value::as_object_mut) {
            servers.remove("ctxpage");
        }
    } else {
        let servers = obj
            .entry(root_key.to_string())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(|| format!("'{root_key}' in {} is not a JSON object", path.display()))?;

        let entry = match schema {
            JsonMcpSchema::OpenCode => {
                let mut cmd = vec![opts.binary_path.clone()];
                if opts.allow_exec {
                    cmd.push("--allow-exec".to_string());
                }
                json!({
                    "type": "local",
                    "command": cmd,
                    "enabled": true
                })
            }
            JsonMcpSchema::VsCode => {
                let args: Vec<&str> = if opts.allow_exec {
                    vec!["--allow-exec"]
                } else {
                    vec![]
                };
                json!({
                    "type": "stdio",
                    "command": opts.binary_path,
                    "args": args
                })
            }
            JsonMcpSchema::Standard => {
                let args: Vec<&str> = if opts.allow_exec {
                    vec!["--allow-exec"]
                } else {
                    vec![]
                };
                json!({
                    "command": opts.binary_path,
                    "args": args
                })
            }
        };

        servers.insert("ctxpage".to_string(), entry);
    }

    if opts.dry_run {
        return Ok(());
    }

    backup_if_needed(path, opts.no_backup)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create dir {}: {e}", parent.display()))?;
    }
    let formatted =
        serde_json::to_string_pretty(&root).map_err(|e| format!("Serialize error: {e}"))?;
    fs::write(path, format!("{formatted}\n"))
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

fn setup_codex_toml(path: &Path, opts: &SetupOptions) -> Result<(), String> {
    let start_marker = "# >>> ctxpage-mcp";
    let end_marker = "# <<< ctxpage-mcp";

    let existing = if path.exists() {
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?
    } else {
        String::new()
    };

    let cleaned = strip_marked_block(&existing, start_marker, end_marker);
    let updated = if opts.remove {
        cleaned
    } else {
        let args_toml = if opts.allow_exec {
            "[\"--allow-exec\"]"
        } else {
            "[]"
        };
        let block = format!(
            "{start_marker}\n[mcp_servers.ctxpage]\ncommand = \"{}\"\nargs = {args_toml}\n{end_marker}\n",
            opts.binary_path.replace('\\', "\\\\").replace('"', "\\\"")
        );
        if cleaned.is_empty() {
            block
        } else if cleaned.ends_with('\n') {
            format!("{cleaned}\n{block}")
        } else {
            format!("{cleaned}\n\n{block}")
        }
    };

    if opts.dry_run {
        return Ok(());
    }

    backup_if_needed(path, opts.no_backup)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create dir {}: {e}", parent.display()))?;
    }
    fs::write(path, updated).map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

fn strip_marked_block(text: &str, start_marker: &str, end_marker: &str) -> String {
    let mut out = Vec::new();
    let mut skipping = false;
    for line in text.lines() {
        if line.trim() == start_marker {
            skipping = true;
            continue;
        }
        if skipping {
            if line.trim() == end_marker {
                skipping = false;
            }
            continue;
        }
        out.push(line);
    }
    let joined = out.join("\n").trim_end().to_string();
    if joined.is_empty() {
        joined
    } else {
        format!("{joined}\n")
    }
}

fn backup_if_needed(path: &Path, no_backup: bool) -> Result<(), String> {
    if no_backup || !path.exists() {
        return Ok(());
    }
    let mut bak_name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    bak_name.push(".ctxpage.bak");
    let bak_path = path.with_file_name(bak_name);
    if bak_path.exists() {
        return Ok(());
    }
    fs::copy(path, &bak_path)
        .map_err(|e| format!("Failed to write backup {}: {e}", bak_path.display()))?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

pub fn run_doctor(home: &Path, data_dir: &Path, binary_path: &str) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();

    checks.push(DoctorCheck {
        name: "binary".to_string(),
        ok: true,
        detail: format!("ctxpage-mcp {} ({binary_path})", env!("CARGO_PKG_VERSION")),
    });

    match crate::store::PageStore::open(data_dir) {
        Ok(store) => {
            let t = store.telemetry();
            checks.push(DoctorCheck {
                name: "store".to_string(),
                ok: true,
                detail: format!(
                    "{} (active_pages={}, total_saved_tokens={}, {:.1}x disk ratio)",
                    store.root().display(),
                    t.active_pages,
                    t.tokens_saved,
                    t.disk_compression_ratio
                ),
            });
        }
        Err(err) => {
            checks.push(DoctorCheck {
                name: "store".to_string(),
                ok: false,
                detail: err,
            });
        }
    }

    for &agent in AgentKind::all() {
        let cfg = agent.config_path(home);
        let registered = is_agent_registered(agent, &cfg);
        let detail = if registered {
            format!("registered in {}", cfg.display())
        } else if agent.is_detected(home) {
            format!(
                "detected, not configured (run: ctxpage-mcp setup --agent {})",
                match agent {
                    AgentKind::Claude => "claude",
                    AgentKind::Cursor => "cursor",
                    AgentKind::Windsurf => "windsurf",
                    AgentKind::VsCode => "vscode",
                    AgentKind::Gemini => "gemini",
                    AgentKind::Codex => "codex",
                    AgentKind::OpenCode => "opencode",
                }
            )
        } else {
            "not installed (optional)".to_string()
        };
        checks.push(DoctorCheck {
            name: agent.display_name().to_string(),
            ok: registered || !agent.is_detected(home),
            detail,
        });
    }

    checks
}

fn is_agent_registered(agent: AgentKind, path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    match agent {
        AgentKind::Codex => text.contains("[mcp_servers.ctxpage]"),
        AgentKind::OpenCode => serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("mcp").and_then(|m| m.get("ctxpage")).cloned())
            .is_some(),
        AgentKind::VsCode => serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("servers").and_then(|m| m.get("ctxpage")).cloned())
            .is_some(),
        AgentKind::Claude | AgentKind::Cursor | AgentKind::Windsurf | AgentKind::Gemini => {
            serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("mcpServers").and_then(|m| m.get("ctxpage")).cloned())
                .is_some()
        }
    }
}
