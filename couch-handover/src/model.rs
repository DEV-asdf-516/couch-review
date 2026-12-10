use std::collections::BTreeMap;
use std::fmt;

use serde::ser::SerializeSeq;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub exit_code: u8,
    pub message: String,
}

impl Error {
    pub fn usage(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, 2, message)
    }

    pub fn selection(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, 3, message)
    }

    pub fn source(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, 4, message)
    }

    pub fn output(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, 5, message)
    }

    pub fn document(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, 6, message)
    }

    fn new(code: &'static str, exit_code: u8, message: impl Into<String>) -> Self {
        Self {
            code,
            exit_code,
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error[{}]: {}", self.code, self.message)
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, Serialize)]
pub struct Document {
    pub schema_version: u32,
    pub exporter_version: &'static str,
    pub toon_spec_version: &'static str,
    pub provider: &'static str,
    pub root_session_id: String,
    pub selection: Selection,
    pub sources: Vec<Source>,
    pub sessions: Vec<Session>,
    pub statistics: Statistics,
    pub warnings: Vec<Warning>,
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Selection {
    pub turn_range: Option<TurnRange>,
    pub total_turns: u64,
    pub options: AppliedOptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TurnRange {
    pub from: u64,
    pub to: u64,
}

impl TurnRange {
    pub fn whole(total_turns: u64) -> Option<Self> {
        (total_turns > 0).then_some(Self {
            from: 1,
            to: total_turns,
        })
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AppliedOptions {
    pub last: Option<u64>,
    pub from_turn: Option<u64>,
    pub to_turn: Option<u64>,
    pub include_tools: bool,
    pub include_agents: bool,
    pub include_ancestors: bool,
    pub branch: Option<String>,
    pub max_bytes: Option<u64>,
    pub allow_partial: bool,
    pub allow_unknown: bool,
    pub user_redact_rules: u64,
    pub no_redact: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Source {
    pub file: String,
    pub compression: Option<&'static str>,
    pub bytes_read: u64,
    pub records: u64,
    pub dropped_bytes: u64,
    pub dropped_line: Option<u64>,
    pub truncated_records: u64,
    pub provider_versions: Vec<String>,
    pub source_host: Option<&'static str>,
    pub support_status: SupportStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SupportStatus {
    Verified,
    Unverified,
}

#[derive(Debug, Clone, Serialize)]
pub struct Session {
    pub session_id: String,
    pub native_session_id: Option<String>,
    pub relation: &'static str,
    pub parent_session_id: Option<String>,
    pub link_event_id: Option<String>,
    pub status: &'static str,
    pub turn_range: Option<TurnRange>,
    pub open_turn_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SessionHead {
    pub session_id: String,
    pub cwd: Option<String>,
    pub is_child: bool,
    pub is_rewind: bool,
}

#[derive(Debug, Clone)]
pub struct AncestorLink {
    pub session_id: String,
    pub end_ordinal: Option<u64>,
    pub file_index: usize,
    pub line: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Statistics {
    pub records_read: u64,
    pub events_emitted: u64,
    pub duplicate_records: u64,
    pub redacted_records: u64,
    pub truncated_records: u64,
    pub incomplete: bool,
    pub exclusions: Counts,
    pub redactions: Counts,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts(BTreeMap<String, u64>);

impl Counts {
    pub fn add(&mut self, name: &str, count: u64) {
        if count > 0 {
            *self.0.entry(name.to_owned()).or_default() += count;
        }
    }

    pub fn merge(&mut self, other: &Self) {
        for (name, count) in &other.0 {
            self.add(name, *count);
        }
    }
}

impl Serialize for Counts {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Entry<'a> {
            name: &'a str,
            count: u64,
        }

        let mut entries = serializer.serialize_seq(Some(self.0.len()))?;
        for (name, count) in &self.0 {
            entries.serialize_element(&Entry {
                name,
                count: *count,
            })?;
        }
        entries.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Warning {
    pub code: &'static str,
    pub file: Option<String>,
    pub line: Option<u64>,
    pub block: Option<u64>,
    pub subject: Option<String>,
    pub count: u64,
    #[serde(skip)]
    pub text: &'static str,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text)?;
        if let Some(subject) = &self.subject {
            write!(f, ", {subject}")?;
        }
        write!(f, ", count {}", self.count)?;
        if let Some(file) = &self.file {
            write!(f, ", {file}")?;
        }
        if let Some(line) = self.line {
            write!(f, ", line {line}")?;
        }
        if let Some(block) = self.block {
            write!(f, ", block {block}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub seq: u64,
    pub session_id: Option<String>,
    pub source_host: Option<&'static str>,
    pub source_ref: SourceRef,
    pub event_id: Option<String>,
    pub turn_id: Option<String>,
    pub timestamp: Option<String>,
    pub role: Option<String>,
    pub kind: EventKind,
    pub parent_id: Option<String>,
    pub call_id: Option<String>,
    pub content: Value,
    #[serde(skip)]
    pub turn: Option<u64>,
    #[serde(skip)]
    pub holds_user_answer: bool,
    #[serde(skip)]
    pub loses_precision: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceRef {
    pub file: String,
    pub line: u64,
    pub block: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Message,
    ToolCall,
    ToolResult,
    ToolExecution,
    Compaction,
    Lifecycle,
}

pub fn safe_name(name: &str) -> &str {
    let short = name.len() <= 40;
    let starts_with_letter = name.starts_with(|c: char| c.is_ascii_alphabetic());
    let plain = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    if short && starts_with_letter && plain {
        name
    } else {
        "<invalid>"
    }
}

pub fn sort_keys(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|(left, _), (right, _)| left.cmp(right));
            let sorted: Map<String, Value> = entries
                .into_iter()
                .map(|(key, value)| (key, sort_keys(value)))
                .collect();
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sort_keys).collect()),
        other => other,
    }
}
