use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::{Adapted, AdaptedFile, MAPPED, Rule, UnknownTypes, identifier, is_identifier, text};
use crate::model::{
    Counts, Error, Event, EventKind, Session, SourceRef, SupportStatus, TurnRange, Warning,
    sort_keys,
};
use crate::snapshot::{Row, Snapshot, invalid_record};

const FULL_TRANSCRIPT: &str = "transcript_full.jsonl";
const CUT_TRANSCRIPT: &str = "transcript.jsonl";

const UNKNOWN_CONVERSATION: &str = "unknown";

const HOST: Rule = Some("host_injected");

const KNOWN_TYPES: &[(&str, &str, Rule)] = &[
    ("record", "USER_INPUT", MAPPED),
    ("record", "PLANNER_RESPONSE", MAPPED),
    ("record", "GENERIC", MAPPED),
    ("record", "ERROR_MESSAGE", MAPPED),
    ("record", "SYSTEM_MESSAGE", HOST),
    ("USER_INPUT", "USER_EXPLICIT", MAPPED),
    ("PLANNER_RESPONSE", "MODEL", MAPPED),
    ("GENERIC", "MODEL", MAPPED),
    ("ERROR_MESSAGE", "SYSTEM", MAPPED),
    ("SYSTEM_MESSAGE", "SYSTEM", HOST),
    ("SYSTEM_MESSAGE", "SYSTEM_SDK", HOST),
    ("status", "DONE", MAPPED),
    ("status", "ERROR", MAPPED),
    ("status", "RUNNING", MAPPED),
    ("element", "USER_REQUEST", MAPPED),
    ("element", "ADDITIONAL_METADATA", HOST),
    ("element", "USER_SETTINGS_CHANGE", HOST),
];

static RULES: LazyLock<HashMap<(&str, &str), Rule>> = LazyLock::new(|| {
    KNOWN_TYPES
        .iter()
        .map(|(place, name, rule)| ((*place, *name), *rule))
        .collect()
});

static CUT_MARK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("<truncated [0-9]+ bytes>").expect("the cut mark compiles"));

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum StorageRoot {
    Cli,
    App,
    Ide,
}

impl StorageRoot {
    pub const ALL: [Self; 3] = [Self::Cli, Self::App, Self::Ide];

    pub fn directory(self) -> &'static str {
        match self {
            Self::Cli => ".gemini/antigravity-cli",
            Self::App => ".gemini/antigravity",
            Self::Ide => ".gemini/antigravity-ide",
        }
    }

    pub fn source_host(self) -> Option<&'static str> {
        match self {
            Self::Cli => Some("cli"),
            Self::App => None,
            Self::Ide => Some("ide"),
        }
    }
}

#[derive(Debug)]
pub struct Location {
    pub root: Option<StorageRoot>,
    pub conversation_id: Option<String>,
    role: &'static str,
}

impl Location {
    pub fn of(path: &Path) -> Self {
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let root = env::home_dir().and_then(|home| {
            StorageRoot::ALL.into_iter().find(|root| {
                let directory = fs::canonicalize(home.join(root.directory()));
                directory.is_ok_and(|directory| path.starts_with(directory))
            })
        });

        let mut names = path.iter().rev().map(|name| name.to_str());
        let role = match names.next().flatten() {
            Some(FULL_TRANSCRIPT) => "transcript-full",
            _ => "transcript",
        };
        let is_log = names.next().flatten() == Some("logs")
            && names.next().flatten() == Some(".system_generated");
        let conversation_id = names.next().flatten();
        let is_in_brain = names.next().flatten() == Some("brain");
        Self {
            root,
            conversation_id: conversation_id
                .filter(|id| is_log && is_in_brain && is_identifier(id))
                .map(str::to_owned),
            role,
        }
    }

    pub fn source_host(&self) -> Option<&'static str> {
        self.root.and_then(StorageRoot::source_host)
    }
}

pub fn transcripts_of(conversation: &Path) -> Vec<PathBuf> {
    let logs = conversation.join(".system_generated/logs");
    let files = [FULL_TRANSCRIPT, CUT_TRANSCRIPT].map(|name| logs.join(name));
    files.into_iter().filter(|file| file.is_file()).collect()
}

pub fn stored_conversations(root: &Path) -> Vec<String> {
    let entries = fs::read_dir(root.join("conversations"));
    let names = entries
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name());
    names
        .filter_map(|name| {
            let name = name.to_str()?;
            let id = name.strip_suffix(".db").or(name.strip_suffix(".pb"))?;
            Some(id.to_owned())
        })
        .collect()
}

pub fn cached_conversations(root: &Path) -> Vec<(String, String)> {
    let bytes = fs::read(root.join("cache/last_conversations.json")).unwrap_or_default();
    let cached: Map<String, Value> = serde_json::from_slice(&bytes).unwrap_or_default();
    cached
        .into_iter()
        .filter_map(|(workspace, id)| {
            let id = id.as_str().filter(|id| is_identifier(id))?;
            Some((workspace, id.to_owned()))
        })
        .collect()
}

pub fn is_record(record: &Map<String, Value>) -> bool {
    record.contains_key("step_index") && text(record, "type").is_some()
}

pub fn recorded_time(record: &Map<String, Value>) -> Option<&str> {
    text(record, "created_at")
}

pub fn adapt(
    snapshot: &Snapshot,
    location: &Location,
    allow_unknown: bool,
) -> Result<Adapted, Error> {
    let rows = &snapshot.rows;
    let mut unknown = UnknownTypes::default();
    for row in rows {
        find_unknown_types(row, &mut unknown)?;
    }
    unknown.check(allow_unknown)?;

    let recorded_id = location.conversation_id.as_deref();
    let session_id = recorded_id.unwrap_or(UNKNOWN_CONVERSATION);
    let file = format!("antigravity:{session_id}:{}", location.role);
    let source_host = location.source_host();
    let mut warnings = unknown.warnings(&file);
    if source_host.is_some() {
        warnings.push(Warning {
            code: "UNVERIFIED_HOST",
            file: Some(file.clone()),
            line: None,
            block: None,
            subject: None,
            count: 1,
            text: "the format of this host was not verified with its own transcripts",
        });
    }
    let cut_rows = rows.iter().filter(|row| cut_fields(row).next().is_some());
    warnings.extend(cut_rows.map(|row| Warning {
        code: "SOURCE_TRUNCATED",
        file: Some(file.clone()),
        line: Some(row.line),
        block: None,
        subject: None,
        count: 1,
        text: "the provider cut this record",
    }));

    let mut mapper = Mapper {
        recorded_id,
        source_host,
        file: &file,
        events: Vec::new(),
        exclusions: Counts::default(),
        turns: 0,
    };
    mapper.exclusions.add("unknown_record", unknown.total());
    let active = mapper.active_rows(rows)?;
    let mut result_calls = vec![None; active.len()];
    for (index, row) in active.iter().enumerate() {
        match classify(row) {
            Err(_) => {}
            Ok("USER_INPUT") => mapper.map_input(row)?,
            Ok("PLANNER_RESPONSE") => {
                let calls = tool_calls(row)?;
                let following = active[index + 1..].iter();
                let results = following.take_while(|row| classify(row) == Ok("GENERIC"));
                let is_linked = results.count() == calls.len();
                if is_linked {
                    for position in 0..calls.len() {
                        result_calls[index + 1 + position] = Some(call_id(row, position)?);
                    }
                }
                mapper.map_response(row, &calls, is_linked)?;
            }
            Ok("GENERIC") => mapper.map_result(row, result_calls[index].take())?,
            Ok("ERROR_MESSAGE") => {
                let error = text(&row.value, "error").or(text(&row.value, "content"));
                let content = json!({"type": "error_message", "text": error});
                mapper.push(row, Draft::new("system", EventKind::Lifecycle, content))?;
            }
            Ok(_) => mapper.exclude("host_injected"),
        }
    }

    let total_turns = mapper.turns;
    Ok(Adapted {
        session: Session {
            session_id: session_id.to_owned(),
            native_session_id: recorded_id.map(str::to_owned),
            relation: "selected",
            parent_session_id: None,
            link_event_id: None,
            status: "included",
            turn_range: TurnRange::whole(total_turns),
            open_turn_id: None,
        },
        total_turns,
        events: mapper.events,
        duplicate_records: 0,
        exclusions: mapper.exclusions,
        warnings,
        files: vec![AdaptedFile {
            provider_versions: Vec::new(),
            support_status: match location.root {
                Some(StorageRoot::App) => SupportStatus::Verified,
                _ => SupportStatus::Unverified,
            },
            file,
        }],
    })
}

fn classify(row: &Row) -> Result<&'static str, (&'static str, Option<&str>)> {
    let name = text(&row.value, "type");
    let known = KNOWN_TYPES
        .iter()
        .find(|(place, known, _)| *place == "record" && Some(*known) == name);
    let Some(&(_, record, _)) = known else {
        return Err(("record", name));
    };
    for (place, key) in [(record, "source"), ("status", "status")] {
        let name = text(&row.value, key);
        if !RULES.contains_key(&(place, name.unwrap_or_default())) {
            return Err((place, name));
        }
    }
    Ok(record)
}

fn find_unknown_types(row: &Row, unknown: &mut UnknownTypes) -> Result<(), Error> {
    match classify(row) {
        Err((place, name)) => unknown.add(place, name, row.line),
        Ok("USER_INPUT") => {
            for element in elements(row)? {
                if !RULES.contains_key(&("element", element.name)) {
                    unknown.add("element", Some(element.name), row.line);
                }
            }
        }
        Ok(_) => {}
    }
    Ok(())
}

struct Element<'a> {
    name: &'a str,
    body: &'a str,
}

fn elements(row: &Row) -> Result<Vec<Element<'_>>, Error> {
    let content = text(&row.value, "content");
    let found = content.and_then(|content| {
        if cut_fields(row).any(|field| field == "content") {
            cut_elements(content)
        } else {
            complete_elements(content)
        }
    });
    found.ok_or_else(|| invalid_record(row.line))
}

fn complete_elements(content: &str) -> Option<Vec<Element<'_>>> {
    let mut elements = Vec::new();
    let mut rest = content.trim_start();
    while !rest.is_empty() {
        let (name, after) = rest.strip_prefix('<')?.split_once('>')?;
        let end = format!("</{name}>");
        let (body, tail) = if name == "USER_REQUEST" {
            after.rsplit_once(&end)?
        } else {
            after.split_once(&end)?
        };
        elements.push(Element { name, body });
        rest = tail.trim_start();
    }
    let has_one = |name: &str| elements.iter().filter(|found| found.name == name).count() == 1;
    (has_one("USER_REQUEST") && has_one("ADDITIONAL_METADATA")).then_some(elements)
}

fn cut_elements(content: &str) -> Option<Vec<Element<'_>>> {
    let after = content.strip_prefix("<USER_REQUEST>")?;
    let (request, rest) = match after.rsplit_once("</USER_REQUEST>") {
        Some(parts) => parts,
        None => after.split_at(CUT_MARK.find_iter(after).last()?.end()),
    };
    let element = |name, body| Element { name, body };
    Some(vec![
        element("USER_REQUEST", request),
        element("ADDITIONAL_METADATA", rest),
    ])
}

fn cut_fields(row: &Row) -> impl Iterator<Item = &Value> {
    let fields = row.value.get("truncated_fields").and_then(Value::as_array);
    fields.into_iter().flatten()
}

fn step_index(row: &Row) -> Result<u64, Error> {
    let step = row.value.get("step_index").and_then(Value::as_u64);
    step.ok_or_else(|| invalid_record(row.line))
}

fn tool_calls(row: &Row) -> Result<Vec<&Map<String, Value>>, Error> {
    match row.value.get("tool_calls") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(calls) => calls
            .as_array()
            .and_then(|calls| calls.iter().map(Value::as_object).collect())
            .ok_or_else(|| invalid_record(row.line)),
    }
}

fn call_id(row: &Row, position: usize) -> Result<String, Error> {
    Ok(format!("step-{}:call-{position}", step_index(row)?))
}

struct Mapper<'a> {
    recorded_id: Option<&'a str>,
    source_host: Option<&'static str>,
    file: &'a str,
    events: Vec<Event>,
    exclusions: Counts,
    turns: u64,
}

struct Draft {
    role: &'static str,
    kind: EventKind,
    position: Option<usize>,
    call_id: Option<String>,
    content: Value,
    loses_precision: bool,
}

impl Draft {
    fn new(role: &'static str, kind: EventKind, content: Value) -> Self {
        Self {
            role,
            kind,
            position: None,
            call_id: None,
            content,
            loses_precision: false,
        }
    }
}

impl Mapper<'_> {
    fn active_rows<'r>(&mut self, rows: &'r [Row]) -> Result<Vec<&'r Row>, Error> {
        let mut active: Vec<(u64, &Row)> = Vec::with_capacity(rows.len());
        for row in rows {
            let has_step = row.value.contains_key("step_index");
            if !has_step && classify(row).is_err() {
                let last_step = active.last().map_or(0, |(step, _)| *step);
                active.push((last_step, row));
                continue;
            }
            let step = step_index(row)?;
            while let Some((_, rewound)) = active.pop_if(|(earlier, _)| *earlier >= step) {
                if classify(rewound).is_ok() {
                    self.exclude("inactive_branch");
                }
            }
            active.push((step, row));
        }
        Ok(active.into_iter().map(|(_, row)| row).collect())
    }

    fn map_input(&mut self, row: &Row) -> Result<(), Error> {
        self.turns += 1;
        let mut request = "";
        for element in elements(row)? {
            match RULES.get(&("element", element.name)) {
                None => {}
                Some(Some(reason)) => self.exclude(reason),
                Some(None) => {
                    let body = element.body;
                    let body = body.strip_prefix('\n').unwrap_or(body);
                    request = body.strip_suffix('\n').unwrap_or(body);
                }
            }
        }

        let media = row.value.get("media").and_then(Value::as_array);
        let attachments: Vec<Value> = media.into_iter().flatten().map(omitted_media).collect();
        let content = if attachments.is_empty() {
            json!(request)
        } else {
            let mut blocks = vec![json!({"type": "text", "text": request})];
            blocks.extend(attachments);
            Value::Array(blocks)
        };
        self.push(row, Draft::new("user", EventKind::Message, content))
    }

    fn map_response(
        &mut self,
        row: &Row,
        calls: &[&Map<String, Value>],
        is_linked: bool,
    ) -> Result<(), Error> {
        if row.value.get("thinking").is_some_and(Value::is_string) {
            self.exclude("thinking");
        }
        if let Some(content) = text(&row.value, "content") {
            let draft = Draft::new("assistant", EventKind::Message, json!(content));
            self.push(row, draft)?;
        }
        for (position, call) in calls.iter().enumerate() {
            let name = text(call, "name").ok_or_else(|| invalid_record(row.line))?;
            let input = call.get("args").cloned().unwrap_or_default();
            let content = json!({"name": name, "input": sort_keys(input)});
            let call_id = call_id(row, position)?;
            let draft = Draft {
                position: Some(position),
                call_id: is_linked.then_some(call_id),
                loses_precision: row.loses_precision(&format!("/tool_calls/{position}/args")),
                ..Draft::new("assistant", EventKind::ToolCall, content)
            };
            self.push(row, draft)?;
        }
        Ok(())
    }

    fn map_result(&mut self, row: &Row, call_id: Option<String>) -> Result<(), Error> {
        let status = match text(&row.value, "status") {
            Some("DONE") => "ok",
            Some("ERROR") => "error",
            _ => "running",
        };
        let content = text(&row.value, "content");
        let error = text(&row.value, "error");
        let output = match (content, error) {
            (Some(content), Some(error)) if !content.contains(error) => json!([
                {"type": "text", "text": content},
                {"type": "text", "text": error},
            ]),
            _ => json!(content.or(error)),
        };
        let draft = Draft {
            call_id,
            ..Draft::new(
                "tool",
                EventKind::ToolResult,
                json!({"status": status, "output": output}),
            )
        };
        self.push(row, draft)
    }

    fn push(&mut self, row: &Row, draft: Draft) -> Result<(), Error> {
        let event_id = match draft.position {
            Some(position) => call_id(row, position)?,
            None => format!("step-{}", step_index(row)?),
        };
        self.events.push(Event {
            seq: 0,
            session_id: self.recorded_id.map(str::to_owned),
            source_host: self.source_host,
            source_ref: SourceRef {
                file: self.file.to_owned(),
                line: row.line,
                block: draft.position.map(|position| position as u64),
            },
            event_id: Some(event_id),
            turn_id: (self.turns > 0).then(|| format!("turn-{}", self.turns)),
            timestamp: identifier(row, "created_at")?.map(str::to_owned),
            role: Some(draft.role.to_owned()),
            kind: draft.kind,
            parent_id: None,
            call_id: draft.call_id,
            content: draft.content,
            turn: (self.turns > 0).then_some(self.turns),
            holds_user_answer: false,
            loses_precision: draft.loses_precision,
        });
        Ok(())
    }

    fn exclude(&mut self, reason: &str) {
        self.exclusions.add(reason, 1);
    }
}

fn omitted_media(media: &Value) -> Value {
    let field = |key: &str| media.get(key).and_then(Value::as_str);
    let media_type = field("mime_type");
    let is_image = media_type.is_some_and(|media_type| media_type.starts_with("image/"));
    json!({
        "type": if is_image { "image" } else { "document" },
        "media_type": media_type,
        "file_name": field("uri").and_then(|uri| uri.rsplit(['/', '\\']).next()),
        "body_omitted": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_known_type_is_documented() {
        let document = include_str!("../../references/providers.md");
        let section = document.split("\n## Antigravity\n").nth(1).unwrap();
        for (place, name, rule) in KNOWN_TYPES {
            let result = match rule {
                Some(reason) => format!("excluded: `{reason}` |"),
                None => "mapped: ".to_owned(),
            };
            let entry = format!("| {place} | `{name}` | {result}");
            assert!(section.contains(&entry), "{entry}");
        }
    }
}
