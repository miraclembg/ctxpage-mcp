use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct RedactReport {
    pub text: String,
    pub redactions: usize,
}

struct RedactRule {
    kind: &'static str,
    regex: Regex,
    /// When true, capture group 1 is preserved as prefix and group 2 is the secret value.
    keep_prefix_group: bool,
}

fn short_hash(secret: &str) -> String {
    let digest = Sha256::digest(secret.as_bytes());
    format!("{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2])
}

fn rules() -> &'static [RedactRule] {
    static RULES: OnceLock<Vec<RedactRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            // PEM private keys (multiline)
            RedactRule {
                kind: "PRIVATE_KEY",
                regex: Regex::new(
                    r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
                )
                .expect("pem regex"),
                keep_prefix_group: false,
            },
            // Authorization: Bearer / Basic headers
            RedactRule {
                kind: "AUTH_HEADER",
                regex: Regex::new(
                    r"(?i)(\bauthorization\s*[:=]\s*(?:bearer|basic|token)\s+)([A-Za-z0-9._~+/=-]{8,})",
                )
                .expect("auth header regex"),
                keep_prefix_group: true,
            },
            // JSON/log key-value bearer tokens in headers like "x-api-key": "..."
            RedactRule {
                kind: "API_HEADER",
                regex: Regex::new(
                    r#"(?i)((?:"?(?:x-api-key|api-key|x-auth-token|cookie|set-cookie)"?\s*[:=]\s*"?))([^"\r\n,;]{10,})"#,
                )
                .expect("api header regex"),
                keep_prefix_group: true,
            },
            // Database / broker URLs with embedded credentials: scheme://user:pass@host
            RedactRule {
                kind: "URL_PASSWORD",
                regex: Regex::new(
                    r"(\b(?:postgres|postgresql|mysql|mariadb|mongodb(?:\+srv)?|redis|rediss|amqp|amqps)://[^:@\s/]+:)([^@\s/]+)",
                )
                .expect("db url regex"),
                keep_prefix_group: true,
            },
            // Sensitive URL query params
            RedactRule {
                kind: "QUERY_SECRET",
                regex: Regex::new(
                    r#"(?i)([?&](?:api_?key|access_?token|refresh_?token|id_?token|auth_?token|token|client_secret|secret|password|passwd|sig|signature|x-amz-signature)=)([^&\s"'<>#]+)"#,
                )
                .expect("query secret regex"),
                keep_prefix_group: true,
            },
            // JWTs (header.payload.signature)
            RedactRule {
                kind: "JWT",
                regex: Regex::new(
                    r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
                )
                .expect("jwt regex"),
                keep_prefix_group: false,
            },
            // AWS Access Key IDs
            RedactRule {
                kind: "AWS_KEY",
                regex: Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").expect("aws key regex"),
                keep_prefix_group: false,
            },
            // GitHub PATs / OAuth / App tokens
            RedactRule {
                kind: "GITHUB_TOKEN",
                regex: Regex::new(
                    r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})\b",
                )
                .expect("github token regex"),
                keep_prefix_group: false,
            },
            // OpenAI / Anthropic / Stripe / crates.io / Slack / Google API keys
            RedactRule {
                kind: "API_KEY",
                regex: Regex::new(
                    r"\b(?:sk-ant-[A-Za-z0-9_-]{16,}|sk-(?:proj-|live_|test_)?[A-Za-z0-9_-]{20,}|rk_(?:live|test)_[A-Za-z0-9]{16,}|cio[A-Za-z0-9]{24,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{35})\b",
                )
                .expect("api key regex"),
                keep_prefix_group: false,
            },
        ]
    })
}

/// Redact high-confidence secrets using deterministic 6-hex correlation tags
/// (`[REDACTED:<KIND>:<6hex>]`) so identical tokens remain correlatable without leaking values.
pub fn redact_text(input: &str) -> RedactReport {
    let mut current = input.to_string();
    let mut total = 0usize;

    for rule in rules() {
        if !rule.regex.is_match(&current) {
            continue;
        }
        let mut count_for_rule = 0usize;
        let replaced = rule
            .regex
            .replace_all(&current, |caps: &regex::Captures<'_>| {
                if rule.keep_prefix_group {
                    let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                    let secret = caps.get(2).map(|m| m.as_str()).unwrap_or("");
                    if secret.starts_with("[REDACTED:") {
                        return caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string();
                    }
                    count_for_rule += 1;
                    format!("{prefix}[REDACTED:{}:{}]", rule.kind, short_hash(secret))
                } else {
                    let secret = caps.get(0).map(|m| m.as_str()).unwrap_or("");
                    count_for_rule += 1;
                    format!("[REDACTED:{}:{}]", rule.kind, short_hash(secret))
                }
            });
        if count_for_rule > 0 {
            total += count_for_rule;
            current = replaced.into_owned();
        }
    }

    RedactReport {
        text: current,
        redactions: total,
    }
}

/// Mask sensitive query parameters inside URLs (used in HAR summaries to prevent token leakage).
pub fn redact_url_query(url: &str) -> String {
    static QUERY_RE: OnceLock<Regex> = OnceLock::new();
    let re = QUERY_RE.get_or_init(|| {
        Regex::new(
            r#"(?i)([?&](?:api_?key|access_?token|refresh_?token|id_?token|auth_?token|token|client_secret|secret|password|passwd|sig|signature|x-amz-signature)=)([^&\s"'<>#]+)"#,
        )
        .expect("url query secret regex")
    });
    if !url.contains('?') {
        return url.to_string();
    }
    re.replace_all(url, |caps: &regex::Captures<'_>| {
        let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let secret = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        if secret.starts_with("[REDACTED:") {
            return caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string();
        }
        format!("{prefix}[REDACTED:{}]", short_hash(secret))
    })
    .into_owned()
}
