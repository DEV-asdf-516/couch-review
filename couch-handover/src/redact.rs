use std::collections::HashSet;
use std::fs;
use std::ops::Range;
use std::path::Path;

use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::model::{Counts, Error};

const PRIVATE_KEY: &str = concat!(
    r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----(?:",
    r"[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----",
    r"|(?:(?:\s|\\[nrt]|[0-9]+→)*[A-Za-z-]+: [^\r\n\\]*)*",
    r"(?:(?:\s|\\[nrt]|[0-9]+→)*[A-Za-z0-9+/=]{40,})+",
    r"(?:(?:\s|\\[nrt]|[0-9]+→)*[A-Za-z0-9+/=]+)?)",
);

const AUTHORIZATION_HEADER: &str = concat!(
    r#"(?i)(?:proxy-)?authorization(?:\\*["'`])?[ \t]*[:=][ \t]*(?:\\*["'`])?(?:"#,
    r"(?:digest|oauth|hawk|aws4-hmac-sha256)[ \t][^\r\n]*",
    r"|(?:basic|bearer|token|negotiate|ntlm|api-?key)[ \t]+[A-Za-z0-9._~+/=:|%@!*-]+",
    r"|(?:[A-Za-z][A-Za-z0-9_-]*[ \t]+)?[A-Za-z0-9._~+/=:|%@!*-]{8,})",
);

const BEARER_TOKEN: &str = concat!(
    r"(?i)(?-u:\b)bearer[ \t]+(?:[A-Za-z0-9._~+/=-]{16,}",
    r"|[A-Za-z._~+/=-]*[0-9][A-Za-z0-9._~+/=-]*)",
);

const API_KEY: &str = concat!(
    r"(?-u:\b)(?:sk-[A-Za-z0-9_-]{16,}",
    r"|[rs]k_(?:live|test)_[A-Za-z0-9]{10,}",
    r"|whsec_[A-Za-z0-9+/=]{16,}",
    r"|gh[pousr]_[A-Za-z0-9]{20,}",
    r"|github_pat_[A-Za-z0-9_]{20,}",
    r"|glpat-[A-Za-z0-9_-]{16,}",
    r"|xox[a-z]-[A-Za-z0-9-]{10,}",
    r"|xapp-[A-Za-z0-9-]{10,}",
    r"|(?:AKIA|ASIA)[A-Z0-9]{16}",
    r"|AIza[A-Za-z0-9_-]{35}",
    r"|ya29\.[A-Za-z0-9_-]{20,}",
    r"|GOCSPX-[A-Za-z0-9_-]{20,}",
    r"|npm_[A-Za-z0-9]{30,}",
    r"|hf_[A-Za-z0-9]{30,}",
    r"|pypi-[A-Za-z0-9_-]{30,}",
    r"|SG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}",
    r"|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]*)",
);

const CREDENTIAL_NAME: &str = concat!(
    r"(?:password|passwd|passphrase|[_-]pwd|secret",
    r"|(?:api|access|private|secret)[_-]?key|secret[_-]?key[_-]?base",
    r"|token|credentials?)(?:[_-]?[0-9]+)?",
);

#[derive(Debug)]
pub struct Redactor {
    rules: Vec<Rule>,
    pub user_rules: u64,
    pub is_disabled: bool,
}

#[derive(Debug)]
struct Rule {
    id: String,
    pattern: Option<Regex>,
    assignment: Option<Regex>,
    key: Option<Regex>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserRule {
    id: String,
    pattern: Option<String>,
    key: Option<String>,
}

impl Redactor {
    pub fn load(rule_file: Option<&Path>, is_disabled: bool) -> Result<Self, Error> {
        let mut redactor = Self::built_in();
        redactor.is_disabled = is_disabled;
        let Some(path) = rule_file else {
            return Ok(redactor);
        };
        let bytes = fs::read(path)
            .map_err(|_| invalid_rules("the --redact-rules file cannot be read".to_owned()))?;
        let user_rules: Vec<UserRule> = serde_json::from_slice(&bytes).map_err(|_| {
            invalid_rules(
                "the --redact-rules file is not a JSON array of {id, pattern} or {id, key} rules"
                    .to_owned(),
            )
        })?;

        let mut ids: HashSet<String> = redactor.rules.iter().map(|rule| rule.id.clone()).collect();
        let mut rules = Vec::new();
        for (index, user_rule) in user_rules.into_iter().enumerate() {
            let position = index + 1;
            if !ids.insert(user_rule.id.clone()) {
                return Err(invalid_rules(format!(
                    "redaction rule {position} repeats a rule id"
                )));
            }
            let rule = user_rule.compile();
            rules.push(
                rule.ok_or_else(|| {
                    invalid_rules(format!("redaction rule {position} is not valid"))
                })?,
            );
        }
        redactor.user_rules = rules.len() as u64;
        rules.append(&mut redactor.rules);
        redactor.rules = rules;
        Ok(redactor)
    }

    pub fn built_in() -> Self {
        let pattern = |id: &str, pattern: &str| Rule {
            id: id.to_owned(),
            pattern: Some(built_in_regex(pattern)),
            assignment: None,
            key: None,
        };
        Self {
            rules: vec![
                pattern("private-key", PRIVATE_KEY),
                pattern("authorization-header", AUTHORIZATION_HEADER),
                pattern("bearer-token", BEARER_TOKEN),
                pattern("api-key", API_KEY),
                Rule {
                    id: "credential-assignment".to_owned(),
                    pattern: None,
                    assignment: Some(built_in_regex(&assignment_pattern(CREDENTIAL_NAME))),
                    key: None,
                },
                Rule {
                    id: "credential-key".to_owned(),
                    pattern: None,
                    assignment: None,
                    key: Some(built_in_regex(&format!(
                        "(?i)(?:{CREDENTIAL_NAME}|authorization)$"
                    ))),
                },
            ],
            user_rules: 0,
            is_disabled: false,
        }
    }

    pub fn text(&self, text: &str) -> String {
        self.redact(text, &[], &mut Counts::default())
            .unwrap_or_else(|| text.to_owned())
    }

    pub fn document(&self, document: &mut Value) -> Result<(), Error> {
        let mut walk = Walk {
            redactor: self,
            counts: Counts::default(),
            has_changed: false,
        };
        let mut records = 0;
        let Some(sections) = document.as_object_mut() else {
            return Ok(());
        };
        for (name, section) in sections.iter_mut() {
            match (name.as_str(), section) {
                ("statistics", _) => {}
                ("events", Value::Array(events)) => {
                    for event in events {
                        walk.has_changed = false;
                        walk.event(event)?;
                        records += u64::from(walk.has_changed);
                    }
                }
                (name, section) => walk.metadata(name, section),
            }
        }
        document["statistics"]["redacted_records"] = json!(records);
        document["statistics"]["redactions"] = json!(walk.counts);
        Ok(())
    }

    fn redact(&self, text: &str, key_rules: &[usize], counts: &mut Counts) -> Option<String> {
        if self.is_disabled {
            return None;
        }
        let mut taken: Vec<(Range<usize>, &str)> = Vec::new();
        for (index, rule) in self.rules.iter().enumerate() {
            let found = rule.find(text, key_rules.contains(&index));
            let free = uncovered(&taken, found);
            if free.is_empty() {
                continue;
            }
            counts.add(&rule.id, free.len() as u64);
            taken.extend(free.into_iter().map(|range| (range, rule.id.as_str())));
            taken.sort_by_key(|(range, _)| range.start);
        }
        if taken.is_empty() {
            return None;
        }

        let mut redacted = String::new();
        let mut position = 0;
        for (range, id) in taken {
            redacted.push_str(&text[position..range.start]);
            redacted.push_str(&format!("[REDACTED:{id}]"));
            position = range.end;
        }
        redacted.push_str(&text[position..]);
        Some(redacted)
    }
}

impl UserRule {
    fn compile(self) -> Option<Rule> {
        let is_plain_id = (1..=64).contains(&self.id.len())
            && self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
        if !is_plain_id {
            return None;
        }
        match (self.pattern, self.key) {
            (Some(pattern), None) => {
                let pattern = Regex::new(&pattern).ok()?;
                (!pattern.is_match("")).then_some(Rule {
                    id: self.id,
                    pattern: Some(pattern),
                    assignment: None,
                    key: None,
                })
            }
            (None, Some(key)) if !key.is_empty() => {
                let name = regex::escape(&key);
                let assignment = assignment_pattern(&format!("(?:^|[^A-Za-z0-9_-]){name}"));
                Some(Rule {
                    id: self.id,
                    pattern: None,
                    assignment: Some(Regex::new(&assignment).ok()?),
                    key: Some(Regex::new(&format!("(?i)^{name}$")).ok()?),
                })
            }
            _ => None,
        }
    }
}

impl Rule {
    fn find(&self, text: &str, is_under_key: bool) -> Vec<Range<usize>> {
        if is_under_key {
            return std::iter::once(0..text.len()).collect();
        }
        if let Some(pattern) = &self.pattern {
            return pattern.find_iter(text).map(|found| found.range()).collect();
        }
        let assignment = self.assignment.as_ref();
        assignment.map_or_else(Vec::new, |assignment| assigned_values(assignment, text))
    }
}

struct Walk<'a> {
    redactor: &'a Redactor,
    counts: Counts,
    has_changed: bool,
}

impl Walk<'_> {
    fn metadata(&mut self, name: &str, value: &mut Value) {
        const FIXED: [&str; 10] = [
            "exporter_version",
            "toon_spec_version",
            "provider",
            "compression",
            "source_host",
            "support_status",
            "relation",
            "status",
            "code",
            "kind",
        ];
        match value {
            Value::String(text) if !FIXED.contains(&name) => self.string(text, &[]),
            Value::Array(items) => items.iter_mut().for_each(|item| self.metadata(name, item)),
            Value::Object(fields) => fields
                .iter_mut()
                .for_each(|(name, field)| self.metadata(name, field)),
            _ => {}
        }
    }

    fn event(&mut self, event: &mut Value) -> Result<(), Error> {
        let line = event["source_ref"]["line"].clone();
        let Some(fields) = event.as_object_mut() else {
            return Ok(());
        };
        for (name, field) in fields.iter_mut() {
            if name != "content" {
                self.metadata(name, field);
                continue;
            }
            self.content(field).map_err(|KeyCollision| {
                Error::document(
                    "REDACTION_KEY_COLLISION",
                    format!("redaction makes two keys of one object equal, line {line}"),
                )
            })?;
        }
        Ok(())
    }

    fn content(&mut self, content: &mut Value) -> Result<(), KeyCollision> {
        match content {
            Value::Object(fields) => self.labelled(fields),
            Value::Array(blocks) => blocks.iter_mut().try_for_each(|block| self.content(block)),
            other => self.provider_value(other, &[]),
        }
    }

    fn labelled(&mut self, fields: &mut Map<String, Value>) -> Result<(), KeyCollision> {
        const FIXED: [&str; 1] = ["type"];
        const LABELS: [&str; 12] = [
            "type",
            "text",
            "media_type",
            "file_name",
            "body_omitted",
            "name",
            "input",
            "status",
            "output",
            "trigger",
            "summary",
            "tool_name",
        ];
        let mut redacted = Map::new();
        for (key, mut value) in std::mem::take(fields) {
            if !LABELS.contains(&key.as_str()) {
                self.provider_field(key, value, &[], &mut redacted)?;
                continue;
            }
            match (key.as_str(), &mut value) {
                (name, Value::String(_)) if FIXED.contains(&name) => {}
                ("output" | "summary", Value::Array(_)) => self.content(&mut value)?,
                _ => self.provider_value(&mut value, &[])?,
            }
            redacted.insert(key, value);
        }
        *fields = redacted;
        Ok(())
    }

    fn provider_value(
        &mut self,
        value: &mut Value,
        key_rules: &[usize],
    ) -> Result<(), KeyCollision> {
        match value {
            Value::String(text) => self.string(text, key_rules),
            Value::Array(items) => {
                for item in items {
                    self.provider_value(item, key_rules)?;
                }
            }
            Value::Object(fields) => {
                let recorded: Vec<String> = fields.keys().cloned().collect();
                let mut redacted = Map::new();
                for (key, value) in std::mem::take(fields) {
                    self.provider_field(key, value, key_rules, &mut redacted)?;
                }
                if redacted.keys().ne(recorded.iter()) {
                    let mut entries: Vec<(String, Value)> = redacted.into_iter().collect();
                    entries.sort_by(|(left, _), (right, _)| left.cmp(right));
                    redacted = entries.into_iter().collect();
                }
                *fields = redacted;
            }
            _ => {}
        }
        Ok(())
    }

    fn provider_field(
        &mut self,
        mut key: String,
        mut value: Value,
        key_rules: &[usize],
        fields: &mut Map<String, Value>,
    ) -> Result<(), KeyCollision> {
        let mut key_rules = key_rules.to_vec();
        for (index, rule) in self.redactor.rules.iter().enumerate() {
            if rule.key.as_ref().is_some_and(|name| name.is_match(&key)) {
                key_rules.push(index);
            }
        }
        self.provider_value(&mut value, &key_rules)?;
        self.string(&mut key, &[]);
        match fields.insert(key, value) {
            None => Ok(()),
            Some(_) => Err(KeyCollision),
        }
    }

    fn string(&mut self, text: &mut String, key_rules: &[usize]) {
        if let Some(redacted) = self.redactor.redact(text, key_rules, &mut self.counts) {
            *text = redacted;
            self.has_changed = true;
        }
    }
}

struct KeyCollision;

fn assignment_pattern(name: &str) -> String {
    let quote = r#"(?:\\*["'`])?"#;
    format!(r"(?i)(?:{name}{quote}[ \t]*(?::=|=>|[:=])[ \t]*|--(?:[a-z0-9]+-)*{name}[ \t]+){quote}")
}

fn assigned_values(assignment: &Regex, text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut values = Vec::new();
    let mut position = 0;
    while let Some(found) = assignment.find_at(text, position) {
        position = found.end();
        let start = found.end();
        let is_comparison_or_path = matches!(bytes.get(start), Some(b'=' | b':'));
        if is_comparison_or_path {
            continue;
        }
        let quote = bytes[start - 1];
        let end = if matches!(quote, b'"' | b'\'' | b'`') {
            quoted_end(bytes, start, quote)
        } else {
            unquoted_end(text, start)
        };
        if end > start {
            values.push(start..end);
            position = end;
        }
    }
    values
}

fn quoted_end(bytes: &[u8], start: usize, quote: u8) -> usize {
    let backslashes = |end: usize, floor: usize| {
        let before = bytes[floor..end].iter().rev();
        before.take_while(|byte| **byte == b'\\').count()
    };
    let level = backslashes(start - 1, 0);
    for (position, byte) in bytes.iter().enumerate().skip(start) {
        if *byte == b'\n' {
            return position;
        }
        if *byte == quote {
            let escapes = backslashes(position, start);
            if escapes <= level {
                return position - escapes;
            }
        }
    }
    bytes.len()
}

fn unquoted_end(text: &str, start: usize) -> usize {
    let value = text[start..]
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`'))
        .next()
        .unwrap_or_default();
    start + value.trim_end_matches('\\').len()
}

fn uncovered(taken: &[(Range<usize>, &str)], found: Vec<Range<usize>>) -> Vec<Range<usize>> {
    let mut free = Vec::new();
    let mut first = 0;
    for range in found {
        while first < taken.len() && taken[first].0.end <= range.start {
            first += 1;
        }
        let mut start = range.start;
        for (covered, _) in &taken[first..] {
            if covered.start >= range.end {
                break;
            }
            if start < covered.start {
                free.push(start..covered.start);
            }
            start = start.max(covered.end);
        }
        if start < range.end {
            free.push(start..range.end);
        }
    }
    free
}

fn built_in_regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a built-in redaction pattern compiles")
}

fn invalid_rules(message: String) -> Error {
    Error::usage("INVALID_REDACT_RULES", message)
}
