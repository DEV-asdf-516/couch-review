use std::collections::HashMap;
use std::fmt;
use std::ops::Range;

use clap::ValueEnum;
use serde_json::{Map, Value, json};

use crate::encode::{
    Smallest, decode_document, decode_json, encode_json, encode_smallest, encode_toon, identical,
    normalize_numbers, verify_failed,
};
use crate::model::{Error, Event};
use crate::output::{OutputFile, sha256};
use crate::tokens::Tokenizer;

pub const MANIFEST_VERSION: u32 = 1;
pub const MANIFEST_NAME: &str = "manifest.json";
const EVENTS: &str = "events";
const REPEATED_FIELDS: [&str; 3] = ["schema_version", "provider", "root_session_id"];
const MOST_ESTIMATED_BUDGETS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Boundary {
    Event,
    ToolGroup,
    Turn,
}

#[derive(Debug)]
pub struct Partition {
    pub files: Vec<OutputFile>,
    pub manifest_sha256: String,
    pub summary: Summary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub parts: usize,
    pub tokenizer: Tokenizer,
    pub total_tokens: usize,
    pub largest_tokens: usize,
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({} tokens: total {}, largest {})",
            self.parts,
            self.tokenizer.name(),
            self.total_tokens,
            self.largest_tokens
        )
    }
}

pub fn boundaries(events: &[Event]) -> Vec<Boundary> {
    let key_of = |event: &Event| event.call_id.clone().map(|call_id| (event.turn, call_id));
    let mut last_uses = HashMap::new();
    for (index, event) in events.iter().enumerate() {
        if let Some(key) = key_of(event) {
            last_uses.insert(key, index);
        }
    }

    let mut group_end = 0;
    let mut boundaries = Vec::with_capacity(events.len());
    for (index, event) in events.iter().enumerate() {
        let starts_turn = index == 0 || events[index - 1].turn != event.turn;
        boundaries.push(if starts_turn {
            Boundary::Turn
        } else if index > group_end {
            Boundary::ToolGroup
        } else {
            Boundary::Event
        });
        let last_use = key_of(event).and_then(|key| last_uses.get(&key).copied());
        group_end = group_end.max(last_use.unwrap_or(index));
    }
    boundaries
}

pub fn split(
    mut document: Value,
    boundaries: &[Boundary],
    budget: usize,
    tokenizer: Tokenizer,
) -> Result<Partition, Error> {
    normalize_numbers(&mut document);
    let document_sha256 = sha256(encode_toon(&document)?.as_bytes());
    let fields = document.as_object().ok_or_else(verify_failed)?;
    let splitter = Splitter::new(fields, boundaries, budget, tokenizer)?;

    let mut files = Vec::new();
    let mut entries = Vec::new();
    let mut summary = Summary {
        parts: 0,
        tokenizer,
        total_tokens: 0,
        largest_tokens: 0,
    };
    let mut start = 0;
    loop {
        summary.parts += 1;
        let (end, part) = splitter.next_part(summary.parts, start)?;
        let name = format!("part-{:04}.{}", summary.parts, part.extension);
        let bytes = part.text.into_bytes();
        let tokens = part.choice.chosen_tokens();
        summary.total_tokens += tokens;
        summary.largest_tokens = summary.largest_tokens.max(tokens);

        let file = OutputFile { name, bytes };
        let events = &splitter.events[start..end];
        entries.push(part_entry(&file, events, &json!(tokens)));
        files.push(file);
        start = end;
        if start == splitter.events.len() {
            break;
        }
    }

    let tokenizer = json!(tokenizer.name());
    let manifest = manifest_of(
        &tokenizer,
        &json!(budget),
        &document_sha256,
        fields,
        &entries,
    );
    let bytes = format!("{manifest:#}\n").into_bytes();
    let manifest_sha256 = sha256(&bytes);
    files.push(OutputFile {
        name: MANIFEST_NAME.to_owned(),
        bytes,
    });

    if !identical(&document, &restore(&files)?) {
        return Err(verify_failed());
    }
    Ok(Partition {
        files,
        manifest_sha256,
        summary,
    })
}

pub fn restore(files: &[OutputFile]) -> Result<Value, Error> {
    let file = |name: &str| files.iter().find(|file| file.name == name);
    let manifest = file(MANIFEST_NAME).ok_or_else(verify_failed)?;
    let manifest = decode_json(text_of(&manifest.bytes)?)?;
    if manifest["manifest_version"] != MANIFEST_VERSION {
        return Err(verify_failed());
    }
    let head = manifest["document"].as_object().ok_or_else(verify_failed)?;
    let mut document = head.clone();
    let entries = manifest["parts"].as_array().ok_or_else(verify_failed)?;
    if entries.len() + 1 != files.len() {
        return Err(verify_failed());
    }

    let mut events: Vec<Value> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let name = entry["file"].as_str().ok_or_else(verify_failed)?;
        let file = file(name).ok_or_else(verify_failed)?;
        if entry["sha256"] != sha256(&file.bytes) {
            return Err(verify_failed());
        }
        let Value::Object(mut part) = decode_document(text_of(&file.bytes)?)? else {
            return Err(verify_failed());
        };
        let Some(Value::Array(part_events)) = part.shift_remove(EVENTS) else {
            return Err(verify_failed());
        };
        let expected_entry = part_entry(file, &part_events, &entry["tokens"]);
        if part != part_head(head, index + 1) || *entry != expected_entry {
            return Err(verify_failed());
        }
        events.extend(part_events);
    }
    document.insert(EVENTS.to_owned(), Value::Array(events));

    let document = Value::Object(document);
    let document_sha256 = sha256(encode_toon(&document)?.as_bytes());
    let (tokenizer, budget) = (&manifest["tokenizer"], &manifest["token_budget"]);
    if manifest != manifest_of(tokenizer, budget, &document_sha256, head, entries) {
        return Err(verify_failed());
    }
    Ok(document)
}

pub(crate) fn check_unchanged(files: &[OutputFile]) -> Result<(), Error> {
    restore(files)?;
    let file = |name: &str| files.iter().find(|file| file.name == name);
    let manifest = file(MANIFEST_NAME).ok_or_else(verify_failed)?;
    let manifest = decode_json(text_of(&manifest.bytes)?)?;
    let tokenizer = manifest["tokenizer"].as_str().ok_or_else(verify_failed)?;
    let tokenizer = Tokenizer::from_str(tokenizer, false).map_err(|_| verify_failed())?;
    let budget = manifest["token_budget"]
        .as_u64()
        .ok_or_else(verify_failed)?;
    for entry in manifest["parts"].as_array().ok_or_else(verify_failed)? {
        let part = entry["file"].as_str().and_then(file);
        let part = part.ok_or_else(verify_failed)?;
        let tokens = tokenizer.count(text_of(&part.bytes)?) as u64;
        if entry["tokens"] != tokens || tokens > budget {
            return Err(verify_failed());
        }
    }
    Ok(())
}

fn part_entry(file: &OutputFile, events: &[Value], tokens: &Value) -> Value {
    let format = match file.name.rsplit_once('.') {
        Some((_, "txt")) => "hybrid",
        Some((_, extension)) => extension,
        None => "",
    };
    let first = events.first().unwrap_or(&Value::Null);
    let last = events.last().unwrap_or(&Value::Null);
    json!({
        "file": file.name,
        "format": format,
        "seq_from": first["seq"],
        "seq_to": last["seq"],
        "turn_id_from": first["turn_id"],
        "turn_id_to": last["turn_id"],
        "tokens": tokens,
        "sha256": sha256(&file.bytes),
    })
}

fn manifest_of(
    tokenizer: &Value,
    budget: &Value,
    document_sha256: &str,
    fields: &Map<String, Value>,
    entries: &[Value],
) -> Value {
    let head: Map<String, Value> = fields
        .iter()
        .filter(|(name, _)| *name != EVENTS)
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    json!({
        "manifest_version": MANIFEST_VERSION,
        "tokenizer": tokenizer,
        "token_budget": budget,
        "document_sha256": document_sha256,
        "document": head,
        "parts": entries,
    })
}

pub fn is_output_name(name: &str) -> bool {
    if name == MANIFEST_NAME {
        return true;
    }
    let numbered = name.strip_prefix("part-");
    numbered
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(number, extension)| {
            number.len() >= 4
                && number.bytes().all(|byte| byte.is_ascii_digit())
                && matches!(extension, "toon" | "json" | "txt")
        })
}

struct Splitter<'a> {
    fields: &'a Map<String, Value>,
    events: &'a [Value],
    boundaries: &'a [Boundary],
    estimated_ends: Vec<usize>,
    budget: usize,
    tokenizer: Tokenizer,
}

impl<'a> Splitter<'a> {
    fn new(
        fields: &'a Map<String, Value>,
        boundaries: &'a [Boundary],
        budget: usize,
        tokenizer: Tokenizer,
    ) -> Result<Self, Error> {
        let events = fields.get(EVENTS).and_then(Value::as_array);
        let events = events.ok_or_else(verify_failed)?;
        if events.len() != boundaries.len() {
            return Err(verify_failed());
        }
        let mut estimated_ends = Vec::with_capacity(events.len() + 1);
        let mut total = 0;
        estimated_ends.push(total);
        for event in events {
            total += tokenizer.count(&encode_json(event)?);
            estimated_ends.push(total);
        }
        Ok(Self {
            fields,
            events,
            boundaries,
            estimated_ends,
            budget,
            tokenizer,
        })
    }

    fn next_part(&self, number: usize, start: usize) -> Result<(usize, Smallest), Error> {
        for level in [Boundary::Turn, Boundary::ToolGroup, Boundary::Event] {
            if let Some(found) = self.longest_part(number, start, level)? {
                return Ok(found);
            }
        }

        let end = self.events.len().min(start + 1);
        let part = self.encode(number, start..end)?;
        let tokens = part.choice.chosen_tokens();
        if tokens <= self.budget {
            return Ok((end, part));
        }
        let subject = match self.events.get(start) {
            Some(event) => format!(
                "event {} ({} line {}) alone",
                event["seq"],
                event["source_ref"]["file"].as_str().unwrap_or("-"),
                event["source_ref"]["line"]
            ),
            None => "a part without events".to_owned(),
        };
        Err(Error::document(
            "TOKEN_BUDGET_EXCEEDED",
            format!(
                "{subject} needs {tokens} tokens, more than --split-tokens {}; nothing is cut",
                self.budget
            ),
        ))
    }

    fn longest_part(
        &self,
        number: usize,
        start: usize,
        level: Boundary,
    ) -> Result<Option<(usize, Smallest)>, Error> {
        let estimate = |end: usize| self.estimated_ends[end] - self.estimated_ends[start];
        let most_estimated = self.budget.saturating_mul(MOST_ESTIMATED_BUDGETS);
        let is_allowed = |end: &usize| self.boundaries.get(*end).is_none_or(|b| *b >= level);
        let ends: Vec<usize> = (start + 1..=self.events.len())
            .take_while(|end| estimate(*end) <= most_estimated)
            .filter(is_allowed)
            .collect();

        let mut longest: Option<(usize, Smallest)> = None;
        let mut unfit = ends.len();
        let mut step = 1;
        let mut probe = ends
            .partition_point(|end| estimate(*end) <= self.budget)
            .saturating_sub(1);
        while longest.as_ref().map_or(0, |(index, _)| index + 1) < unfit {
            let part = self.encode(number, start..ends[probe])?;
            if part.choice.chosen_tokens() <= self.budget {
                longest = Some((probe, part));
            } else {
                unfit = probe;
            }
            probe = match &longest {
                None => unfit.saturating_sub(step),
                Some((index, _)) if unfit == ends.len() => (index + step).min(unfit - 1),
                Some((index, _)) => index + (unfit - index) / 2,
            };
            step *= 2;
        }
        Ok(longest.map(|(index, part)| (ends[index], part)))
    }

    fn encode(&self, number: usize, range: Range<usize>) -> Result<Smallest, Error> {
        let mut part = part_head(self.fields, number);
        part.insert(EVENTS.to_owned(), self.events[range].into());
        encode_smallest(&Value::Object(part), self.tokenizer)
    }
}

fn part_head(document: &Map<String, Value>, number: usize) -> Map<String, Value> {
    let mut head: Map<String, Value> = REPEATED_FIELDS
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), document.get(*name)?.clone())))
        .collect();
    head.insert("part".to_owned(), number.into());
    head
}

fn text_of(bytes: &[u8]) -> Result<&str, Error> {
    std::str::from_utf8(bytes).map_err(|_| verify_failed())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EventKind, SourceRef};

    fn event(turn: Option<u64>, call_id: Option<&str>) -> Event {
        Event {
            seq: 0,
            session_id: None,
            source_host: None,
            source_ref: SourceRef {
                file: String::new(),
                line: 1,
                block: None,
            },
            event_id: None,
            turn_id: None,
            timestamp: None,
            role: None,
            kind: EventKind::Message,
            parent_id: None,
            call_id: call_id.map(str::to_owned),
            content: Value::Null,
            turn,
            holds_user_answer: false,
            loses_precision: false,
        }
    }

    #[test]
    fn linked_events_of_one_turn_are_a_group() {
        use Boundary::{Event as E, ToolGroup as G, Turn as T};

        let cases = [
            (None, None, T),
            (None, None, G),
            (Some(1), None, T),
            (Some(1), Some("a"), G),
            (Some(1), Some("b"), E),
            (Some(1), Some("a"), E),
            (Some(1), None, E),
            (Some(1), Some("b"), E),
            (Some(1), Some("open"), G),
            (Some(1), None, G),
            (Some(1), Some("c"), G),
            (Some(2), None, T),
            (Some(2), None, G),
            (Some(2), Some("c"), G),
        ];
        let events: Vec<Event> = cases
            .iter()
            .map(|(turn, id, _)| event(*turn, *id))
            .collect();
        let expected: Vec<Boundary> = cases.iter().map(|(_, _, boundary)| *boundary).collect();
        assert_eq!(boundaries(&events), expected);
        assert!(boundaries(&[]).is_empty());
    }

    #[test]
    fn only_written_names_are_output_names() {
        for name in [
            "manifest.json",
            "part-0001.toon",
            "part-12345.json",
            "part-0002.txt",
        ] {
            assert!(is_output_name(name), "{name}");
        }
        for name in [
            "notes.txt",
            "part-1.toon",
            "part-0001.md",
            "part-0001",
            "part-00a1.txt",
            "part-0001.toon.json",
            "Manifest.json",
        ] {
            assert!(!is_output_name(name), "{name}");
        }
    }
}
