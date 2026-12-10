use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn crate_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

fn fixture(name: &str) -> PathBuf {
    crate_path("tests/fixtures/codex").join(name)
}

fn run(input: &Path, extra: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_couch-handover"))
        .env_clear()
        .env("HOME", home.path())
        .env("CLAUDE_CONFIG_DIR", home.path())
        .env("CODEX_HOME", home.path())
        .current_dir(home.path())
        .args(["--provider", "codex", "--stdout", "--input"])
        .arg(input)
        .args(extra)
        .output()
        .unwrap()
}

fn export(name: &str, extra: &[&str]) -> Value {
    document(&run(&fixture(name), extra))
}

fn document(output: &Output) -> Value {
    assert!(output.status.success(), "{}", stderr(output));
    toon_format::decode_strict(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn assert_failure(output: &Output, exit_code: i32, code: &str) -> String {
    let message = stderr(output);
    assert_eq!(output.status.code(), Some(exit_code), "{message}");
    assert!(output.stdout.is_empty());
    assert!(
        message.starts_with(&format!("error[{code}]: ")),
        "{message}"
    );
    assert_eq!(message.lines().count(), 1, "{message}");
    message
}

fn events(document: &Value) -> &[Value] {
    document["events"].as_array().unwrap()
}

fn event(document: &Value, line: u64) -> &Value {
    let mut found = events(document)
        .iter()
        .filter(|event| event["source_ref"]["line"] == line);
    let event = found.next().unwrap();
    assert!(found.next().is_none());
    event
}

fn column(document: &Value, key: &str) -> Vec<Value> {
    events(document)
        .iter()
        .map(|event| event[key].clone())
        .collect()
}

fn excluded(document: &Value, reason: &str) -> u64 {
    let exclusions = document["statistics"]["exclusions"].as_array().unwrap();
    exclusions
        .iter()
        .find(|entry| entry["name"] == reason)
        .map_or(0, |entry| entry["count"].as_u64().unwrap())
}

fn warnings(document: &Value) -> Vec<(&str, u64)> {
    let warnings = document["warnings"].as_array().unwrap();
    warnings
        .iter()
        .map(|warning| {
            (
                warning["code"].as_str().unwrap(),
                warning["line"].as_u64().unwrap_or_default(),
            )
        })
        .collect()
}

fn omitted(kind: &str, media_type: Option<&str>, file_name: Option<&str>) -> Value {
    json!({"type": kind, "media_type": media_type, "file_name": file_name, "body_omitted": true})
}

fn temporary_source(name: &str, bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(name);
    fs::write(&path, bytes).unwrap();
    (directory, path)
}

#[test]
fn golden_documents_match() {
    let cases: [(&str, &str, &[&str]); 3] = [
        ("codex-conversation", "conversation.jsonl", &[]),
        ("codex-tools", "conversation.jsonl", &["--include-tools"]),
        ("codex-compacted-start", "compacted-start.jsonl", &[]),
    ];
    for (name, source, options) in cases {
        let output = run(&fixture(source), options);
        assert!(output.status.success(), "{}", stderr(&output));
        let actual: String = Sha256::digest(&output.stdout)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();

        let snapshot = crate_path("tests/snapshots").join(format!("{name}.toon"));
        let recorded = fs::read_to_string(snapshot.with_extension("toon.sha256")).unwrap();
        let expected = recorded.split_whitespace().next().unwrap();
        assert_eq!(
            actual, expected,
            "{name}: hash of the output and recorded hash"
        );
        assert!(
            output.stdout == fs::read(&snapshot).unwrap(),
            "{name}: golden bytes"
        );
    }
}

#[test]
fn every_message_appears_once_and_repeats_stay() {
    let document = export("conversation.jsonl", &[]);
    let expected = [
        json!("  인증 모듈을 구현해 주세요 🙂  "),
        json!("はい、始めます。\n\n```rust\nfn main() {\n\tprintln!(\"a, b: c\");\n}\n```\n"),
        json!("Redis도 적용해"),
        json!("계속할게요.\r\nline two\r\n"),
        json!([
            {"type": "text", "text": "see this"},
            omitted("image", Some("image/png"), None),
            omitted("image", None, Some("shot.jpg")),
        ]),
        json!([
            {"type": "text", "text": "Which one?"},
            {"type": "questions", "questions": [{"title": "Pick", "options": ["A", "B"]}]},
        ]),
        json!("같은 문장입니다."),
        json!("계속해 주세요."),
        json!("같은 문장입니다."),
        json!("계속해 주세요."),
        json!("Only a response"),
        json!({"type": "turn_aborted", "text": "interrupted"}),
        json!("계속해 주세요."),
        json!({"type": "turn_error", "text": "stream disconnected"}),
        json!("마지막 질문"),
        json!("Working on it"),
    ];
    assert_eq!(column(&document, "content"), expected);
    assert_eq!(document["statistics"]["duplicate_records"], 12);
    assert_eq!(excluded(&document, "host_injected"), 1);
    assert_eq!(excluded(&document, "developer_message"), 1);
    assert_eq!(excluded(&document, "thinking"), 2);
    assert_eq!(
        warnings(&document),
        [
            ("UNPAIRED_REPRESENTATION", 55),
            ("USER_ANSWERS_IN_TOOLS", 39)
        ]
    );
}

#[test]
fn recorded_input_numbers_the_turns_and_the_last_start_stays_open() {
    let document = export("conversation.jsonl", &[]);
    let turns = [
        "a", "a", "a", "a", "b", "b", "b", "c", "c", "d", "d", "d", "e", "e", "f", "f",
    ]
    .map(|turn| json!(format!("turn-{turn}")));
    assert_eq!(column(&document, "turn_id"), turns);
    assert_eq!(document["selection"]["total_turns"], 6);

    let session = &document["sessions"][0];
    assert_eq!(session["open_turn_id"], "turn-f");
    assert_eq!(
        session["session_id"],
        "0199demo-0000-7000-8000-000000000001"
    );
    assert_eq!(session["native_session_id"], "native-1");
    let closed = export("compacted.jsonl", &[]);
    assert_eq!(closed["sessions"][0]["open_turn_id"], Value::Null);

    let range = export(
        "conversation.jsonl",
        &["--from-turn", "3", "--to-turn", "4"],
    );
    assert_eq!(
        column(&range, "event_id"),
        [
            json!("u4"),
            json!("a5"),
            json!("u5"),
            json!("lone"),
            Value::Null
        ]
    );
}

#[test]
fn a_turn_without_input_belongs_to_the_user_turn_before_it() {
    let last = export("compacted.jsonl", &["--last", "1"]);
    assert_eq!(column(&last, "event_id"), ["u2", "a2"]);
    let first = export("compacted.jsonl", &["--to-turn", "1"]);
    assert_eq!(column(&first, "kind"), ["message", "message", "compaction"]);
    assert_eq!(column(&first, "turn_id"), ["t1", "t1", "t2"]);
}

#[test]
fn tools_appear_with_status_and_exit_code_only_on_request() {
    let plain = export("conversation.jsonl", &[]);
    let counts = [("tool_call", 5), ("tool_result", 4), ("tool_execution", 7)];
    for (reason, count) in counts {
        assert_eq!(excluded(&plain, reason), count, "{reason}");
    }

    let document = export("conversation.jsonl", &["--include-tools"]);
    for (reason, _) in counts {
        assert_eq!(excluded(&document, reason), 0, "{reason}");
    }
    let call = event(&document, 13);
    assert_eq!(call["kind"], "tool_call");
    assert_eq!(call["call_id"], "call_1");
    assert_eq!(
        call["content"],
        json!({"name": "exec_command", "input": "{\"z\":1,\"cmd\":\"false\"}"})
    );
    let command = event(&document, 14);
    assert_eq!(command["kind"], "tool_execution");
    assert_eq!(command["call_id"], Value::Null);
    assert_eq!(command["content"]["status"], "failed");
    assert_eq!(
        command["content"]["output"],
        json!({"aggregated_output": "no such file\r\n", "exit_code": 1})
    );
    let result = event(&document, 15);
    assert_eq!(result["kind"], "tool_result");
    assert_eq!(result["call_id"], "call_1");
    assert_eq!(
        result["content"],
        json!({"status": null, "output": "Process exited with code 1"})
    );

    let change = event(&document, 17);
    assert_eq!(change["call_id"], "call_2");
    assert_eq!(change["content"]["status"], "completed");
    let blocks = json!([
        {"type": "text", "text": "Done"},
        omitted("image", Some("image/png"), None),
        omitted("encrypted_content", None, None),
    ]);
    assert_eq!(event(&document, 18)["content"]["output"], blocks);

    let mcp = &event(&document, 30)["content"];
    assert_eq!(mcp["status"], "failed");
    assert_eq!(
        mcp["output"],
        json!({
            "content": [
                {"type": "text", "text": "not found"},
                omitted("image", Some("image/png"), None),
            ],
            "isError": true,
        })
    );
    let image = &event(&document, 34)["content"]["output"]["result"];
    assert_eq!(*image, omitted("image", None, Some("cat.png")));
    assert_eq!(
        warnings(&document),
        [
            ("UNPAIRED_REPRESENTATION", 55),
            ("UNRESOLVED_REFERENCE", 32)
        ]
    );
    assert!(!document.to_string().contains("SECRETBODY"));
}

#[test]
fn a_message_split_into_response_blocks_is_one_message() {
    let source = fixture("split.jsonl");
    let document = document(&run(&source, &[]));
    assert_eq!(
        column(&document, "content"),
        ["Review this:\n  첫 줄\nlast line", "Approved"]
    );
    assert_eq!(document["statistics"]["duplicate_records"], 2);
    assert_eq!(excluded(&document, "host_injected"), 0);
    assert!(warnings(&document).is_empty());

    let recorded = fs::read_to_string(&source).unwrap();
    let changed = recorded.replace(r#""text":"  첫 줄\n""#, r#""text":" 첫 줄\n""#);
    assert_ne!(changed, recorded);
    let (_directory, path) = temporary_source("source.jsonl", changed.as_bytes());
    assert_failure(&run(&path, &[]), 4, "DUPLICATE_CONFLICT");
}

#[test]
fn conflicting_and_legacy_rollouts_fail() {
    let message = assert_failure(
        &run(&fixture("conflict.jsonl"), &[]),
        4,
        "DUPLICATE_CONFLICT",
    );
    assert!(!message.contains("text,") && message.contains("lines 5 and 4 "));
    assert_failure(&run(&fixture("legacy.jsonl"), &[]), 4, "UNSUPPORTED_FORMAT");
    assert_failure(
        &run(&fixture("legacy.jsonl"), &["--allow-unknown"]),
        4,
        "UNSUPPORTED_FORMAT",
    );

    let (_directory, no_meta) = temporary_source(
        "source.jsonl",
        b"{\"type\":\"world_state\",\"payload\":{}}\n",
    );
    assert_failure(&run(&no_meta, &[]), 4, "UNSUPPORTED_FORMAT");
}

#[test]
fn compaction_keeps_the_summary_only_without_the_earlier_rows() {
    let complete = export("compacted.jsonl", &[]);
    assert_eq!(
        column(&complete, "kind"),
        ["message", "message", "compaction", "message", "message"]
    );
    assert_eq!(
        events(&complete)[2]["content"],
        json!({"trigger": null, "summary": null})
    );
    assert_eq!(excluded(&complete, "compaction_summary"), 1);
    assert!(warnings(&complete).is_empty());

    let cut = export("compacted-start.jsonl", &[]);
    assert_eq!(column(&cut, "kind"), ["compaction", "message", "message"]);
    assert_eq!(events(&cut)[0]["turn_id"], Value::Null);
    assert_eq!(
        events(&cut)[0]["content"],
        json!({"trigger": null, "summary": "Summary of the earlier work"})
    );
    assert_eq!(excluded(&cut, "compaction_summary"), 0);
    assert_eq!(warnings(&cut), [("HISTORY_MAY_BE_MISSING", 4)]);
}

#[test]
fn compressed_rollouts_give_the_same_events() {
    let plain = export("conversation.jsonl", &["--include-tools"]);
    let compressed = export("conversation.jsonl.zst", &["--include-tools"]);
    assert_eq!(plain["events"], compressed["events"]);
    let bytes = fs::read(fixture("conversation.jsonl.zst")).unwrap();
    let source = &compressed["sources"][0];
    assert_eq!(source["compression"], "zstd");
    assert_eq!(source["bytes_read"], bytes.len());
    assert_eq!(source["records"], plain["sources"][0]["records"]);

    let mut flipped = bytes.clone();
    let checksum = flipped.len() - 1;
    flipped[checksum] ^= 1;
    let mut extended = bytes.clone();
    extended.extend_from_slice(b"rest");
    let cut = bytes[..bytes.len() / 2].to_vec();
    for damaged in [flipped, extended, cut, b"{}\n".to_vec()] {
        let (_directory, path) = temporary_source("source.jsonl.zst", &damaged);
        assert_failure(&run(&path, &["--allow-partial"]), 4, "DAMAGED_COMPRESSION");
    }
}

#[test]
fn a_line_may_continue_in_the_next_frame() {
    let plain = export("conversation.jsonl", &["--include-tools"]);
    let text = fs::read(fixture("conversation.jsonl")).unwrap();
    let middle = text.len() / 2;
    assert!(text[middle - 1] != b'\n' && text[middle] != b'\n');
    let (start, end) = text.split_at(middle);
    let frames = [start, end].map(|part| compress_to_vec(part, CompressionLevel::Fastest));

    let (_directory, path) = temporary_source("source.jsonl.zst", &frames.concat());
    let compressed = document(&run(&path, &["--include-tools"]));
    assert_eq!(plain["events"], compressed["events"]);
    assert_eq!(
        compressed["sources"][0]["records"],
        plain["sources"][0]["records"]
    );
}

#[test]
fn a_rewound_rollout_alone_warns_about_its_base() {
    let document = export("rewind-segment.jsonl", &[]);
    assert_eq!(column(&document, "event_id"), ["u3", "a3"]);
    assert_eq!(warnings(&document), [("BASE_NOT_INCLUDED", 1)]);
    assert_eq!(document["sources"][0]["file"], "codex:demo-rewind:rewind-1");
}

#[test]
fn unknown_types_fail_together_unless_allowed() {
    let source = fixture("unknown.jsonl");
    let message = assert_failure(&run(&source, &[]), 4, "UNKNOWN_RECORD");
    for expected in [
        "record:hologram (count 1, first line 2)",
        "user_block:<invalid> (count 1, first line 6)",
        "event:mystery (count 1, first line 7)",
        "item:Teleport (count 1, first line 8)",
        "extension:magic (count 1, first line 9)",
        "response:oracle (count 1, first line 10)",
        "response_role:prophet (count 1, first line 11)",
        "response_block:smell (count 1, first line 11)",
    ] {
        assert!(message.contains(expected), "{message}");
    }

    let output = run(&source, &["--allow-unknown", "--include-tools"]);
    let document = document(&output);
    assert_eq!(column(&document, "content"), ["Hello", "Bye"]);
    assert_eq!(excluded(&document, "unknown_record"), 8);
    assert_eq!(document["statistics"]["incomplete"], true);
    assert_eq!(warnings(&document).len(), 8);
    for channel in [stderr(&output), message] {
        assert!(!channel.contains("must not appear") && !channel.contains("hidden words"));
    }
}

#[test]
fn a_branch_is_a_usage_error_before_the_source_is_read() {
    let missing = fixture("does-not-exist.jsonl");
    assert_failure(&run(&missing, &["--branch", "u1"]), 2, "USAGE");
}
