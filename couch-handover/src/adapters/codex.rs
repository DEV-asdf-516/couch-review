use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use super::{
    Adapted, AdaptedFile, MAPPED, Rule, UnknownTypes, identifier, identifier_in, is_identifier,
    object, required_identifier, text,
};
use crate::model::{
    AncestorLink, Counts, Error, Event, EventKind, Session, SessionHead, SourceRef, SupportStatus,
    TurnRange, Warning, sort_keys,
};
use crate::snapshot::{Row, Snapshot, invalid_record};

const OLDEST_VERIFIED: &str = "0.139.0";
const NEWEST_VERIFIED: &str = "0.174.0-alpha.17";

const QUESTION_TOOL: &str = "request_user_input";

const TELEMETRY: Rule = Some("telemetry");
const THINKING: Rule = Some("thinking");
const HOST: Rule = Some("host_injected");
const PEER: &str = "peer_message";
const SUMMARY: Rule = Some("compaction_summary");

const KNOWN_TYPES: &[(&str, &str, Rule)] = &[
    ("record", "event_msg", MAPPED),
    ("record", "response_item", MAPPED),
    ("record", "compacted", MAPPED),
    ("record", "session_meta", TELEMETRY),
    ("record", "turn_context", TELEMETRY),
    ("record", "token_usage_record", TELEMETRY),
    ("record", "world_state", TELEMETRY),
    ("record", "inter_agent_communication_metadata", TELEMETRY),
    ("event", "item_completed", MAPPED),
    ("event", "turn_aborted", MAPPED),
    ("event", "task_complete", MAPPED),
    ("event", "task_started", TELEMETRY),
    ("event", "token_count", TELEMETRY),
    ("event", "thread_settings_applied", TELEMETRY),
    ("item", "UserMessage", MAPPED),
    ("item", "AgentMessage", MAPPED),
    ("item", "CommandExecution", MAPPED),
    ("item", "FileChange", MAPPED),
    ("item", "McpToolCall", MAPPED),
    ("item", "WebSearch", MAPPED),
    ("item", "Extension", MAPPED),
    ("item", "ImageView", MAPPED),
    ("item", "ContextCompaction", MAPPED),
    ("item", "Reasoning", THINKING),
    ("item", "SubAgentActivity", Some("agent_activity")),
    ("extension", "image_gen.generation", MAPPED),
    ("extension", "web.search", MAPPED),
    ("extension", "clock.sleep", MAPPED),
    ("response", "message", MAPPED),
    ("response", "function_call", MAPPED),
    ("response", "function_call_output", MAPPED),
    ("response", "custom_tool_call", MAPPED),
    ("response", "custom_tool_call_output", MAPPED),
    ("response", "tool_search_call", MAPPED),
    ("response", "tool_search_output", MAPPED),
    ("response", "web_search_call", MAPPED),
    ("response", "reasoning", THINKING),
    ("response", "additional_tools", HOST),
    ("response", "agent_message", MAPPED),
    ("response", "compaction", SUMMARY),
    ("response_role", "assistant", MAPPED),
    ("response_role", "user", HOST),
    ("response_role", "developer", Some("developer_message")),
    ("user_block", "text", MAPPED),
    ("user_block", "image", MAPPED),
    ("user_block", "local_image", MAPPED),
    ("agent_block", "Text", MAPPED),
    ("response_block", "input_text", MAPPED),
    ("response_block", "output_text", MAPPED),
    ("response_block", "input_image", MAPPED),
    ("response_block", "encrypted_content", MAPPED),
    ("mcp_block", "text", MAPPED),
    ("mcp_block", "image", MAPPED),
];

static RULES: LazyLock<HashMap<(&str, &str), Rule>> = LazyLock::new(|| {
    KNOWN_TYPES
        .iter()
        .map(|(place, name, rule)| ((*place, *name), *rule))
        .collect()
});

#[derive(Debug, Clone, Copy, Default)]
pub struct Context {
    pub allow_unknown: bool,
    pub end_ordinal: Option<u64>,
    pub is_base_read: bool,
}

pub fn adapt(snapshots: &[Snapshot], context: Context) -> Result<Adapted, Error> {
    let mut entries = Vec::with_capacity(snapshots.len());
    for snapshot in snapshots {
        let rows = snapshot.rows.iter().map(Entry::of);
        entries.push(rows.collect::<Result<Vec<_>, _>>()?);
    }
    check_format(&entries)?;
    let mut unknown = UnknownTypes::default();
    for entry in entries.iter().flatten() {
        find_unknown_types(entry, &mut unknown)?;
    }
    unknown.check(context.allow_unknown)?;

    let thread = Thread::join(&entries, context)?;
    let mut mapper = Mapper {
        thread: &thread,
        call_ids: thread.call_ids()?,
        turns: HashMap::new(),
        current_turn: None,
        reached_turn: 0,
        open_turn: None,
        is_compaction_open: false,
        question_calls: HashSet::new(),
        events: Vec::new(),
        duplicate_records: 0,
        exclusions: Counts::default(),
        warnings: Vec::new(),
    };
    let files = mapper.files(&entries)?;
    let total_turns = mapper.number_turns()?;
    let duplicates = thread.duplicates()?;
    mapper.duplicate_records = duplicates.len() as u64;
    for (index, (segment, entry)) in thread.active.iter().enumerate() {
        if !duplicates.contains(&index) {
            mapper.map(*segment, entry)?;
        }
    }
    mapper.exclusions.add("inactive_branch", thread.rewound);
    mapper.exclusions.add("unknown_record", unknown.total());

    Ok(Adapted {
        files,
        session: Session {
            session_id: thread.session_id.clone(),
            native_session_id: thread.native_session_id.clone(),
            relation: "selected",
            parent_session_id: None,
            link_event_id: None,
            status: "included",
            turn_range: TurnRange::whole(total_turns),
            open_turn_id: mapper
                .open_turn
                .filter(|turn_id| !thread.ended_later.contains(turn_id.as_str())),
        },
        total_turns,
        events: mapper.events,
        duplicate_records: mapper.duplicate_records,
        exclusions: mapper.exclusions,
        warnings: mapper.warnings,
    })
}

pub fn is_record(record: &Map<String, Value>) -> bool {
    rule("record", text(record, "type")).is_some() && record.contains_key("payload")
}

pub(super) fn release_bodies(record: &mut Map<String, Value>) {
    let Some(payload) = record.get_mut("payload") else {
        return;
    };
    release_images(payload.get_mut("content"));
    release_images(payload.get_mut("output"));
    let Some(item) = payload.get_mut("item") else {
        return;
    };
    release_images(item.get_mut("content"));
    let is_generation = item
        .get("kind")
        .is_some_and(|kind| kind == "image_gen.generation");
    match item.get_mut("result") {
        Some(Value::String(image)) if is_generation => *image = String::new(),
        Some(result) => release_images(result.get_mut("content")),
        None => {}
    }
}

fn release_images(content: Option<&mut Value>) {
    let blocks = content.and_then(Value::as_array_mut);
    for block in blocks.into_iter().flatten() {
        let block_type = block.get("type").and_then(Value::as_str);
        if !matches!(block_type, Some("image" | "input_image")) {
            continue;
        }
        if let Some(Value::String(url)) = block.get_mut("image_url")
            && url.starts_with("data:")
            && let Some(comma) = url.find(',')
        {
            *url = url[..=comma].to_owned();
        }
        if let Some(Value::String(data)) = block.get_mut("data") {
            *data = String::new();
        }
    }
}

pub fn head(records: &[Map<String, Value>]) -> Option<SessionHead> {
    let is_meta = |record: &&Map<String, Value>| text(record, "type") == Some("session_meta");
    let meta = records.iter().find(is_meta)?.get("payload")?.as_object()?;
    let session_id = text(meta, "id").filter(|id| is_identifier(id))?;
    let base = meta.get("history_base").and_then(Value::as_object);
    let source = meta.get("source").and_then(Value::as_object);
    Some(SessionHead {
        session_id: session_id.to_owned(),
        cwd: text(meta, "cwd").map(str::to_owned),
        is_child: source.is_some_and(|source| source.contains_key("subagent")),
        is_rewind: base.and_then(|base| text(base, "thread_id")) == Some(session_id),
    })
}

fn metas(snapshots: &[Snapshot]) -> impl Iterator<Item = (usize, u64, &Map<String, Value>)> {
    let rows = snapshots
        .iter()
        .enumerate()
        .flat_map(|(index, snapshot)| snapshot.rows.iter().map(move |row| (index, row)));
    rows.filter_map(|(index, row)| {
        let is_meta = text(&row.value, "type") == Some("session_meta");
        let payload = row.value.get("payload").filter(|_| is_meta)?;
        Some((index, row.line, payload.as_object()?))
    })
}

pub fn session_id(snapshots: &[Snapshot]) -> Option<String> {
    let (_, _, meta) = metas(snapshots).next()?;
    text(meta, "id").map(str::to_owned)
}

pub fn ancestor(snapshots: &[Snapshot]) -> Option<AncestorLink> {
    let link = |index, line, session_id: &str, end_ordinal| AncestorLink {
        session_id: session_id.to_owned(),
        end_ordinal,
        file_index: index,
        line,
    };
    let bases = metas(snapshots).filter_map(|(index, line, meta)| {
        let base = meta.get("history_base")?.as_object()?;
        let end = base.get("end_ordinal_exclusive")?.as_u64()?;
        Some((
            index,
            line,
            text(base, "thread_id")?,
            text(meta, "id")?,
            end,
        ))
    });
    let bases: Vec<_> = bases.collect();
    let fork = bases.iter().find(|(_, _, base, id, _)| base != id);
    if let Some((index, line, base, _, _)) = fork {
        let end = bases.iter().map(|(_, _, _, _, end)| *end).min();
        return Some(link(*index, *line, base, end));
    }
    metas(snapshots).find_map(|(index, line, meta)| {
        Some(link(index, line, text(meta, "forked_from_id")?, None))
    })
}

pub fn started_agents(snapshots: &[Snapshot]) -> HashMap<String, String> {
    let rows = snapshots.iter().flat_map(|snapshot| &snapshot.rows);
    let entries = rows.filter_map(|row| Entry::of(row).ok());
    entries
        .filter(|entry| entry.is("item", "SubAgentActivity"))
        .filter(|entry| text(entry.body, "kind") == Some("started"))
        .filter_map(|entry| {
            let call_id = text(entry.body, "id")?;
            let thread_id = text(entry.body, "agent_thread_id")?;
            Some((call_id.to_owned(), thread_id.to_owned()))
        })
        .collect()
}

pub fn recorded_cwd(record: &Map<String, Value>) -> Option<&str> {
    let holds_cwd = matches!(text(record, "type"), Some("session_meta" | "turn_context"));
    let payload = record.get("payload").filter(|_| holds_cwd)?;
    text(payload.as_object()?, "cwd")
}

pub fn recorded_time(record: &Map<String, Value>) -> Option<&str> {
    text(record, "timestamp")
}

fn rule(place: &'static str, name: Option<&str>) -> Option<Rule> {
    RULES.get(&(place, name?)).copied()
}

#[derive(Clone, Copy)]
struct Entry<'a> {
    row: &'a Row,
    place: &'static str,
    name: Option<&'a str>,
    body: &'a Map<String, Value>,
    pointer: &'static str,
}

impl<'a> Entry<'a> {
    fn of(row: &'a Row) -> Result<Self, Error> {
        let record_type = text(&row.value, "type");
        if rule("record", record_type).is_none() {
            return Ok(Self {
                row,
                place: "record",
                name: record_type,
                body: &row.value,
                pointer: "",
            });
        }
        let payload = object(row, "payload")?;
        let payload_type = text(payload, "type");
        let (place, name) = match record_type {
            Some("response_item") => ("response", payload_type),
            Some("event_msg") if payload_type == Some("item_completed") => {
                let item = payload.get("item").and_then(Value::as_object);
                let item = item.ok_or_else(|| invalid_record(row.line))?;
                return Ok(Self {
                    row,
                    place: "item",
                    name: text(item, "type"),
                    body: item,
                    pointer: "/payload/item",
                });
            }
            Some("event_msg") => ("event", payload_type),
            _ => ("record", record_type),
        };
        Ok(Self {
            row,
            place,
            name,
            body: payload,
            pointer: "/payload",
        })
    }

    fn is(&self, place: &str, name: &str) -> bool {
        self.place == place && self.name == Some(name)
    }

    fn is_message_of(&self, role: &str) -> bool {
        self.is("response", "message") && text(self.body, "role") == Some(role)
    }

    fn is_message_item(&self) -> bool {
        self.is("item", "UserMessage") || self.is("item", "AgentMessage")
    }

    fn identifier(&self, key: &str) -> Result<Option<&'a str>, Error> {
        identifier_in(self.row, self.body, key)
    }

    fn turn_id(&self) -> Result<Option<&'a str>, Error> {
        let payload = match self.place {
            "record" => return Ok(None),
            _ => object(self.row, "payload")?,
        };
        let holder = match self.place {
            "response" => payload
                .get("internal_chat_message_metadata_passthrough")
                .and_then(Value::as_object),
            _ => Some(payload),
        };
        holder.map_or(Ok(None), |holder| {
            identifier_in(self.row, holder, "turn_id")
        })
    }

    fn ordinal(&self) -> Result<u64, Error> {
        let ordinal = self.row.value.get("ordinal").and_then(Value::as_u64);
        ordinal.ok_or_else(|| invalid_record(self.row.line))
    }

    fn blocks(&self, key: &str) -> Result<Vec<&'a Map<String, Value>>, Error> {
        let items = self.body.get(key).and_then(Value::as_array);
        items
            .and_then(|items| items.iter().map(Value::as_object).collect())
            .ok_or_else(|| invalid_record(self.row.line))
    }

    fn texts(&self) -> Result<Vec<&'a str>, Error> {
        let blocks = self.blocks("content")?;
        Ok(blocks
            .iter()
            .filter_map(|block| text(block, "text"))
            .collect())
    }

    fn mcp_blocks(&self) -> Result<Vec<&'a Map<String, Value>>, Error> {
        let result = self.body.get("result").and_then(Value::as_object);
        match result.and_then(|result| result.get("content")) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(content) => content
                .as_array()
                .and_then(|items| items.iter().map(Value::as_object).collect())
                .ok_or_else(|| invalid_record(self.row.line)),
        }
    }

    fn fields(&self, keys: &[&str]) -> Value {
        let recorded: Map<String, Value> = keys
            .iter()
            .filter_map(|key| Some(((*key).to_owned(), self.body.get(*key)?.clone())))
            .collect();
        if recorded.is_empty() {
            return Value::Null;
        }
        sort_keys(Value::Object(recorded))
    }
}

fn check_format(segments: &[Vec<Entry>]) -> Result<(), Error> {
    for entries in segments {
        let is_meta = |entry: &&Entry| entry.is("record", "session_meta");
        if entries.iter().filter(is_meta).count() != 1 {
            return Err(Error::source(
                "UNSUPPORTED_FORMAT",
                "the source does not hold exactly one Codex session_meta record",
            ));
        }
    }
    let has_items = segments.iter().flatten().any(Entry::is_message_item);
    let is_legacy =
        |entry: &Entry| entry.is("event", "user_message") || entry.is("event", "agent_message");
    if !has_items && segments.iter().flatten().any(is_legacy) {
        return Err(Error::source(
            "UNSUPPORTED_FORMAT",
            "the source records messages only as legacy user_message or agent_message events",
        ));
    }
    Ok(())
}

fn find_unknown_types(entry: &Entry, unknown: &mut UnknownTypes) -> Result<(), Error> {
    let line = entry.row.line;
    let mut check = |place: &'static str, name: Option<&str>| {
        let is_known = rule(place, name).is_some();
        if !is_known {
            unknown.add(place, name, line);
        }
        is_known
    };

    if !check(entry.place, entry.name) {
        return Ok(());
    }
    let (block_place, blocks) = match (entry.place, entry.name) {
        ("item", Some("UserMessage")) => ("user_block", entry.blocks("content")?),
        ("item", Some("AgentMessage")) => ("agent_block", entry.blocks("content")?),
        ("item", Some("McpToolCall")) => ("mcp_block", entry.mcp_blocks()?),
        ("item", Some("Extension")) => {
            check("extension", text(entry.body, "kind"));
            return Ok(());
        }
        ("response", Some("message")) => {
            check("response_role", text(entry.body, "role"));
            ("response_block", entry.blocks("content")?)
        }
        ("response", Some("agent_message")) => ("response_block", entry.blocks("content")?),
        ("response", Some("function_call_output" | "custom_tool_call_output"))
            if entry.body.get("output").is_some_and(Value::is_array) =>
        {
            ("response_block", entry.blocks("output")?)
        }
        _ => return Ok(()),
    };
    for block in blocks {
        check(block_place, text(block, "type"));
    }
    Ok(())
}

struct Thread<'a> {
    session_id: String,
    native_session_id: Option<String>,
    files: Vec<String>,
    active: Vec<(usize, Entry<'a>)>,
    rewound: u64,
    missing_base: Option<(usize, u64, &'static str)>,
    is_base_read: bool,
    lacks_history: bool,
    is_subagent: bool,
    ended_later: HashSet<&'a str>,
}

struct Segment<'a> {
    index: usize,
    meta: Entry<'a>,
    base_end: Option<u64>,
    is_rewind: bool,
}

impl<'a> Segment<'a> {
    fn of(index: usize, entries: &[Entry<'a>], session_id: &str) -> Result<Self, Error> {
        let meta = session_meta(entries)?;
        if required_identifier(meta.row, meta.body, "id")? != session_id {
            return Err(ambiguous());
        }
        let Some(base) = meta.body.get("history_base").filter(|base| !base.is_null()) else {
            return Ok(Self {
                index,
                meta,
                base_end: None,
                is_rewind: false,
            });
        };
        let base = base
            .as_object()
            .ok_or_else(|| invalid_record(meta.row.line))?;
        let end = base.get("end_ordinal_exclusive").and_then(Value::as_u64);
        Ok(Self {
            index,
            meta,
            base_end: Some(end.ok_or_else(|| invalid_record(meta.row.line))?),
            is_rewind: required_identifier(meta.row, base, "thread_id")? == session_id,
        })
    }
}

fn session_meta<'a>(entries: &[Entry<'a>]) -> Result<Entry<'a>, Error> {
    let meta = entries
        .iter()
        .find(|entry| entry.is("record", "session_meta"));
    meta.copied().ok_or_else(ambiguous)
}

impl<'a> Thread<'a> {
    fn join(entries: &[Vec<Entry<'a>>], context: Context) -> Result<Self, Error> {
        let first = session_meta(entries.first().ok_or_else(ambiguous)?)?;
        let session_id = required_identifier(first.row, first.body, "id")?;
        let native_session_id = first.identifier("session_id")?.map(str::to_owned);

        let mut segments = Vec::with_capacity(entries.len());
        for (index, entries) in entries.iter().enumerate() {
            segments.push(Segment::of(index, entries, &session_id)?);
        }
        if segments.iter().filter(|segment| !segment.is_rewind).count() > 1 {
            return Err(ambiguous());
        }
        segments.sort_by_key(|segment| {
            let started = text(&segment.meta.row.value, "timestamp");
            (segment.is_rewind, started, segment.base_end)
        });

        let mut thread = Self {
            files: vec![format!("codex:{session_id}:rollout"); entries.len()],
            session_id,
            native_session_id,
            active: Vec::new(),
            rewound: 0,
            missing_base: None,
            is_base_read: context.is_base_read,
            lacks_history: false,
            is_subagent: first
                .body
                .get("source")
                .is_some_and(|source| source.get("subagent").is_some()),
            ended_later: HashSet::new(),
        };
        let fork = segments.iter().find(|segment| !segment.is_rewind);
        let fork_end = fork.and_then(|segment| segment.base_end).unwrap_or(0);
        let mut rewinds = 0;
        for segment in &segments {
            if segment.is_rewind {
                rewinds += 1;
                thread.files[segment.index] =
                    format!("codex:{}:rewind-{rewinds}", thread.session_id);
            }
            if let Some(end) = segment.base_end {
                let reached = thread.cut_at(end)?;
                if end <= fork_end {
                    thread.lacks_history |= !context.is_base_read;
                } else if reached < end {
                    thread.lacks_history = true;
                    let text = "the records that this rollout continues are not in the source";
                    thread.missing_base = Some((segment.index, segment.meta.row.line, text));
                }
            }
            let rows = entries[segment.index].iter();
            thread
                .active
                .extend(rows.map(|entry| (segment.index, *entry)));
        }

        if let Some(end) = context.end_ordinal {
            for (_, entry) in &thread.active {
                let is_end =
                    entry.is("event", "task_complete") || entry.is("event", "turn_aborted");
                if is_end && entry.ordinal()? >= end {
                    thread.ended_later.extend(entry.turn_id()?);
                }
            }
            let reached = thread.cut_at(end)?;
            if reached < end
                && end > fork_end
                && let Some(last) = segments.last()
            {
                let text = "this rollout no longer holds all records that its fork continues";
                thread.missing_base = Some((last.index, last.meta.row.line, text));
            }
        }
        Ok(thread)
    }

    fn cut_at(&mut self, end: u64) -> Result<u64, Error> {
        let mut kept = Vec::with_capacity(self.active.len());
        let mut next_ordinal = 0;
        for (index, entry) in self.active.drain(..) {
            let ordinal = entry.ordinal()?;
            if ordinal < end {
                next_ordinal = ordinal + 1;
                kept.push((index, entry));
            } else if rule(entry.place, entry.name).is_some() {
                self.rewound += 1;
            }
        }
        self.active = kept;
        Ok(next_ordinal)
    }

    fn call_ids(&self) -> Result<HashSet<&'a str>, Error> {
        let mut call_ids = HashSet::new();
        for (_, entry) in &self.active {
            if entry.place == "response" {
                call_ids.extend(entry.identifier("call_id")?);
            }
        }
        Ok(call_ids)
    }

    fn duplicates(&self) -> Result<HashSet<usize>, Error> {
        let mut duplicates = HashSet::new();
        for (index, (_, item)) in self.active.iter().enumerate() {
            let is_twin = |other: &usize, role: &str, taken: &HashSet<usize>| {
                let response = self.active.get(*other);
                response.is_some_and(|(_, entry)| entry.is_message_of(role))
                    && !taken.contains(other)
            };
            let twin = if item.is("item", "AgentMessage") {
                Some(index + 1).filter(|next| is_twin(next, "assistant", &duplicates))
            } else if item.is("item", "UserMessage") {
                (index.saturating_sub(2)..index)
                    .rev()
                    .find(|previous| is_twin(previous, "user", &duplicates))
            } else {
                None
            };
            let Some(twin) = twin else {
                continue;
            };
            let response = &self.active[twin].1;
            let item_texts = item.texts()?;
            let response_texts = response.texts()?;
            let mut rest = response_texts.iter();
            let is_ordered_part = item_texts
                .iter()
                .all(|text| rest.any(|other| other == text));
            if !is_ordered_part && item_texts.concat() != response_texts.concat() {
                return Err(Error::source(
                    "DUPLICATE_CONFLICT",
                    format!(
                        "lines {} and {} record one message with different texts",
                        item.row.line, response.row.line
                    ),
                ));
            }
            duplicates.insert(twin);
        }
        Ok(duplicates)
    }
}

fn ambiguous() -> Error {
    Error::selection(
        "AMBIGUOUS_SESSION",
        "the source files do not form one Codex session",
    )
}

struct Mapper<'a> {
    thread: &'a Thread<'a>,
    call_ids: HashSet<&'a str>,
    turns: HashMap<&'a str, u64>,
    current_turn: Option<&'a str>,
    reached_turn: u64,
    open_turn: Option<String>,
    is_compaction_open: bool,
    question_calls: HashSet<&'a str>,
    events: Vec<Event>,
    duplicate_records: u64,
    exclusions: Counts,
    warnings: Vec<Warning>,
}

struct Draft<'a> {
    role: &'static str,
    kind: EventKind,
    call_id: Option<&'a str>,
    content: Value,
    holds_user_answer: bool,
    lossy_fields: &'static [&'static str],
}

impl Draft<'_> {
    fn new(role: &'static str, kind: EventKind, content: Value) -> Self {
        Self {
            role,
            kind,
            call_id: None,
            content,
            holds_user_answer: false,
            lossy_fields: &[],
        }
    }
}

impl<'a> Mapper<'a> {
    fn files(&mut self, segments: &[Vec<Entry<'a>>]) -> Result<Vec<AdaptedFile>, Error> {
        let mut files = Vec::with_capacity(segments.len());
        for (index, entries) in segments.iter().enumerate() {
            let file = &self.thread.files[index];
            let mut unknown = UnknownTypes::default();
            for entry in entries {
                find_unknown_types(entry, &mut unknown)?;
            }
            self.warnings.extend(unknown.warnings(file));

            let version = session_meta(entries)?.identifier("cli_version")?;
            let is_verified = version.is_some_and(is_verified_version);
            if !is_verified {
                self.warnings.push(Warning {
                    code: "UNVERIFIED_VERSION",
                    file: Some(file.clone()),
                    line: None,
                    block: None,
                    subject: None,
                    count: version.iter().len() as u64,
                    text: "the source records a provider version outside the verified range, or none",
                });
            }
            files.push(AdaptedFile {
                file: file.clone(),
                provider_versions: version.into_iter().map(str::to_owned).collect(),
                support_status: if is_verified {
                    SupportStatus::Verified
                } else {
                    SupportStatus::Unverified
                },
            });
        }
        if let Some((segment, line, text)) = self.thread.missing_base {
            self.warn(segment, line, "BASE_NOT_INCLUDED", text);
        }
        Ok(files)
    }

    fn number_turns(&mut self) -> Result<u64, Error> {
        let mut total = 0;
        for (_, entry) in &self.thread.active {
            if !entry.is("item", "UserMessage") {
                continue;
            }
            let turn_id = entry
                .turn_id()?
                .ok_or_else(|| invalid_record(entry.row.line))?;
            self.turns.entry(turn_id).or_insert_with(|| {
                total += 1;
                total
            });
        }
        Ok(total)
    }

    fn enter_turn(&mut self, turn_id: &'a str) {
        self.current_turn = Some(turn_id);
        self.reached_turn = *self.turns.entry(turn_id).or_insert(self.reached_turn);
    }

    fn map(&mut self, segment: usize, entry: &Entry<'a>) -> Result<(), Error> {
        let line = entry.row.line;
        if entry.is("event", "task_started") {
            let turn_id = entry.turn_id()?.ok_or_else(|| invalid_record(line))?;
            self.enter_turn(turn_id);
            self.open_turn = Some(turn_id.to_owned());
        }
        match rule(entry.place, entry.name) {
            None => return Ok(()),
            Some(Some(reason)) => {
                self.exclude(reason);
                return Ok(());
            }
            Some(None) => {}
        }
        match (entry.place, entry.name.unwrap_or_default()) {
            ("item", "ContextCompaction") if self.is_compaction_open => {
                self.is_compaction_open = false;
                self.duplicate_records += 1;
                Ok(())
            }
            ("item", "ContextCompaction") => self.map_compaction(segment, entry),
            ("item", "UserMessage" | "AgentMessage") => self.map_message_item(segment, entry),
            ("item", _) => self.map_execution(segment, entry),
            ("event", _) => self.map_turn_end(segment, entry),
            ("response", "message") => self.map_response_message(segment, entry),
            ("response", "agent_message") => self.map_agent_message(segment, entry),
            ("response", name) if name.ends_with("_output") => self.map_output(segment, entry),
            ("response", _) => self.map_call(segment, entry),
            _ => {
                self.is_compaction_open = true;
                self.map_compaction(segment, entry)
            }
        }
    }

    fn map_message_item(&mut self, segment: usize, entry: &Entry<'a>) -> Result<(), Error> {
        if entry.is("item", "AgentMessage") {
            let mut content = known_blocks(entry, "agent_block", &entry.blocks("content")?)?;
            let questions = entry.body.get("questions").filter(|value| !value.is_null());
            if let Some(questions) = questions {
                content.push(json!({"type": "questions", "questions": questions}));
            }
            let draft = Draft {
                lossy_fields: &["questions"],
                ..Draft::new("assistant", EventKind::Message, message_content(content))
            };
            return self.push(segment, entry, draft);
        }
        if let Some(turn_id) = entry.turn_id()? {
            self.enter_turn(turn_id);
        }
        let content = known_blocks(entry, "user_block", &entry.blocks("content")?)?;
        let draft = Draft::new("user", EventKind::Message, message_content(content));
        self.push(segment, entry, draft)
    }

    fn map_response_message(&mut self, segment: usize, entry: &Entry<'a>) -> Result<(), Error> {
        match rule("response_role", text(entry.body, "role")) {
            None => return Ok(()),
            Some(Some(reason)) => {
                self.exclude(reason);
                return Ok(());
            }
            Some(None) => {}
        }
        self.warn(
            segment,
            entry.row.line,
            "UNPAIRED_REPRESENTATION",
            "this assistant message is recorded only as a response record",
        );
        let content = known_blocks(entry, "response_block", &entry.blocks("content")?)?;
        let draft = Draft::new("assistant", EventKind::Message, message_content(content));
        self.push(segment, entry, draft)
    }

    fn map_agent_message(&mut self, segment: usize, entry: &Entry<'a>) -> Result<(), Error> {
        if !self.thread.is_subagent {
            self.exclude(PEER);
            return Ok(());
        }
        let content = known_blocks(entry, "response_block", &entry.blocks("content")?)?;
        let draft = Draft::new("user", EventKind::Message, message_content(content));
        self.push(segment, entry, draft)
    }

    fn map_call(&mut self, segment: usize, entry: &Entry<'a>) -> Result<(), Error> {
        let call_id = entry.identifier("call_id")?;
        let (name, input_key) = match entry.name {
            Some("function_call") => (text(entry.body, "name"), "arguments"),
            Some("custom_tool_call") => (text(entry.body, "name"), "input"),
            Some("tool_search_call") => (Some("tool_search"), "arguments"),
            _ => (Some("web_search"), "action"),
        };
        let name = name.ok_or_else(|| invalid_record(entry.row.line))?;
        if name == QUESTION_TOOL {
            self.question_calls.extend(call_id);
        }
        let input = entry.body.get(input_key).cloned().unwrap_or_default();
        let content = json!({"name": name, "input": sort_keys(input)});
        let draft = Draft {
            call_id,
            lossy_fields: &["arguments", "input", "action"],
            ..Draft::new("assistant", EventKind::ToolCall, content)
        };
        self.push(segment, entry, draft)
    }

    fn map_output(&mut self, segment: usize, entry: &Entry<'a>) -> Result<(), Error> {
        let call_id = entry.identifier("call_id")?;
        let output = if entry.name == Some("tool_search_output") {
            sort_keys(entry.body.get("tools").cloned().unwrap_or_default())
        } else {
            match entry.body.get("output") {
                None | Some(Value::Null) => Value::Null,
                Some(Value::String(output)) => json!(output),
                Some(_) => {
                    let blocks = entry.blocks("output")?;
                    Value::Array(known_blocks(entry, "response_block", &blocks)?)
                }
            }
        };
        let status = match text(entry.body, "status") {
            Some("completed") => Some("ok"),
            Some("failed") => Some("error"),
            Some("in_progress") => Some("running"),
            _ => None,
        };
        let is_question = call_id.is_some_and(|id| self.question_calls.contains(id));
        let draft = Draft {
            call_id,
            holds_user_answer: is_question && output.as_str().is_some_and(has_answers),
            lossy_fields: &["tools"],
            ..Draft::new(
                "tool",
                EventKind::ToolResult,
                json!({"status": status, "output": output}),
            )
        };
        self.push(segment, entry, draft)
    }

    fn map_execution(&mut self, segment: usize, entry: &Entry<'a>) -> Result<(), Error> {
        let kind = text(entry.body, "kind");
        let is_extension = entry.is("item", "Extension");
        if is_extension && rule("extension", kind).is_none() {
            return Ok(());
        }
        let name = if is_extension { kind } else { entry.name };
        let (input, output) = match name.unwrap_or_default() {
            "CommandExecution" => (
                entry.fields(&["command", "cwd", "source"]),
                entry.fields(&["exit_code", "aggregated_output"]),
            ),
            "FileChange" => (
                entry.fields(&["changes"]),
                entry.fields(&["stdout", "stderr"]),
            ),
            "McpToolCall" => (
                entry.fields(&["server", "tool", "arguments"]),
                mcp_output(entry)?,
            ),
            "WebSearch" | "web.search" => {
                let results = entry.body.get("results").cloned();
                (
                    entry.fields(&["query", "action"]),
                    sort_keys(results.unwrap_or_default()),
                )
            }
            "image_gen.generation" => (
                entry.fields(&["revisedPrompt", "transparentBackground", "inputImages"]),
                image_output(entry),
            ),
            "ImageView" => (entry.fields(&["path"]), Value::Null),
            _ => (entry.fields(&["durationMs"]), Value::Null),
        };
        let content = json!({
            "name": name,
            "input": input,
            "status": text(entry.body, "status"),
            "output": output,
        });
        let item_id = entry.identifier("id")?;
        let draft = Draft {
            call_id: item_id.filter(|id| self.call_ids.contains(id)),
            lossy_fields: &[
                "exit_code",
                "changes",
                "arguments",
                "result/structuredContent",
                "error",
                "action",
                "results",
                "inputImages",
                "failure",
                "durationMs",
            ],
            ..Draft::new("tool", EventKind::ToolExecution, content)
        };
        self.push(segment, entry, draft)
    }

    fn map_turn_end(&mut self, segment: usize, entry: &Entry<'a>) -> Result<(), Error> {
        let turn_id = entry.turn_id()?;
        if self.open_turn.as_deref() == turn_id {
            self.open_turn = None;
        }
        let content = if entry.is("event", "turn_aborted") {
            json!({"type": "turn_aborted", "text": text(entry.body, "reason")})
        } else {
            let error = entry.body.get("error").filter(|error| !error.is_null());
            let Some(error) = error else {
                self.exclude("telemetry");
                return Ok(());
            };
            let message = error.get("message").and_then(Value::as_str);
            json!({"type": "turn_error", "text": message.or(error.as_str())})
        };
        let draft = Draft::new("system", EventKind::Lifecycle, content);
        self.push(segment, entry, draft)
    }

    fn map_compaction(&mut self, segment: usize, entry: &Entry<'a>) -> Result<(), Error> {
        let has_messages = self
            .events
            .iter()
            .any(|event| event.kind == EventKind::Message);
        let has_history = (has_messages || self.thread.is_base_read) && !self.thread.lacks_history;
        let recorded = text(entry.body, "message").filter(|summary| !summary.is_empty());
        if !has_history {
            self.warn(
                segment,
                entry.row.line,
                "HISTORY_MAY_BE_MISSING",
                "the rows before this compaction are not in the source",
            );
        } else if recorded.is_some() {
            self.exclude("compaction_summary");
        }
        let summary = recorded.filter(|_| !has_history);
        let content = json!({"trigger": null, "summary": summary});
        let draft = Draft::new("system", EventKind::Compaction, content);
        self.push(segment, entry, draft)
    }

    fn push(&mut self, segment: usize, entry: &Entry<'a>, draft: Draft) -> Result<(), Error> {
        let turn_id = entry.turn_id()?.or(self.current_turn);
        let number = turn_id.and_then(|id| self.turns.get(id)).copied();
        let turn = Some(number.unwrap_or(self.reached_turn)).filter(|turn| *turn > 0);
        let loses_precision = draft.lossy_fields.iter().any(|field| {
            let pointer = format!("{}/{field}", entry.pointer);
            entry.row.loses_precision(&pointer)
        });
        self.events.push(Event {
            seq: 0,
            session_id: Some(self.thread.session_id.clone()),
            source_host: None,
            source_ref: SourceRef {
                file: self.thread.files[segment].clone(),
                line: entry.row.line,
                block: None,
            },
            event_id: entry.identifier("id")?.map(str::to_owned),
            turn_id: turn.and(turn_id).map(str::to_owned),
            timestamp: identifier(entry.row, "timestamp")?.map(str::to_owned),
            role: Some(draft.role.to_owned()),
            kind: draft.kind,
            parent_id: None,
            call_id: draft.call_id.map(str::to_owned),
            content: draft.content,
            turn,
            holds_user_answer: draft.holds_user_answer,
            loses_precision,
        });
        Ok(())
    }

    fn exclude(&mut self, reason: &str) {
        self.exclusions.add(reason, 1);
    }

    fn warn(&mut self, segment: usize, line: u64, code: &'static str, text: &'static str) {
        self.warnings.push(Warning {
            code,
            file: Some(self.thread.files[segment].clone()),
            line: Some(line),
            block: None,
            subject: None,
            count: 1,
            text,
        });
    }
}

fn message_content(mut blocks: Vec<Value>) -> Value {
    match &mut blocks[..] {
        [block] if block["type"] == "text" => block["text"].take(),
        _ => Value::Array(blocks),
    }
}

fn known_blocks(
    entry: &Entry,
    place: &'static str,
    blocks: &[&Map<String, Value>],
) -> Result<Vec<Value>, Error> {
    blocks
        .iter()
        .filter(|block| rule(place, text(block, "type")).is_some())
        .map(|block| map_block(entry.row, block))
        .collect()
}

fn map_block(row: &Row, block: &Map<String, Value>) -> Result<Value, Error> {
    match text(block, "type") {
        Some("image" | "input_image") => {
            let media_type = text(block, "mimeType").or_else(|| {
                let url = text(block, "image_url")?.strip_prefix("data:")?;
                url.split_once([';', ',']).map(|(media_type, _)| media_type)
            });
            Ok(omitted_body("image", media_type, None))
        }
        Some("local_image") => Ok(omitted_body("image", None, text(block, "path"))),
        Some("encrypted_content") => Ok(omitted_body("encrypted_content", None, None)),
        _ => {
            let text = text(block, "text").ok_or_else(|| invalid_record(row.line))?;
            Ok(json!({"type": "text", "text": text}))
        }
    }
}

fn omitted_body(kind: &str, media_type: Option<&str>, path: Option<&str>) -> Value {
    let file_name = path.and_then(|path| path.rsplit(['/', '\\']).next());
    json!({
        "type": kind,
        "media_type": media_type,
        "file_name": file_name,
        "body_omitted": true,
    })
}

fn mcp_output(entry: &Entry) -> Result<Value, Error> {
    let result = entry.body.get("result").and_then(Value::as_object);
    let recorded = |key: &str| result.and_then(|result| result.get(key)).cloned();
    let mut output = Map::new();
    if result.is_some() {
        let content = known_blocks(entry, "mcp_block", &entry.mcp_blocks()?)?;
        output.insert("content".to_owned(), Value::Array(content));
    }
    let fields = [
        ("error", entry.body.get("error").cloned()),
        ("isError", recorded("isError")),
        ("structuredContent", recorded("structuredContent")),
    ];
    for (key, value) in fields {
        if let Some(value) = value {
            output.insert(key.to_owned(), sort_keys(value));
        }
    }
    if output.is_empty() {
        return Ok(Value::Null);
    }
    Ok(Value::Object(output))
}

fn image_output(entry: &Entry) -> Value {
    let has_image = entry.body.get("result").is_some_and(Value::is_string);
    let path = text(entry.body, "savedPath");
    json!({
        "failure": entry.body.get("failure").cloned().map(sort_keys),
        "result": has_image.then(|| omitted_body("image", None, path)),
        "savedPath": path,
    })
}

fn has_answers(output: &str) -> bool {
    let output: Value = serde_json::from_str(output).unwrap_or_default();
    let answers = output.get("answers").and_then(Value::as_object);
    answers.is_some_and(|answers| !answers.is_empty())
}

fn is_verified_version(version: &str) -> bool {
    let bounds = version_key(OLDEST_VERIFIED).zip(version_key(NEWEST_VERIFIED));
    let position = version_key(version).zip(bounds);
    position.is_some_and(|(version, (oldest, newest))| (oldest..=newest).contains(&version))
}

fn version_key(version: &str) -> Option<(Vec<u64>, Vec<u64>)> {
    let numbers = |text: &str| -> Option<Vec<u64>> {
        text.split('.').map(|part| part.parse().ok()).collect()
    };
    let (release, alpha) = match version.split_once("-alpha.") {
        Some((release, alpha)) => (release, numbers(alpha)?),
        None => (version, vec![u64::MAX]),
    };
    let release = numbers(release).filter(|parts| parts.len() == 3)?;
    Some((release, alpha))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::snapshot::read_source;

    fn segment(name: &str) -> Snapshot {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/codex")
            .join(format!("{name}.jsonl"));
        read_source(&path, false).unwrap()
    }

    #[test]
    fn released_images_keep_every_field_that_is_read() {
        let released = |payload: Value| {
            let mut record = Map::from_iter([("payload".to_owned(), payload)]);
            release_bodies(&mut record);
            record["payload"].take()
        };
        let blocks = |url: &str, data: &str| {
            json!([
                {"type": "input_image", "image_url": url},
                {"type": "image", "mimeType": "image/png", "data": data},
                {"type": "input_image", "image_url": "https://example.com/a,b.png"},
                {"type": "input_text", "text": "data:image/png;base64,BODY", "data": "kept"},
            ])
        };
        let full = blocks("data:image/png;base64,BODY", "BODY");
        let short = blocks("data:image/png;base64,", "");
        assert_eq!(
            released(json!({"content": full, "output": full})),
            json!({"content": short, "output": short})
        );
        assert_eq!(
            released(json!({"item": {"content": full, "result": {
                "content": full,
                "structuredContent": full,
            }}})),
            json!({"item": {"content": short, "result": {
                "content": short,
                "structuredContent": full,
            }}})
        );
        assert_eq!(
            released(json!({"item": {
                "kind": "image_gen.generation",
                "result": "BODY",
                "inputImages": ["BODY"],
            }})),
            json!({"item": {
                "kind": "image_gen.generation",
                "result": "",
                "inputImages": ["BODY"],
            }})
        );
        for untouched in [
            json!({"output": "data:image/png;base64,BODY"}),
            json!({"item": {"kind": "image_gen.generation", "result": null}}),
            json!({"item": {"kind": "web.search", "result": "BODY"}}),
        ] {
            assert_eq!(released(untouched.clone()), untouched);
        }
    }

    #[test]
    fn a_rewound_segment_continues_its_base_before_the_cut() {
        for is_base_first in [true, false] {
            let mut snapshots = vec![segment("rewind-base"), segment("rewind-segment")];
            let mut files = vec!["codex:demo-rewind:rollout", "codex:demo-rewind:rewind-1"];
            if !is_base_first {
                snapshots.reverse();
                files.reverse();
            }
            let adapted = adapt(&snapshots, Context::default()).unwrap();
            let events: Vec<_> = adapted
                .events
                .iter()
                .map(|event| (event.event_id.as_deref().unwrap(), event.turn.unwrap()))
                .collect();
            assert_eq!(events, [("u1", 1), ("a1", 1), ("u3", 2), ("a3", 2)]);
            assert_eq!(
                adapted.events[0].source_ref.file,
                "codex:demo-rewind:rollout"
            );
            assert_eq!(
                adapted.events[2].source_ref.file,
                "codex:demo-rewind:rewind-1"
            );
            let adapted_files: Vec<_> = adapted.files.iter().map(|file| &file.file).collect();
            assert_eq!(adapted_files, files);
            assert_eq!(adapted.total_turns, 2);
            assert_eq!(adapted.session.open_turn_id.as_deref(), Some("t3"));
            let mut rewound = Counts::default();
            rewound.add("inactive_branch", 7);
            rewound.add("telemetry", 7);
            assert_eq!(adapted.exclusions, rewound);
            assert!(adapted.warnings.is_empty());
        }
    }

    #[test]
    fn unlinked_files_of_one_id_are_ambiguous() {
        for other in ["rewind-base", "compacted"] {
            let snapshots = [segment("rewind-base"), segment(other)];
            let error = adapt(&snapshots, Context::default()).unwrap_err();
            assert_eq!((error.code, error.exit_code), ("AMBIGUOUS_SESSION", 3));
        }
    }

    #[test]
    fn alpha_builds_come_before_their_release() {
        for verified in [
            "0.139.0",
            "0.153.4",
            "0.171.0-alpha.13.2",
            "0.174.0-alpha.17",
        ] {
            assert!(is_verified_version(verified), "{verified}");
        }
        for other in [
            "0.138.9",
            "0.139.0-alpha.1",
            "0.174.0-alpha.17.1",
            "0.174.0",
            "1.0.0",
            "0.150",
            "0.150.0-beta.1",
        ] {
            assert!(!is_verified_version(other), "{other}");
        }
    }

    #[test]
    fn every_known_type_is_documented() {
        let document = include_str!("../../references/providers.md");
        let section = document.split("\n## Codex\n").nth(1).unwrap();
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
