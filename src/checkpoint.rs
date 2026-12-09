use crate::store::{ManifestLock, atomic_write_durable, restrict_dir_permissions};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LIST_ITEMS: usize = 64;

fn default_schema_version() -> u32 {
    crate::types::SCHEMA_VERSION
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionCheckpoint {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub session: String,
    pub updated_unix_ms: u128,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub active_files: Vec<String>,
    #[serde(default)]
    pub open_questions: Vec<String>,
    #[serde(default)]
    pub next_steps: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub linked_pages: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CheckpointUpdate {
    pub session: String,
    pub goal: Option<String>,
    pub decisions: Vec<String>,
    pub active_files: Vec<String>,
    pub open_questions: Vec<String>,
    pub next_steps: Vec<String>,
    pub notes: Vec<String>,
    pub linked_pages: Vec<String>,
    pub replace: bool,
}

/// Sanitize a session identifier into a safe filename stem (`[A-Za-z0-9._-]`).
pub fn sanitize_session_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "default".to_string();
    }
    let mut parts = Vec::new();
    for seg in trimmed.split(['/', '\\']) {
        let s: String = seg
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let s = s.trim_matches(|c| c == '.' || c == '_');
        if !s.is_empty() {
            parts.push(s.to_string());
        }
    }
    let joined: String = parts.join("_").chars().take(64).collect();
    let cleaned = joined.trim_matches(|c| c == '.' || c == '_');
    if cleaned.is_empty() {
        "default".to_string()
    } else {
        cleaned.to_string()
    }
}

fn checkpoints_dir(root: &Path) -> PathBuf {
    root.join("checkpoints")
}

fn checkpoint_file(root: &Path, session: &str) -> PathBuf {
    let safe = sanitize_session_name(session);
    checkpoints_dir(root).join(format!("{safe}.json"))
}

fn now_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn merge_unique(target: &mut Vec<String>, incoming: &[String]) {
    for item in incoming {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !target.iter().any(|existing| existing == trimmed) {
            target.push(trimmed.to_string());
        }
    }
    if target.len() > MAX_LIST_ITEMS {
        let excess = target.len() - MAX_LIST_ITEMS;
        target.drain(0..excess);
    }
}

/// Save or merge a session checkpoint on disk under `manifest.lock`.
pub fn save_checkpoint(
    root: &Path,
    update: &CheckpointUpdate,
) -> Result<SessionCheckpoint, String> {
    let dir = checkpoints_dir(root);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create checkpoints dir {}: {e}", dir.display()))?;
    restrict_dir_permissions(&dir);

    let session = sanitize_session_name(&update.session);
    let path = checkpoint_file(root, &session);

    let _lock = ManifestLock::acquire(root)?;
    let mut cp = if !update.replace && path.exists() {
        read_checkpoint_file(&path)?
    } else {
        SessionCheckpoint {
            session: session.clone(),
            ..Default::default()
        }
    };

    cp.schema_version = crate::types::SCHEMA_VERSION;
    cp.session = session;
    cp.updated_unix_ms = now_unix_ms();

    if let Some(ref goal) = update.goal {
        let g = goal.trim();
        if !g.is_empty() {
            cp.goal = Some(g.to_string());
        }
    }
    merge_unique(&mut cp.decisions, &update.decisions);
    merge_unique(&mut cp.active_files, &update.active_files);
    merge_unique(&mut cp.open_questions, &update.open_questions);
    merge_unique(&mut cp.next_steps, &update.next_steps);
    merge_unique(&mut cp.notes, &update.notes);
    merge_unique(&mut cp.linked_pages, &update.linked_pages);

    let bytes = serde_json::to_vec_pretty(&cp)
        .map_err(|e| format!("Failed to serialize checkpoint: {e}"))?;
    atomic_write_durable(&path, &bytes)?;
    Ok(cp)
}

pub fn load_checkpoint(root: &Path, session: &str) -> Result<Option<SessionCheckpoint>, String> {
    let path = checkpoint_file(root, session);
    if !path.exists() {
        return Ok(None);
    }
    read_checkpoint_file(&path).map(Some)
}

pub fn list_checkpoints(root: &Path) -> Result<Vec<SessionCheckpoint>, String> {
    let dir = checkpoints_dir(root);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let entries =
        fs::read_dir(&dir).map_err(|e| format!("Failed to list {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("Checkpoint dir entry error: {e}"))?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json")
            && let Ok(cp) = read_checkpoint_file(&path)
        {
            out.push(cp);
        }
    }
    out.sort_by(|a, b| {
        b.updated_unix_ms
            .cmp(&a.updated_unix_ms)
            .then_with(|| a.session.cmp(&b.session))
    });
    Ok(out)
}

pub fn clear_checkpoint(root: &Path, session: &str) -> Result<bool, String> {
    let path = checkpoint_file(root, session);
    if !path.exists() {
        return Ok(false);
    }
    let _lock = ManifestLock::acquire(root)?;
    if !path.exists() {
        return Ok(false);
    }
    fs::remove_file(&path)
        .map_err(|e| format!("Failed to remove checkpoint {}: {e}", path.display()))?;
    Ok(true)
}

fn read_checkpoint_file(path: &Path) -> Result<SessionCheckpoint, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read checkpoint {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("Corrupt checkpoint {}: {e}", path.display()))
}

/// Render a compact Markdown resume brief suitable for re-injection after context compaction.
pub fn render_checkpoint_markdown(cp: &SessionCheckpoint) -> String {
    let mut out = format!("# Session Checkpoint: `{}`\n", cp.session);
    if let Some(ref goal) = cp.goal {
        out.push_str(&format!("\n## Goal\n{goal}\n"));
    }
    if !cp.decisions.is_empty() {
        out.push_str("\n## Decisions\n");
        for d in &cp.decisions {
            out.push_str(&format!("- {d}\n"));
        }
    }
    if !cp.active_files.is_empty() {
        out.push_str("\n## Active Files\n");
        for f in &cp.active_files {
            out.push_str(&format!("- `{f}`\n"));
        }
    }
    if !cp.next_steps.is_empty() {
        out.push_str("\n## Next Steps\n");
        for s in &cp.next_steps {
            out.push_str(&format!("- {s}\n"));
        }
    }
    if !cp.open_questions.is_empty() {
        out.push_str("\n## Open Questions\n");
        for q in &cp.open_questions {
            out.push_str(&format!("- {q}\n"));
        }
    }
    if !cp.notes.is_empty() {
        out.push_str("\n## Notes\n");
        for n in &cp.notes {
            out.push_str(&format!("- {n}\n"));
        }
    }
    if !cp.linked_pages.is_empty() {
        out.push_str("\n## Linked Pages\n");
        for p in &cp.linked_pages {
            out.push_str(&format!("- `{p}` (use `page_search` / `page_read`)\n"));
        }
    }
    out
}
