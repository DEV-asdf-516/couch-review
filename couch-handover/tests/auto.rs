use std::path::Path;
use std::process::{Command, Output};
use std::thread;

use couch_handover::encode::{Encoded, Format, MAX_JSON_DEPTH, decode_document, encode_document};
use couch_handover::hybrid;
use couch_handover::tokens::Tokenizer;
use serde_json::{Value, json};

const TOKENIZER: Tokenizer = Tokenizer::O200kBase;
const DEEPEST_TOON: usize = 257;
const MAIN_THREAD_STACK: usize = 8 << 20;

fn encode(document: &Value) -> Encoded {
    encode_document(document.clone(), Format::Auto, TOKENIZER).unwrap()
}

fn message(number: usize) -> Value {
    json!({"seq": number, "role": "user", "content": format!("text {number}"), "parent": null})
}

fn tool_call(number: usize) -> Value {
    let edits = json!([{"old": "a\"b", "new": ["c", {"d": null}]}, {"at": {"line": 3}}]);
    json!({"seq": number, "role": "assistant", "content": {"input": {"edits": edits}}})
}

fn mixed_events() -> Value {
    let events: Vec<Value> = (0..40)
        .map(|number| match number / 10 % 2 {
            0 => message(number),
            _ => tool_call(number),
        })
        .collect();
    json!({"schema_version": 1, "warnings": [], "events": events})
}

fn run(provider: &str, fixture: &str, arguments: &[&str]) -> Output {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(fixture);
    Command::new(env!("CARGO_BIN_EXE_couch-handover"))
        .env_clear()
        .args(["--provider", provider, "--stdout", "--input"])
        .arg(path)
        .args(arguments)
        .output()
        .unwrap()
}

#[test]
fn the_format_with_the_fewest_tokens_is_chosen() {
    let messages: Vec<Value> = (0..40).map(message).collect();
    let calls: Vec<Value> = (0..40).map(tool_call).collect();
    let documents = [
        ("toon", "toon", json!({"events": messages})),
        ("json", "json", json!({"events": calls})),
        ("hybrid", "txt", mixed_events()),
    ];
    for (expected, extension, document) in documents {
        let encoded = encode(&document);
        assert_eq!(encoded.extension, extension);
        let choice = encoded.choice.unwrap();
        assert_eq!(choice.format, expected, "{choice}");

        let fewest = choice.tokens.iter().map(|(_, count)| *count).min().unwrap();
        let text = String::from_utf8(encoded.bytes).unwrap();
        assert_eq!(TOKENIZER.count(&text), fewest, "{choice}");
        assert!(choice.tokens.contains(&(expected, fewest)), "{choice}");
        let decoded = decode_document(&text).unwrap();
        assert_eq!(decoded.to_string(), document.to_string());
    }
}

#[test]
fn equal_counts_choose_toon() {
    let choice = encode(&json!({"a": "b: c"})).choice.unwrap();
    assert_eq!(choice.tokens[0].1, choice.tokens[1].1, "{choice}");
    assert_eq!(choice.format, "toon");
}

#[test]
fn a_hybrid_that_saves_less_than_one_percent_is_not_chosen() {
    let mut document = mixed_events();
    document["note"] = json!("word ".repeat(20_000));
    let choice = encode(&document).choice.unwrap();
    let [toon, json, hybrid] = choice.tokens.map(|(_, count)| count);
    assert!(hybrid < json && json < toon, "{choice}");
    assert_eq!(choice.format, "json", "{choice}");
}

#[test]
fn every_part_boundary_keeps_the_event_order() {
    for count in 0..=13 {
        for pattern in 0..8 {
            let events: Vec<Value> = (0..count)
                .map(|number| match pattern >> (number / 4 % 3) & 1 {
                    0 => message(number),
                    _ => tool_call(number),
                })
                .collect();
            let document = json!({"first": {"a": [1, 2]}, "events": events, "": "{\n{", "last": 1});
            let text = hybrid::encode(document.as_object().unwrap(), TOKENIZER).unwrap();
            let decoded = hybrid::decode(&text).unwrap();
            assert_eq!(decoded.to_string(), document.to_string(), "{text}");
        }
    }
}

#[test]
fn a_damaged_hybrid_document_is_rejected() {
    let header = hybrid::HEADER;
    for blocks in [
        "a: 1\n{\"a\":2}\n",
        "events[1]: 1\n{\"a\":2}\nevents[1]: 2\n",
        "events: 1\n{\"events\":[2]}\n",
        "{\"a\":1\n",
        "{\"a\":1} 2\n",
        "events[2]: 1\n",
        "{\"a\":1,\"a\":1}\n",
        "{\"events\":[1],\"events\":[2]}\n",
        "{\"events\":[{\"a\":{\"b\":1,\"\\u0062\":2}}]}\n",
        "a: 1\na: 2\n",
    ] {
        let error = hybrid::decode(&format!("{header}{blocks}")).unwrap_err();
        assert_eq!(error.code, "ENCODE_VERIFY_FAILED", "{blocks}");
    }
    assert!(hybrid::decode("#couch-hybrid 2\na: 1\n").is_err());
}

#[test]
fn a_json_document_with_a_repeated_key_is_rejected() {
    for text in [r#"{"a":1,"a":2}"#, r#"{"a":[{"b":null,"b":null}]}"#] {
        let error = decode_document(text).unwrap_err();
        assert_eq!(error.code, "ENCODE_VERIFY_FAILED", "{text}");
    }
}

#[test]
fn json_values_are_decoded_unchanged() {
    let text = concat!(
        r#"{"a":[null,true,-1,18446744073709551615,-0.0,0.1,1e300,"","\u00e9\n"],"#,
        r#""b":{"a":{},"c":[]}}"#
    );
    let expected: Value = serde_json::from_str(text).unwrap();
    let decoded = decode_document(text).unwrap();
    assert_eq!(decoded.to_string(), expected.to_string());
}

#[test]
fn the_deepest_toon_document_is_also_exported() {
    let deepest = (0..DEEPEST_TOON).fold(json!(1), |inner, _| json!({"a": inner}));
    let text = String::from_utf8(encode(&deepest).bytes).unwrap();
    assert_eq!(decode_document(&text).unwrap(), deepest);
    let text = hybrid::encode(deepest.as_object().unwrap(), TOKENIZER).unwrap();
    assert_eq!(hybrid::decode(&text).unwrap(), deepest);
}

#[test]
fn a_table_nested_in_the_deepest_object_is_also_exported() {
    let check = || {
        let nest = |levels: usize, inner| (0..levels).fold(inner, |inner, _| json!({"a": inner}));
        let rows = json!([nest(DEEPEST_TOON, json!(1)), nest(DEEPEST_TOON, json!(2))]);
        let document = nest(DEEPEST_TOON, rows);
        let text = String::from_utf8(encode(&document).bytes).unwrap();
        assert_eq!(decode_document(&text).unwrap(), document);
        assert_eq!(decode_document(&document.to_string()).unwrap(), document);
    };
    let thread = thread::Builder::new().stack_size(MAIN_THREAD_STACK);
    thread.spawn(check).unwrap().join().unwrap();
}

#[test]
fn json_nested_too_deeply_is_rejected() {
    let nested = |depth: usize| {
        let levels = depth - 1;
        format!("{{\"a\":{}{}}}\n", "[".repeat(levels), "]".repeat(levels))
    };
    assert!(decode_document(&nested(MAX_JSON_DEPTH)).is_ok());
    for depth in [MAX_JSON_DEPTH + 1, 1_000_000] {
        for text in [
            nested(depth),
            format!("{}{}", hybrid::HEADER, nested(depth)),
        ] {
            let error = decode_document(&text).unwrap_err();
            assert_eq!((error.code, error.exit_code), ("DEPTH_EXCEEDED", 6));
        }
    }

    let brackets = json!({"a": "\\\"".to_owned() + &"[{".repeat(MAX_JSON_DEPTH)});
    assert_eq!(decode_document(&brackets.to_string()).unwrap(), brackets);
}

#[test]
fn long_whitespace_is_counted() {
    let text = format!("a{}b", " ".repeat(1_000_000));
    assert!(TOKENIZER.count(&text) > 2);
}

#[test]
fn auto_exports_the_same_document_every_time() {
    for (provider, fixture) in [
        ("claude", "claude/conversation.jsonl"),
        ("claude", "claude/branch.jsonl"),
        ("codex", "codex/conversation.jsonl"),
    ] {
        for tools in [&[][..], &["--include-tools"]] {
            let plain = run(
                provider,
                fixture,
                &[tools, &["--format", "json"][..]].concat(),
            );
            assert!(plain.status.success());
            let expected: Value = serde_json::from_slice(&plain.stdout).unwrap();

            let arguments = [tools, &["--format", "auto"][..]].concat();
            let output = run(provider, fixture, &arguments);
            assert!(output.status.success());
            let text = std::str::from_utf8(&output.stdout).unwrap();
            let decoded = decode_document(text).unwrap();
            assert_eq!(decoded.to_string(), expected.to_string());
            let added = output.stderr.strip_prefix(&plain.stderr[..]).unwrap();
            let added = std::str::from_utf8(added).unwrap();
            assert!(added.starts_with("format: ") && added.lines().count() == 1);

            let named = [&arguments[..], &["--tokenizer", "o200k_base"]].concat();
            assert_eq!(run(provider, fixture, &named), output);
        }
    }
}

#[test]
fn the_hybrid_layout_is_the_committed_one() {
    let golden = include_str!("snapshots/hybrid.txt");
    let encoded = encode(&mixed_events());
    assert_eq!(encoded.choice.unwrap().format, "hybrid");
    assert_eq!(String::from_utf8(encoded.bytes).unwrap(), golden);
}

#[test]
fn a_tokenizer_needs_the_auto_format() {
    for format in [&[][..], &["--format", "toon"], &["--format", "json"]] {
        let arguments = [format, &["--tokenizer", "o200k_base"][..]].concat();
        let output = run("claude", "missing.jsonl", &arguments);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stderr.starts_with(b"error[USAGE]: "));
    }
}
