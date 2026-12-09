use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FormatKind {
    Log,
    Json,
    Jsonl,
    Har,
    Sqlite,
    Parquet,
    Pdf,
    Diff,
    Code,
    Markdown,
    Html,
    Csv,
    Text,
}

impl FormatKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Json => "json",
            Self::Jsonl => "jsonl",
            Self::Har => "har",
            Self::Sqlite => "sqlite",
            Self::Parquet => "parquet",
            Self::Pdf => "pdf",
            Self::Diff => "diff",
            Self::Code => "code",
            Self::Markdown => "markdown",
            Self::Html => "html",
            Self::Csv => "csv",
            Self::Text => "text",
        }
    }

    pub fn parse_hint(hint: &str) -> Option<Self> {
        match hint.trim().to_ascii_lowercase().as_str() {
            "log" | "logs" | "trace" => Some(Self::Log),
            "json" => Some(Self::Json),
            "jsonl" | "ndjson" => Some(Self::Jsonl),
            "har" | "http-archive" => Some(Self::Har),
            "sqlite" | "sqlite3" | "db" => Some(Self::Sqlite),
            "parquet" => Some(Self::Parquet),
            "pdf" => Some(Self::Pdf),
            "diff" | "patch" => Some(Self::Diff),
            "code" | "src" | "source" => Some(Self::Code),
            "md" | "markdown" => Some(Self::Markdown),
            "html" | "htm" | "dom" => Some(Self::Html),
            "csv" | "tsv" => Some(Self::Csv),
            "text" | "txt" | "plain" => Some(Self::Text),
            _ => None,
        }
    }
}

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageMeta {
    pub id: String,
    pub label: String,
    pub format: FormatKind,
    pub sha256: String,
    pub raw_bytes: usize,
    pub compressed_bytes: usize,
    pub raw_tokens: usize,
    pub line_count: usize,
    pub chunk_count: usize,
    pub created_unix_ms: u128,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestResult {
    pub page: PageMeta,
    pub deduplicated: bool,
    pub summary_tokens: usize,
    pub reduction_pct: f64,
    #[serde(default)]
    pub redacted_secrets: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FsckReport {
    pub checked_pages: usize,
    pub ok_pages: usize,
    pub missing_payloads: Vec<String>,
    pub sha256_mismatches: Vec<String>,
    pub missing_or_corrupt_indices: Vec<String>,
    pub orphan_files: Vec<String>,
    pub repaired_indices: usize,
    pub removed_broken_pages: usize,
    pub removed_orphans: usize,
}

impl FsckReport {
    pub fn is_healthy(&self) -> bool {
        self.missing_payloads.is_empty()
            && self.sha256_mismatches.is_empty()
            && self.missing_or_corrupt_indices.is_empty()
            && self.orphan_files.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub page_id: String,
    pub label: String,
    pub format: FormatKind,
    pub start_line: usize,
    pub end_line: usize,
    pub score: f64,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadSlice {
    pub page_id: String,
    pub label: String,
    pub format: FormatKind,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub delivered_tokens: usize,
    pub truncated: bool,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavingsTelemetry {
    pub total_ingested_pages: usize,
    pub active_pages: usize,
    pub total_raw_bytes: usize,
    pub total_compressed_bytes: usize,
    pub disk_compression_ratio: f64,
    pub total_raw_tokens: usize,
    pub total_delivered_tokens: usize,
    pub tokens_saved: usize,
    pub reduction_pct: f64,
    pub estimated_usd_saved_at_3_per_m: f64,
    pub estimated_usd_saved_at_15_per_m: f64,
}
