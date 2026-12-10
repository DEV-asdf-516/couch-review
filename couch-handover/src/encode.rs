use std::fmt;

use serde::de::{Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Number, Value};
use toon_format::{DecodeOptions, Delimiter, EncodeOptions, Indent, ToonError};

use crate::hybrid;
use crate::model::Error;
use crate::tokens::Tokenizer;

pub const TOON_SPEC_VERSION: &str = "4.4";
pub const MIN_HYBRID_SAVING_PERCENT: usize = 1;
pub const MAX_JSON_DEPTH: usize = 520;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    #[default]
    Toon,
    Json,
    #[value(
        help = "TOON or compact JSON, whichever has fewer tokens, or a hybrid that saves at least 1 %"
    )]
    Auto,
}

#[derive(Debug)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
    pub choice: Option<Choice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub format: &'static str,
    pub tokenizer: Tokenizer,
    pub tokens: [(&'static str, usize); 3],
}

impl Choice {
    pub fn chosen_tokens(&self) -> usize {
        let chosen = self.tokens.iter().find(|(name, _)| *name == self.format);
        chosen.expect("the chosen format was counted").1
    }
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let counts = self.tokens.map(|(name, count)| format!("{name} {count}"));
        let tokenizer = self.tokenizer.name();
        write!(
            f,
            "{} ({tokenizer} tokens: {})",
            self.format,
            counts.join(", ")
        )
    }
}

pub fn encode_document(
    mut document: Value,
    format: Format,
    tokenizer: Tokenizer,
) -> Result<Encoded, Error> {
    normalize_numbers(&mut document);
    if format == Format::Auto {
        let smallest = encode_smallest(&document, tokenizer)?;
        verify(&document, &smallest.text)?;
        return Ok(Encoded {
            bytes: smallest.text.into_bytes(),
            extension: smallest.extension,
            choice: Some(smallest.choice),
        });
    }

    let toon = encode_toon(&document)?;
    verify(&document, &toon)?;
    let (extension, text) = match format {
        Format::Json => ("json", format!("{document:#}\n")),
        _ => ("toon", toon),
    };
    Ok(Encoded {
        bytes: text.into_bytes(),
        extension,
        choice: None,
    })
}

pub(crate) struct Smallest {
    pub text: String,
    pub extension: &'static str,
    pub choice: Choice,
}

pub(crate) fn encode_smallest(document: &Value, tokenizer: Tokenizer) -> Result<Smallest, Error> {
    let fields = document.as_object().ok_or_else(verify_failed)?;
    let candidates = [
        ("toon", encode_toon(document)?),
        ("json", encode_json(document)?),
        ("hybrid", hybrid::encode(fields, tokenizer)?),
    ];
    let tokens = candidates
        .each_ref()
        .map(|(name, text)| (*name, tokenizer.count(text)));
    let [(_, toon_tokens), (_, json_tokens), (_, hybrid_tokens)] = tokens;
    let pure_tokens = toon_tokens.min(json_tokens);
    let most_hybrid_tokens = pure_tokens * (100 - MIN_HYBRID_SAVING_PERCENT) / 100;

    let [toon, json, hybrid] = candidates;
    let (extension, (format, text)) = if hybrid_tokens <= most_hybrid_tokens {
        ("txt", hybrid)
    } else if json_tokens < toon_tokens {
        ("json", json)
    } else {
        ("toon", toon)
    };
    Ok(Smallest {
        text,
        extension,
        choice: Choice {
            format,
            tokenizer,
            tokens,
        },
    })
}

fn verify(document: &Value, text: &str) -> Result<(), Error> {
    if identical(document, &decode_document(text)?) {
        Ok(())
    } else {
        Err(verify_failed())
    }
}

pub fn decode_document(text: &str) -> Result<Value, Error> {
    if text.starts_with(hybrid::HEADER) {
        return hybrid::decode(text);
    }
    if text.starts_with('{') {
        return decode_json(text);
    }
    decode_toon(text)
}

pub(crate) fn encode_toon(value: &impl Serialize) -> Result<String, Error> {
    let options = EncodeOptions::new()
        .with_delimiter(Delimiter::Comma)
        .with_indent(Indent::Spaces(2));
    let mut text = toon_format::encode(value, &options).map_err(toon_error)?;
    text.push('\n');
    Ok(text)
}

pub(crate) fn decode_toon(text: &str) -> Result<Value, Error> {
    let options = DecodeOptions::new()
        .with_strict(true)
        .with_indent(Indent::Spaces(2));
    toon_format::decode(text, &options).map_err(toon_error)
}

pub(crate) fn encode_json(value: &impl Serialize) -> Result<String, Error> {
    let mut text = serde_json::to_string(value).map_err(|_| verify_failed())?;
    text.push('\n');
    Ok(text)
}

pub(crate) fn decode_json(text: &str) -> Result<Value, Error> {
    if json_depth(text) > MAX_JSON_DEPTH {
        return Err(Error::document(
            "DEPTH_EXCEEDED",
            format!("the JSON text is nested deeper than {MAX_JSON_DEPTH} levels"),
        ));
    }
    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();
    let UniqueKeys(value) =
        UniqueKeys::deserialize(&mut deserializer).map_err(|_| verify_failed())?;
    deserializer.end().map_err(|_| verify_failed())?;
    Ok(value)
}

fn json_depth(text: &str) -> usize {
    let mut depth: usize = 0;
    let mut deepest = 0;
    let mut is_in_string = false;
    let mut is_escaped = false;
    for byte in text.bytes() {
        if is_in_string {
            match byte {
                _ if is_escaped => is_escaped = false,
                b'\\' => is_escaped = true,
                b'"' => is_in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => is_in_string = true,
            b'[' | b'{' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

struct UniqueKeys(Value);

impl<'de> Deserialize<'de> for UniqueKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(UniqueKeysVisitor).map(Self)
    }
}

struct UniqueKeysVisitor;

impl<'de> Visitor<'de> for UniqueKeysVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value without repeated keys")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let mut array = Vec::new();
        while let Some(UniqueKeys(item)) = items.next_element()? {
            array.push(item);
        }
        Ok(Value::Array(array))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some((key, UniqueKeys(value))) = entries.next_entry::<String, UniqueKeys>()? {
            if object.insert(key, value).is_some() {
                return Err(A::Error::custom("repeated key"));
            }
        }
        Ok(Value::Object(object))
    }
}

pub fn to_value(document: &impl Serialize) -> Result<Value, Error> {
    serde_json::to_value(document).map_err(|_| verify_failed())
}

pub(crate) fn normalize_numbers(value: &mut Value) {
    match value {
        Value::Number(number) if number.is_f64() => {
            if let Some(integer) = number.as_f64().and_then(as_integer) {
                *number = integer;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize_numbers),
        Value::Object(map) => map.values_mut().for_each(normalize_numbers),
        _ => {}
    }
}

fn as_integer(float: f64) -> Option<Number> {
    if float.fract() != 0.0 {
        return None;
    }
    if float >= i64::MIN as f64 && float < i64::MAX as f64 {
        return Some(Number::from(float as i64));
    }
    if float > 0.0 && float < u64::MAX as f64 {
        return Some(Number::from(float as u64));
    }
    None
}

pub(crate) fn identical(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|((lk, lv), (rk, rv))| lk == rk && identical(lv, rv))
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(l, r)| identical(l, r))
        }
        _ => left == right,
    }
}

fn toon_error(error: ToonError) -> Error {
    let too_deep = matches!(
        &error,
        ToonError::InvalidStructure(message) if message.starts_with("Maximum nesting depth")
    );
    if too_deep {
        return Error::document(
            "DEPTH_EXCEEDED",
            "the document is nested deeper than the TOON library allows",
        );
    }
    verify_failed()
}

pub(crate) fn verify_failed() -> Error {
    Error::document(
        "ENCODE_VERIFY_FAILED",
        "the encoded document does not decode to the same document",
    )
}
