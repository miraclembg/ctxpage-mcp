use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub const EMBEDDED_SKILL_MD: &str = include_str!("../skills/ctxpage-mcp/SKILL.md");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    Claude,
    ClaudeDesktop,
    Antigravity,
    Hermes,
    OpenClaw,
    Cursor,
    Windsurf,
    VsCode,
    Gemini,
    Codex,
    OpenCode,
    Zed,
    Goose,
    Kiro,
    AmazonQ,
    Amp,
    Factory,
    Qwen,
    Cline,
    Roo,
}

impl AgentKind {
    pub fn all() -> &'static [AgentKind] {
        &[
            Self::Claude,
            Self::ClaudeDesktop,
            Self::Antigravity,
            Self::Hermes,
            Self::OpenClaw,
            Self::Cursor,
            Self::Windsurf,
            Self::VsCode,
            Self::Gemini,
            Self::Codex,
            Self::OpenCode,
            Self::Zed,
            Self::Goose,
            Self::Kiro,
            Self::AmazonQ,
            Self::Amp,
            Self::Factory,
            Self::Qwen,
            Self::Cline,
            Self::Roo,
        ]
    }

    pub fn cli_name(&self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::ClaudeDesktop => "claude-desktop",
            Self::Antigravity => "antigravity",
            Self::Hermes => "hermes",
            Self::OpenClaw => "openclaw",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
            Self::VsCode => "vscode",
            Self::Gemini => "gemini",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Zed => "zed",
            Self::Goose => "goose",
            Self::Kiro => "kiro",
            Self::AmazonQ => "amazonq",
            Self::Amp => "amp",
            Self::Factory => "factory",
            Self::Qwen => "qwen",
            Self::Cline => "cline",
            Self::Roo => "roo",
        }
    }

    pub fn parse(name: &str) -> Result<Self, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Ok(Self::Claude),
            "claude-desktop" | "claude_desktop" => Ok(Self::ClaudeDesktop),
            "antigravity" | "agy" | "google-antigravity" => Ok(Self::Antigravity),
            "hermes" | "hermes-agent" | "nous-hermes" => Ok(Self::Hermes),
            "openclaw" | "claw" => Ok(Self::OpenClaw),
            "cursor" => Ok(Self::Cursor),
            "windsurf" | "codeium" => Ok(Self::Windsurf),
            "vscode" | "vs-code" | "copilot" => Ok(Self::VsCode),
            "gemini" | "gemini-cli" => Ok(Self::Gemini),
            "codex" => Ok(Self::Codex),
            "opencode" => Ok(Self::OpenCode),
            "zed" => Ok(Self::Zed),
            "goose" | "block-goose" => Ok(Self::Goose),
            "kiro" => Ok(Self::Kiro),
            "amazonq" | "amazon-q" | "q-developer" => Ok(Self::AmazonQ),
            "amp" | "sourcegraph-amp" => Ok(Self::Amp),
            "factory" | "droid" | "factory-droid" => Ok(Self::Factory),
            "qwen" | "qwen-code" | "qwen-cli" => Ok(Self::Qwen),
            "cline" => Ok(Self::Cline),
            "roo" | "roo-code" | "roocode" => Ok(Self::Roo),
            other => {
                let valid: Vec<&str> = Self::all().iter().map(Self::cli_name).collect();
                Err(format!(
                    "Unknown agent '{other}'. Valid values: {}",
                    valid.join(", ")
                ))
            }
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Antigravity => "Antigravity",
            Self::Hermes => "Hermes Agent",
            Self::OpenClaw => "OpenClaw",
            Self::Cursor => "Cursor",
            Self::Windsurf => "Windsurf",
            Self::VsCode => "VS Code",
            Self::Gemini => "Gemini CLI",
            Self::Codex => "Codex CLI",
            Self::OpenCode => "OpenCode",
            Self::Zed => "Zed",
            Self::Goose => "Goose",
            Self::Kiro => "Kiro",
            Self::AmazonQ => "Amazon Q",
            Self::Amp => "Amp",
            Self::Factory => "Factory Droid",
            Self::Qwen => "Qwen Code",
            Self::Cline => "Cline",
            Self::Roo => "Roo Code",
        }
    }

    pub fn config_path(&self, home: &Path) -> PathBuf {
        match self {
            Self::Claude => home.join(".claude.json"),
            Self::ClaudeDesktop => {
                app_config_dir(home, "Claude").join("claude_desktop_config.json")
            }
            Self::Antigravity => home.join(".gemini").join("config").join("mcp_config.json"),
            Self::Hermes => home.join(".hermes").join("config.yaml"),
            Self::OpenClaw => home.join(".openclaw").join("openclaw.json"),
            Self::Cursor => home.join(".cursor").join("mcp.json"),
            Self::Windsurf => home
                .join(".codeium")
                .join("windsurf")
                .join("mcp_config.json"),
            Self::VsCode => home.join(".vscode").join("mcp.json"),
            Self::Gemini => home.join(".gemini").join("settings.json"),
            Self::Codex => home.join(".codex").join("config.toml"),
            Self::OpenCode => home.join(".config").join("opencode").join("opencode.json"),
            Self::Zed => home.join(".config").join("zed").join("settings.json"),
            Self::Goose => {
                if cfg!(target_os = "windows") {
                    home.join("AppData")
                        .join("Roaming")
                        .join("Block")
                        .join("goose")
                        .join("config")
                        .join("config.yaml")
                } else {
                    home.join(".config").join("goose").join("config.yaml")
                }
            }
            Self::Kiro => home.join(".kiro").join("settings").join("mcp.json"),
            Self::AmazonQ => home.join(".aws").join("amazonq").join("mcp.json"),
            Self::Amp => home.join(".config").join("amp").join("settings.json"),
            Self::Factory => home.join(".factory").join("mcp.json"),
            Self::Qwen => home.join(".qwen").join("settings.json"),
            Self::Cline => {
                let vscode_ext = vscode_global_storage_dir(home)
                    .join("saoudrizwan.claude-dev")
                    .join("settings")
                    .join("cline_mcp_settings.json");
                let standalone = home
                    .join(".cline")
                    .join("data")
                    .join("settings")
                    .join("cline_mcp_settings.json");
                if vscode_ext.exists()
                    || vscode_ext
                        .parent()
                        .and_then(Path::parent)
                        .is_some_and(Path::exists)
                {
                    vscode_ext
                } else if standalone.exists() || home.join(".cline").exists() {
                    standalone
                } else {
                    vscode_ext
                }
            }
            Self::Roo => vscode_global_storage_dir(home)
                .join("rooveterinaryinc.roo-cline")
                .join("settings")
                .join("mcp_settings.json"),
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
            Self::Antigravity => Some(
                home.join(".gemini")
                    .join("config")
                    .join("skills")
                    .join("ctxpage-mcp")
                    .join("SKILL.md"),
            ),
            Self::Hermes => Some(
                home.join(".hermes")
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
            Self::ClaudeDesktop
            | Self::OpenClaw
            | Self::Cursor
            | Self::Windsurf
            | Self::VsCode
            | Self::Gemini
            | Self::Zed
            | Self::Goose
            | Self::Kiro
            | Self::AmazonQ
            | Self::Amp
            | Self::Factory
            | Self::Qwen
            | Self::Cline
            | Self::Roo => None,
        }
    }

    pub fn is_detected(&self, home: &Path) -> bool {
        let cfg = self.config_path(home);
        if cfg.exists() {
            return true;
        }
        match self {
            Self::Claude => home.join(".claude").exists(),
            Self::ClaudeDesktop => app_config_dir(home, "Claude").exists(),
            Self::Antigravity => {
                home.join(".gemini").join("config").exists()
                    || home.join(".gemini").join("jetski").exists()
                    || home.join(".gemini").join("antigravity-cli").exists()
            }
            Self::Hermes => home.join(".hermes").exists(),
            Self::OpenClaw => home.join(".openclaw").exists(),
            Self::Cursor => home.join(".cursor").exists(),
            Self::Windsurf => home.join(".codeium").join("windsurf").exists(),
            Self::VsCode => home.join(".vscode").exists(),
            Self::Gemini => {
                home.join(".gemini").join("settings.json").exists()
                    || home.join(".gemini").join("extensions").exists()
                    || home.join(".gemini").join("oauth_creds.json").exists()
                    || (home.join(".gemini").exists() && !Self::Antigravity.is_detected(home))
            }
            Self::Codex => home.join(".codex").exists(),
            Self::OpenCode => home.join(".config").join("opencode").exists(),
            Self::Zed => home.join(".config").join("zed").exists(),
            Self::Goose => cfg.parent().is_some_and(Path::exists),
            Self::Kiro => home.join(".kiro").exists(),
            Self::AmazonQ => home.join(".aws").join("amazonq").exists(),
            Self::Amp => home.join(".config").join("amp").exists(),
            Self::Factory => home.join(".factory").exists(),
            Self::Qwen => home.join(".qwen").exists(),
            Self::Cline => {
                home.join(".cline").exists()
                    || vscode_global_storage_dir(home)
                        .join("saoudrizwan.claude-dev")
                        .exists()
            }
            Self::Roo => vscode_global_storage_dir(home)
                .join("rooveterinaryinc.roo-cline")
                .exists(),
        }
    }
}

fn app_config_dir(home: &Path, app: &str) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support").join(app)
    } else if cfg!(target_os = "windows") {
        home.join("AppData").join("Roaming").join(app)
    } else {
        home.join(".config").join(app)
    }
}

fn vscode_global_storage_dir(home: &Path) -> PathBuf {
    app_config_dir(home, "Code")
        .join("User")
        .join("globalStorage")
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
    Zed,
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
            AgentKind::Hermes => {
                let args_yaml = if opts.allow_exec {
                    "[\"--allow-exec\"]"
                } else {
                    "[]"
                };
                let bin_q = serde_json::to_string(&opts.binary_path)
                    .map_err(|e| format!("Failed to encode binary path: {e}"))?;
                let fields = vec![format!("command: {bin_q}"), format!("args: {args_yaml}")];
                setup_yaml_map_entry(&cfg_path, "mcp_servers", "ctxpage", &fields, opts)?;
                action_label(opts)
            }
            AgentKind::Goose => {
                let args_yaml = if opts.allow_exec {
                    "[\"--allow-exec\"]"
                } else {
                    "[]"
                };
                let bin_q = serde_json::to_string(&opts.binary_path)
                    .map_err(|e| format!("Failed to encode binary path: {e}"))?;
                let fields = vec![
                    "name: \"ctxpage\"".to_string(),
                    "type: \"stdio\"".to_string(),
                    format!("cmd: {bin_q}"),
                    format!("args: {args_yaml}"),
                    "enabled: true".to_string(),
                ];
                setup_yaml_map_entry(&cfg_path, "extensions", "ctxpage", &fields, opts)?;
                action_label(opts)
            }
            AgentKind::OpenCode => {
                setup_json_mcp(&cfg_path, &["mcp"], JsonMcpSchema::OpenCode, opts)?;
                action_label(opts)
            }
            AgentKind::OpenClaw => {
                setup_json_mcp(
                    &cfg_path,
                    &["mcp", "servers"],
                    JsonMcpSchema::Standard,
                    opts,
                )?;
                action_label(opts)
            }
            AgentKind::VsCode => {
                setup_json_mcp(&cfg_path, &["servers"], JsonMcpSchema::VsCode, opts)?;
                action_label(opts)
            }
            AgentKind::Zed => {
                setup_json_mcp(&cfg_path, &["context_servers"], JsonMcpSchema::Zed, opts)?;
                action_label(opts)
            }
            AgentKind::Amp => {
                setup_json_mcp(
                    &cfg_path,
                    &["amp.mcpServers"],
                    JsonMcpSchema::Standard,
                    opts,
                )?;
                action_label(opts)
            }
            AgentKind::Claude
            | AgentKind::ClaudeDesktop
            | AgentKind::Antigravity
            | AgentKind::Cursor
            | AgentKind::Windsurf
            | AgentKind::Gemini
            | AgentKind::Kiro
            | AgentKind::AmazonQ
            | AgentKind::Factory
            | AgentKind::Qwen
            | AgentKind::Cline
            | AgentKind::Roo => {
                setup_json_mcp(&cfg_path, &["mcpServers"], JsonMcpSchema::Standard, opts)?;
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

pub fn render_generic_snippets(binary_path: &str, allow_exec: bool) -> String {
    let args_json = if allow_exec {
        json!(["--allow-exec"])
    } else {
        json!([])
    };
    let bin_quoted =
        serde_json::to_string(binary_path).unwrap_or_else(|_| format!("\"{binary_path}\""));
    let args_inline = if allow_exec {
        "[\"--allow-exec\"]"
    } else {
        "[]"
    };

    let std_json = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "ctxpage": {
                "command": binary_path,
                "args": args_json
            }
        }
    }))
    .unwrap_or_default();

    format!(
        "# Generic JSON (Claude, Cursor, Antigravity, Windsurf, Gemini CLI, Kiro, Amazon Q, Factory, Qwen, Cline, Roo)\n{std_json}\n\n# Generic YAML (Hermes Agent: ~/.hermes/config.yaml)\nmcp_servers:\n  ctxpage:\n    command: {bin_quoted}\n    args: {args_inline}\n\n# Generic TOML (Codex CLI: ~/.codex/config.toml)\n[mcp_servers.ctxpage]\ncommand = {bin_quoted}\nargs = {args_inline}\n\n# Streamable HTTP (any remote/local HTTP MCP host)\n# Start: {binary_path} serve --http 127.0.0.1:8787 --auth-token \"$CTXPAGE_TOKEN\"\n# Endpoint: http://127.0.0.1:8787/mcp (Header: Authorization: Bearer <TOKEN>)\n"
    )
}

fn setup_claude_hook(path: &Path, opts: &SetupOptions) -> Result<bool, String> {
    if opts.remove && !path.exists() {
        return Ok(false);
    }

    let mut root: Value = if path.exists() {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        parse_json_or_jsonc(&text, path)?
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
    key_path: &[&str],
    schema: JsonMcpSchema,
    opts: &SetupOptions,
) -> Result<(), String> {
    if opts.remove && !path.exists() {
        return Ok(());
    }

    let mut root: Value = if path.exists() {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        parse_json_or_jsonc(&text, path)?
    } else {
        json!({})
    };

    if !root.is_object() {
        return Err(format!("Root of {} must be a JSON object", path.display()));
    }

    if opts.remove {
        if let Some(servers) = get_nested_object_mut(&mut root, key_path) {
            servers.remove("ctxpage");
        }
    } else {
        let servers = ensure_nested_object_mut(&mut root, key_path, path)?;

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
            JsonMcpSchema::Zed => {
                let args: Vec<&str> = if opts.allow_exec {
                    vec!["--allow-exec"]
                } else {
                    vec![]
                };
                json!({
                    "command": opts.binary_path,
                    "args": args,
                    "env": {}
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

fn get_nested_object<'a>(root: &'a Value, key_path: &[&str]) -> Option<&'a Map<String, Value>> {
    let mut cur = root;
    for &key in key_path {
        cur = cur.get(key)?;
    }
    cur.as_object()
}

fn get_nested_object_mut<'a>(
    root: &'a mut Value,
    key_path: &[&str],
) -> Option<&'a mut Map<String, Value>> {
    let mut cur = root;
    for &key in key_path {
        cur = cur.get_mut(key)?;
    }
    cur.as_object_mut()
}

fn ensure_nested_object_mut<'a>(
    root: &'a mut Value,
    key_path: &[&str],
    path: &Path,
) -> Result<&'a mut Map<String, Value>, String> {
    let mut cur = root;
    for &key in key_path {
        let obj = cur
            .as_object_mut()
            .ok_or_else(|| format!("Expected JSON object before '{key}' in {}", path.display()))?;
        cur = obj
            .entry(key.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    cur.as_object_mut().ok_or_else(|| {
        format!(
            "'{}' in {} is not a JSON object",
            key_path.join("."),
            path.display()
        )
    })
}

fn parse_json_or_jsonc(text: &str, path: &Path) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    if let Ok(val) = serde_json::from_str::<Value>(text) {
        return Ok(val);
    }
    let stripped = strip_jsonc(text);
    serde_json::from_str::<Value>(&stripped)
        .map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))
}

/// Strip `//` and `/* ... */` comments and trailing commas outside string literals so JSONC
/// configs (Zed, OpenCode, OpenClaw, Amp) can be parsed without adding external dependencies.
fn strip_jsonc(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut no_comments = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if let Some(ch) = input[i..].chars().next() {
                no_comments.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_string = false;
                }
                i += ch.len_utf8();
            } else {
                break;
            }
            continue;
        }
        if b == b'"' {
            in_string = true;
            no_comments.push('"');
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    no_comments.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // Preserve multi-byte UTF-8 safely by advancing a full char.
        if let Some(ch) = input[i..].chars().next() {
            no_comments.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    // Remove trailing commas before `}` or `]` outside strings.
    let chars: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(no_comments.len());
    let mut idx = 0;
    in_string = false;
    escaped = false;
    while idx < chars.len() {
        let ch = chars[idx];
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            idx += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            idx += 1;
            continue;
        }
        if ch == ',' {
            let mut look = idx + 1;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if look < chars.len() && (chars[look] == '}' || chars[look] == ']') {
                idx += 1;
                continue;
            }
        }
        out.push(ch);
        idx += 1;
    }
    out
}

fn setup_yaml_map_entry(
    path: &Path,
    section_key: &str,
    entry_name: &str,
    entry_fields: &[String],
    opts: &SetupOptions,
) -> Result<(), String> {
    if opts.remove && !path.exists() {
        return Ok(());
    }

    let start_marker = "# >>> ctxpage-mcp";
    let end_marker = "# <<< ctxpage-mcp";

    let existing = if path.exists() {
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?
    } else {
        String::new()
    };

    let lines: Vec<String> = existing.lines().map(ToString::to_string).collect();
    let section_idx = find_yaml_top_level_section(&lines, section_key);

    let updated = match section_idx {
        Some(hdr_idx) => {
            // Find end of this top-level section (first non-blank, non-comment line at col 0).
            let mut sec_end = lines.len();
            for (idx, line) in lines.iter().enumerate().skip(hdr_idx + 1) {
                let trimmed = line.trim();
                if !trimmed.is_empty() && !trimmed.starts_with('#') && leading_spaces(line) == 0 {
                    sec_end = idx;
                    break;
                }
            }

            // Detect child indent used in this section (default 2).
            let mut child_indent = 2usize;
            for line in &lines[hdr_idx + 1..sec_end] {
                let trimmed = line.trim();
                if !trimmed.is_empty() && !trimmed.starts_with('#') {
                    let sp = leading_spaces(line);
                    if sp > 0 {
                        child_indent = sp;
                        break;
                    }
                }
            }

            // Strip any existing marked ctxpage-mcp block or unmanaged `<entry_name>:` block
            // within this section while preserving all other keys and comments.
            let mut body: Vec<String> = Vec::new();
            let mut i = hdr_idx + 1;
            let mut in_marked = false;
            let entry_prefix = format!("{entry_name}:");
            while i < sec_end {
                let line = &lines[i];
                let trimmed = line.trim();
                if trimmed == start_marker {
                    in_marked = true;
                    i += 1;
                    continue;
                }
                if in_marked {
                    if trimmed == end_marker {
                        in_marked = false;
                    }
                    i += 1;
                    continue;
                }
                let sp = leading_spaces(line);
                if sp == child_indent
                    && (trimmed == entry_prefix
                        || trimmed.starts_with(&format!("{entry_name}: "))
                        || trimmed.starts_with(&format!("\"{entry_name}\":"))
                        || trimmed.starts_with(&format!("'{entry_name}':")))
                {
                    i += 1;
                    while i < sec_end {
                        let next_trimmed = lines[i].trim();
                        if !next_trimmed.is_empty() && leading_spaces(&lines[i]) <= child_indent {
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                body.push(line.clone());
                i += 1;
            }

            let had_trailing_blank = body.last().is_some_and(|l| l.trim().is_empty());
            while body.last().is_some_and(|l| l.trim().is_empty()) {
                body.pop();
            }

            let mut out: Vec<String> = Vec::with_capacity(lines.len() + 10);
            out.extend_from_slice(&lines[..hdr_idx]);

            let has_remaining_children = body
                .iter()
                .any(|l| !l.trim().is_empty() && !l.trim().starts_with('#'));

            if opts.remove {
                if has_remaining_children {
                    out.push(format!("{section_key}:"));
                    out.extend(body);
                } else {
                    out.push(format!("{section_key}: {{}}"));
                }
            } else {
                out.push(format!("{section_key}:"));
                out.extend(body);
                let pad = " ".repeat(child_indent);
                let field_pad = " ".repeat(child_indent + 2);
                out.push(format!("{pad}{start_marker}"));
                out.push(format!("{pad}{entry_name}:"));
                for f in entry_fields {
                    out.push(format!("{field_pad}{f}"));
                }
                out.push(format!("{pad}{end_marker}"));
            }

            if sec_end < lines.len() {
                if had_trailing_blank {
                    out.push(String::new());
                }
                out.extend_from_slice(&lines[sec_end..]);
            }

            let joined = out.join("\n");
            if joined.is_empty() {
                joined
            } else {
                format!("{}\n", joined.trim_end_matches('\n'))
            }
        }
        None => {
            if opts.remove {
                existing
            } else {
                let mut block = String::new();
                block.push_str(&format!("{section_key}:\n"));
                block.push_str(&format!("  {start_marker}\n"));
                block.push_str(&format!("  {entry_name}:\n"));
                for f in entry_fields {
                    block.push_str(&format!("    {f}\n"));
                }
                block.push_str(&format!("  {end_marker}\n"));

                let trimmed = existing.trim_end();
                if trimmed.is_empty() {
                    block
                } else {
                    format!("{trimmed}\n\n{block}")
                }
            }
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

fn find_yaml_top_level_section(lines: &[String], section_key: &str) -> Option<usize> {
    let prefix = format!("{section_key}:");
    for (idx, line) in lines.iter().enumerate() {
        if leading_spaces(line) != 0 {
            continue;
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            let rest = rest.trim();
            if rest.is_empty()
                || rest.starts_with('#')
                || rest == "{}"
                || rest == "null"
                || rest == "~"
            {
                return Some(idx);
            }
        }
    }
    None
}

fn has_yaml_map_entry(text: &str, section_key: &str, entry_name: &str) -> bool {
    let lines: Vec<String> = text.lines().map(ToString::to_string).collect();
    let Some(hdr_idx) = find_yaml_top_level_section(&lines, section_key) else {
        return false;
    };
    let mut child_indent: Option<usize> = None;
    let entry_prefix = format!("{entry_name}:");
    for line in lines.iter().skip(hdr_idx + 1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let sp = leading_spaces(line);
        if sp == 0 {
            break;
        }
        let expected_indent = *child_indent.get_or_insert(sp);
        if sp == expected_indent
            && (trimmed == entry_prefix
                || trimmed.starts_with(&format!("{entry_name}: "))
                || trimmed.starts_with(&format!("\"{entry_name}\":"))
                || trimmed.starts_with(&format!("'{entry_name}':")))
        {
            return true;
        }
    }
    false
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ').count()
}

fn setup_codex_toml(path: &Path, opts: &SetupOptions) -> Result<(), String> {
    if opts.remove && !path.exists() {
        return Ok(());
    }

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
                agent.cli_name()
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

pub fn is_agent_registered(agent: AgentKind, path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    match agent {
        AgentKind::Codex => text.contains("[mcp_servers.ctxpage]"),
        AgentKind::Hermes => has_yaml_map_entry(&text, "mcp_servers", "ctxpage"),
        AgentKind::Goose => has_yaml_map_entry(&text, "extensions", "ctxpage"),
        AgentKind::OpenCode => parse_json_or_jsonc(&text, path)
            .ok()
            .and_then(|v| {
                get_nested_object(&v, &["mcp"])
                    .and_then(|m| m.get("ctxpage"))
                    .cloned()
            })
            .is_some(),
        AgentKind::OpenClaw => parse_json_or_jsonc(&text, path)
            .ok()
            .and_then(|v| {
                get_nested_object(&v, &["mcp", "servers"])
                    .and_then(|m| m.get("ctxpage"))
                    .cloned()
            })
            .is_some(),
        AgentKind::VsCode => parse_json_or_jsonc(&text, path)
            .ok()
            .and_then(|v| {
                get_nested_object(&v, &["servers"])
                    .and_then(|m| m.get("ctxpage"))
                    .cloned()
            })
            .is_some(),
        AgentKind::Zed => parse_json_or_jsonc(&text, path)
            .ok()
            .and_then(|v| {
                get_nested_object(&v, &["context_servers"])
                    .and_then(|m| m.get("ctxpage"))
                    .cloned()
            })
            .is_some(),
        AgentKind::Amp => parse_json_or_jsonc(&text, path)
            .ok()
            .and_then(|v| {
                get_nested_object(&v, &["amp.mcpServers"])
                    .and_then(|m| m.get("ctxpage"))
                    .cloned()
            })
            .is_some(),
        AgentKind::Claude
        | AgentKind::ClaudeDesktop
        | AgentKind::Antigravity
        | AgentKind::Cursor
        | AgentKind::Windsurf
        | AgentKind::Gemini
        | AgentKind::Kiro
        | AgentKind::AmazonQ
        | AgentKind::Factory
        | AgentKind::Qwen
        | AgentKind::Cline
        | AgentKind::Roo => parse_json_or_jsonc(&text, path)
            .ok()
            .and_then(|v| {
                get_nested_object(&v, &["mcpServers"])
                    .and_then(|m| m.get("ctxpage"))
                    .cloned()
            })
            .is_some(),
    }
}
