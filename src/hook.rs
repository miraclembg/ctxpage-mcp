use crate::analyzer::estimate_tokens;
use crate::store::PageStore;
use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct HookOutcome {
    pub paged: bool,
    pub page_id: Option<String>,
    pub raw_tokens: usize,
    pub output: String,
}

/// Process either a coding-agent `PostToolUse` JSON hook payload or a raw stdout/stderr pipe.
/// Small outputs (<= `inline_max_tokens`) pass through unchanged; large outputs are stored
/// losslessly in `PageStore` and replaced with a compact structural summary + `page_id`.
pub fn process_hook_input(
    store: &mut PageStore,
    raw_input: &str,
    inline_max_tokens: usize,
    label_override: Option<&str>,
) -> Result<HookOutcome, String> {
    let trimmed = raw_input.trim();
    if trimmed.starts_with('{')
        && let Ok(payload) = serde_json::from_str::<Value>(trimmed)
        && let Some(obj) = payload.as_object()
        && (obj.contains_key("tool_response") || obj.contains_key("tool_output"))
    {
        return process_json_hook(store, &payload, inline_max_tokens, label_override);
    }

    let raw_tokens = estimate_tokens(raw_input);
    if raw_tokens <= inline_max_tokens {
        return Ok(HookOutcome {
            paged: false,
            page_id: None,
            raw_tokens,
            output: raw_input.to_string(),
        });
    }

    let label = label_override.unwrap_or("hook-pipe");
    let res = store.ingest(raw_input, label, None)?;
    let output = format!(
        "AUTO-PAGED by ctxpage-mcp\npage_id: {}\nraw_tokens: {} -> summary_tokens: {} ({:.2}% saved)\nUse `ctxpage-mcp search <query> -p {}` or `ctxpage-mcp read {}` for exact lines.\n\n{}",
        res.page.id,
        res.page.raw_tokens,
        res.summary_tokens,
        res.reduction_pct,
        res.page.id,
        res.page.id,
        res.page.summary
    );

    Ok(HookOutcome {
        paged: true,
        page_id: Some(res.page.id),
        raw_tokens,
        output,
    })
}

fn process_json_hook(
    store: &mut PageStore,
    payload: &Value,
    inline_max_tokens: usize,
    label_override: Option<&str>,
) -> Result<HookOutcome, String> {
    let response_val = payload
        .get("tool_response")
        .or_else(|| payload.get("tool_output"))
        .unwrap_or(&Value::Null);
    let extracted = extract_tool_response_text(response_val);
    let raw_tokens = estimate_tokens(&extracted);

    if raw_tokens <= inline_max_tokens {
        return Ok(HookOutcome {
            paged: false,
            page_id: None,
            raw_tokens,
            output: "{}".to_string(),
        });
    }

    let derived_label = label_override
        .map(ToString::to_string)
        .unwrap_or_else(|| derive_hook_label(payload));
    let res = store.ingest(&extracted, &derived_label, None)?;

    let additional_context = format!(
        "ctxpage-mcp auto-paged large tool output ({} raw tokens -> {} summary tokens, {:.2}% saved).\npage_id: {}\nUse page_search or page_read with page_id={} for exact lines.\n\n{}",
        res.page.raw_tokens,
        res.summary_tokens,
        res.reduction_pct,
        res.page.id,
        res.page.id,
        res.page.summary
    );

    let event_name = payload
        .get("hook_event_name")
        .and_then(Value::as_str)
        .unwrap_or("PostToolUse");

    let hook_json = json!({
        "hookSpecificOutput": {
            "hookEventName": event_name,
            "additionalContext": additional_context
        },
        "page_id": res.page.id,
        "raw_tokens": res.page.raw_tokens,
        "summary_tokens": res.summary_tokens,
        "reduction_pct": res.reduction_pct
    });

    let encoded = serde_json::to_string(&hook_json)
        .map_err(|e| format!("Failed to encode hook JSON output: {e}"))?;

    Ok(HookOutcome {
        paged: true,
        page_id: Some(res.page.id),
        raw_tokens,
        output: encoded,
    })
}

fn extract_tool_response_text(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            if map.contains_key("stdout") || map.contains_key("stderr") {
                let stdout = map.get("stdout").and_then(Value::as_str).unwrap_or("");
                let stderr = map.get("stderr").and_then(Value::as_str).unwrap_or("");
                let mut combined = stdout.to_string();
                if !stderr.is_empty() {
                    if !combined.is_empty() && !combined.ends_with('\n') {
                        combined.push('\n');
                    }
                    combined.push_str("--- stderr ---\n");
                    combined.push_str(stderr);
                }
                return combined;
            }
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                return text.to_string();
            }
            if let Some(content) = map.get("content") {
                if let Some(s) = content.as_str() {
                    return s.to_string();
                }
                if let Some(arr) = content.as_array() {
                    let parts: Vec<&str> = arr
                        .iter()
                        .filter_map(|item| item.get("text").and_then(Value::as_str))
                        .collect();
                    if !parts.is_empty() {
                        return parts.join("\n");
                    }
                }
            }
            serde_json::to_string_pretty(val).unwrap_or_default()
        }
        _ => serde_json::to_string_pretty(val).unwrap_or_default(),
    }
}

fn derive_hook_label(payload: &Value) -> String {
    let tool = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or("hook");
    let detail = payload
        .get("tool_input")
        .and_then(|inp| {
            inp.get("command")
                .or_else(|| inp.get("file_path"))
                .or_else(|| inp.get("path"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");

    let full = if detail.is_empty() {
        tool.to_string()
    } else {
        format!("{tool}: {detail}")
    };
    if full.chars().count() > 80 {
        let clipped: String = full.chars().take(80).collect();
        format!("{clipped}...")
    } else {
        full
    }
}
