pub mod antigravity;
pub mod claude;
pub mod codex;

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::model::{Counts, Error, Event, Session, SupportStatus, Warning, safe_name};
use crate::snapshot::{Row, invalid_record};

type Rule = Option<&'static str>;
const MAPPED: Rule = None;

#[derive(Debug)]
pub struct Adapted {
    pub files: Vec<AdaptedFile>,
    pub session: Session,
    pub total_turns: u64,
    pub events: Vec<Event>,
    pub duplicate_records: u64,
    pub exclusions: Counts,
    pub warnings: Vec<Warning>,
}

#[derive(Debug)]
pub struct AdaptedFile {
    pub file: String,
    pub provider_versions: Vec<String>,
    pub support_status: SupportStatus,
}

#[derive(Debug, Default)]
pub struct UnknownTypes(BTreeMap<String, UnknownType>);

#[derive(Debug)]
struct UnknownType {
    count: u64,
    first_line: u64,
}

impl UnknownTypes {
    pub fn add(&mut self, place: &str, name: Option<&str>, line: u64) {
        let subject = format!("{place}:{}", safe_name(name.unwrap_or_default()));
        let entry = self.0.entry(subject).or_insert(UnknownType {
            count: 0,
            first_line: line,
        });
        entry.count += 1;
    }

    pub fn check(&self, allow_unknown: bool) -> Result<(), Error> {
        if allow_unknown || self.0.is_empty() {
            return Ok(());
        }
        let found: Vec<String> = self
            .0
            .iter()
            .map(|(subject, unknown)| {
                format!(
                    "{subject} (count {}, first line {})",
                    unknown.count, unknown.first_line
                )
            })
            .collect();
        Err(Error::source(
            "UNKNOWN_RECORD",
            format!("unknown types: {}", found.join(", ")),
        ))
    }

    pub fn total(&self) -> u64 {
        self.0.values().map(|unknown| unknown.count).sum()
    }

    pub fn warnings(&self, file: &str) -> Vec<Warning> {
        self.0
            .iter()
            .map(|(subject, unknown)| Warning {
                code: "UNKNOWN_RECORD",
                file: Some(file.to_owned()),
                line: Some(unknown.first_line),
                block: None,
                subject: Some(subject.clone()),
                count: unknown.count,
                text: "unknown type excluded",
            })
            .collect()
    }
}

pub fn release_bodies(record: &mut Map<String, Value>) {
    claude::release_bodies(record);
    codex::release_bodies(record);
}

pub(super) fn required_identifier(
    row: &Row,
    map: &Map<String, Value>,
    key: &str,
) -> Result<String, Error> {
    let id = identifier_in(row, map, key)?;
    id.map(str::to_owned)
        .ok_or_else(|| invalid_record(row.line))
}

pub(super) fn identifier<'a>(row: &'a Row, key: &str) -> Result<Option<&'a str>, Error> {
    identifier_in(row, &row.value, key)
}

pub(super) fn identifier_in<'a>(
    row: &Row,
    map: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, Error> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let id = value.as_str().filter(|id| is_identifier(id));
            id.map(Some).ok_or_else(|| invalid_record(row.line))
        }
    }
}

pub(super) fn is_identifier(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '+' | '-'))
}

pub(super) fn object<'a>(row: &'a Row, key: &str) -> Result<&'a Map<String, Value>, Error> {
    let value = row.value.get(key).and_then(Value::as_object);
    value.ok_or_else(|| invalid_record(row.line))
}

pub(super) fn text<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}
