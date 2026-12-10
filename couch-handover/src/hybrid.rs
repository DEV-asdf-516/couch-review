use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

use crate::encode::{decode_json, decode_toon, encode_json, encode_toon, verify_failed};
use crate::model::Error;
use crate::tokens::Tokenizer;

pub const HEADER: &str = "#couch-hybrid 1: a line starting with \"{\" is JSON, other lines are TOON; events parts join in order\n";
pub const EVENTS_PER_BLOCK: usize = 4;
const EVENTS: &str = "events";

#[derive(Clone, Copy, Serialize)]
#[serde(untagged)]
enum Content<'a> {
    Field(&'a Value),
    Events(&'a [Value]),
}

#[derive(Default)]
struct Block<'a> {
    is_json: bool,
    fields: Vec<(&'a str, Content<'a>)>,
}

impl Serialize for Block<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.fields.len()))?;
        for (key, content) in &self.fields {
            map.serialize_entry(key, content)?;
        }
        map.end()
    }
}

pub fn encode(document: &Map<String, Value>, tokenizer: Tokenizer) -> Result<String, Error> {
    let mut blocks: Vec<Block> = Vec::new();
    for (key, value) in document {
        let events = value.as_array().filter(|_| key == EVENTS);
        let Some(events) = events.filter(|events| !events.is_empty()) else {
            let field = (key.as_str(), Content::Field(value));
            let is_json = is_smaller_as_json(field, tokenizer)?;
            block_of(&mut blocks, is_json).fields.push(field);
            continue;
        };
        let mut start = 0;
        let mut open_block = None;
        for (index, part) in events.chunks(EVENTS_PER_BLOCK).enumerate() {
            let is_json = is_smaller_as_json((key, Content::Events(part)), tokenizer)?;
            let end = index * EVENTS_PER_BLOCK + part.len();
            let block = block_of(&mut blocks, is_json);
            if open_block == Some(is_json) {
                block.fields.pop();
            } else {
                start = end - part.len();
            }
            block
                .fields
                .push((key, Content::Events(&events[start..end])));
            open_block = Some(is_json);
        }
    }

    let mut text = HEADER.to_owned();
    for block in &blocks {
        text.push_str(&if block.is_json {
            encode_json(block)?
        } else {
            encode_toon(block)?
        });
    }
    Ok(text)
}

fn is_smaller_as_json(field: (&str, Content), tokenizer: Tokenizer) -> Result<bool, Error> {
    let block = Block {
        is_json: false,
        fields: vec![field],
    };
    let toon = tokenizer.count(&encode_toon(&block)?);
    let json = tokenizer.count(&encode_json(&block)?);
    Ok(json < toon)
}

fn block_of<'a, 'b>(blocks: &'b mut Vec<Block<'a>>, is_json: bool) -> &'b mut Block<'a> {
    if blocks.last().is_none_or(|block| block.is_json != is_json) {
        blocks.push(Block {
            is_json,
            fields: Vec::new(),
        });
    }
    blocks.last_mut().expect("a block was pushed")
}

pub fn decode(text: &str) -> Result<Value, Error> {
    let mut rest = text.strip_prefix(HEADER).ok_or_else(verify_failed)?;
    let mut document = Map::new();
    while !rest.is_empty() {
        let is_json = rest.starts_with('{');
        let end = if is_json {
            rest.find('\n').map(|index| index + 1)
        } else {
            rest.find("\n{").map(|index| index + 1)
        };
        let (block, following) = rest.split_at(end.unwrap_or(rest.len()));
        let fields = if is_json {
            decode_json(block)?
        } else {
            decode_toon(block)?
        };
        let Value::Object(fields) = fields else {
            return Err(verify_failed());
        };
        for (key, value) in fields {
            add_field(&mut document, key, value)?;
        }
        rest = following;
    }
    Ok(Value::Object(document))
}

fn add_field(document: &mut Map<String, Value>, key: String, value: Value) -> Result<(), Error> {
    if !document.contains_key(&key) {
        document.insert(key, value);
        return Ok(());
    }
    let is_last = document.keys().next_back() == Some(&key);
    if key != EVENTS || !is_last {
        return Err(verify_failed());
    }
    let (Some(Value::Array(events)), Value::Array(part)) = (document.get_mut(&key), value) else {
        return Err(verify_failed());
    };
    events.extend(part);
    Ok(())
}
