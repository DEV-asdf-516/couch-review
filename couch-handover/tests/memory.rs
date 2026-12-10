use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use clap::Parser;
use couch_handover::Content;
use couch_handover::cli::Options;
use couch_handover::redact::Redactor;
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde_json::{Value, json};

const SOURCE_SIZE: usize = 16 * 1024 * 1024;
const IMAGE_SIZE: usize = 128 * 1024;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

struct CountingAllocator;

fn count_allocated(size: usize) {
    let live = LIVE.fetch_add(size, Ordering::Relaxed) + size;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_allocated(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        count_allocated(new_size);
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

struct Images(u64);

impl Images {
    fn next(&mut self) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut character = || {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            char::from(ALPHABET[(self.0 % 64) as usize])
        };
        (0..IMAGE_SIZE).map(|_| character()).collect()
    }
}

fn transcript(
    mut text: String,
    turn_rows: impl Fn(usize, &mut Images) -> Vec<Value>,
) -> (String, usize) {
    let mut images = Images(1);
    let mut turns = 0;
    while text.len() < SOURCE_SIZE {
        for row in turn_rows(turns, &mut images) {
            text.push_str(&format!("{row}\n"));
        }
        turns += 1;
    }
    (text, turns)
}

fn claude_turn(turn: usize, images: &mut Images) -> Vec<Value> {
    let source = |media_type: &str, data: String| json!({"type": "base64", "media_type": media_type, "data": data});
    let parent = turn.checked_sub(1).map(|previous| format!("r{previous}"));
    let result = source("image/png", images.next());
    vec![
        json!({
            "type": "user", "uuid": format!("u{turn}"), "parentUuid": parent, "sessionId": "demo",
            "version": "2.1.300", "origin": {"kind": "human"},
            "message": {"role": "user", "content": [
                {"type": "image", "source": source("image/png", images.next())},
                {"type": "document", "source": source("application/pdf", images.next())},
            ]},
        }),
        json!({
            "type": "assistant", "uuid": format!("a{turn}"), "parentUuid": format!("u{turn}"),
            "sessionId": "demo", "version": "2.1.300",
            "message": {"id": format!("m{turn}"), "role": "assistant", "content": [
                {"type": "tool_use", "id": format!("t{turn}"), "name": "Read", "input": {}},
            ]},
        }),
        json!({
            "type": "user", "uuid": format!("r{turn}"), "parentUuid": format!("a{turn}"),
            "sessionId": "demo", "version": "2.1.300",
            "toolUseResult": {"type": "image", "file": {"base64": result["data"]}},
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": format!("t{turn}"), "content": [
                    {"type": "image", "source": result},
                ]},
            ]},
        }),
    ]
}

fn codex_turn(turn: usize, images: &mut Images) -> Vec<Value> {
    let response = |payload: Value| json!({"type": "response_item", "payload": payload});
    let item = |item: Value| {
        let turn_id = format!("turn-{turn}");
        json!({"type": "event_msg", "payload": {"type": "item_completed", "turn_id": turn_id, "item": item}})
    };
    let mut data_url = || format!("data:image/png;base64,{}", images.next());
    let (message, output) = (data_url(), data_url());
    vec![
        response(json!({"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": "see this"},
            {"type": "input_image", "image_url": message},
        ]})),
        item(
            json!({"type": "UserMessage", "id": format!("u{turn}"), "content": [
                {"type": "text", "text": "see this"},
                {"type": "image", "image_url": message},
            ]}),
        ),
        response(json!({
            "type": "function_call", "call_id": format!("c{turn}"), "name": "view", "arguments": "{}",
        })),
        response(
            json!({"type": "function_call_output", "call_id": format!("c{turn}"), "output": [
                {"type": "input_image", "image_url": output},
            ]}),
        ),
        item(json!({
            "type": "McpToolCall", "id": format!("m{turn}"), "server": "docs", "tool": "draw",
            "arguments": {}, "status": "completed",
            "result": {"content": [{"type": "image", "mimeType": "image/png", "data": images.next()}]},
        })),
        item(json!({
            "type": "Extension", "id": format!("g{turn}"), "kind": "image_gen.generation",
            "status": "completed", "result": images.next(),
        })),
    ]
}

fn omitted_bodies(value: &Value) -> usize {
    match value {
        Value::Array(items) => items.iter().map(omitted_bodies).sum(),
        Value::Object(fields) => {
            let is_omitted = fields.get("body_omitted") == Some(&Value::Bool(true));
            usize::from(is_omitted) + fields.values().map(omitted_bodies).sum::<usize>()
        }
        _ => 0,
    }
}

fn assert_small_peak(provider: &str, path: &Path, text_size: usize, expected_bodies: usize) {
    let source = path.to_str().unwrap();
    let arguments = [
        "",
        "--provider",
        provider,
        "--input",
        source,
        "--stdout",
        "--include-tools",
    ];
    let options = Options::try_parse_from(arguments).unwrap();
    let redactor = Redactor::built_in();

    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let export = couch_handover::export(&options, &redactor).unwrap();
    let Content::Document(encoded) = export.content else {
        panic!("the export is split");
    };
    let peak = PEAK.load(Ordering::Relaxed) - before;
    assert!(
        peak < text_size / 2,
        "{source}: peak {peak} of {text_size} bytes"
    );

    let document: Value =
        toon_format::decode_strict(std::str::from_utf8(&encoded.bytes).unwrap()).unwrap();
    assert_eq!(omitted_bodies(&document), expected_bodies, "{source}");
}

#[test]
fn image_bodies_are_not_held_during_an_export() {
    let directory = tempfile::tempdir().unwrap();

    let (claude, turns) = transcript(String::new(), claude_turn);
    let path = directory.path().join("claude.jsonl");
    fs::write(&path, &claude).unwrap();
    assert_small_peak("claude", &path, claude.len(), turns * 3);

    let meta = json!({"type": "session_meta", "payload": {"id": "demo", "cli_version": "0.160.1"}});
    let (codex, turns) = transcript(format!("{meta}\n"), codex_turn);
    let path = directory.path().join("codex.jsonl");
    fs::write(&path, &codex).unwrap();
    assert_small_peak("codex", &path, codex.len(), turns * 4);

    let path = directory.path().join("codex.jsonl.zst");
    let compressed = compress_to_vec(codex.as_bytes(), CompressionLevel::Fastest);
    fs::write(&path, compressed).unwrap();
    assert_small_peak("codex", &path, codex.len(), turns * 4);
}
