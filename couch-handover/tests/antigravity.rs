use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const HIDDEN: [&str; 2] = ["hidden", "Abandoned"];

fn crate_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

fn home() -> PathBuf {
    crate_path("tests/fixtures/antigravity/home")
}

fn transcript(root: &str, id: &str, name: &str) -> PathBuf {
    home().join(format!(
        ".gemini/{root}/brain/{id}/.system_generated/logs/{name}.jsonl"
    ))
}

fn conversation(root: &str) -> PathBuf {
    transcript(root, "demo-conversation", "transcript_full")
}

fn run(input: &Path, extra: &[&str]) -> Output {
    let directory = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_couch-handover"))
        .env_clear()
        .env("HOME", home())
        .env("CLAUDE_CONFIG_DIR", directory.path())
        .env("CODEX_HOME", directory.path())
        .current_dir(directory.path())
        .args(["--provider", "antigravity", "--stdout", "--input"])
        .arg(input)
        .args(extra)
        .output()
        .unwrap()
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

fn temporary_source(text: &str) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.jsonl");
    fs::write(&path, text).unwrap();
    (directory, path)
}

#[test]
fn golden_documents_match() {
    let cases: [(&str, &str, &[&str]); 2] = [
        ("antigravity-conversation", "antigravity", &[]),
        (
            "antigravity-cli-tools",
            "antigravity-cli",
            &["--include-tools"],
        ),
    ];
    for (name, root, options) in cases {
        let output = run(&conversation(root), options);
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
fn only_request_bodies_are_user_messages() {
    let document = document(&run(&conversation("antigravity"), &[]));
    let omitted = |kind: &str, media_type: &str, file_name: &str| json!({"type": kind, "media_type": media_type, "file_name": file_name, "body_omitted": true});
    let expected = [
        json!("  인증 모듈을 구현해 주세요 🙂  "),
        json!("はい、始めます。\n\n```rust\nfn main() {\n\tprintln!(\"a, b: c\");\n}\n```\n"),
        json!("같은 문장입니다."),
        json!("계속해 주세요."),
        json!({"type": "error_message", "text": "model is overloaded"}),
        json!("같은 문장입니다."),
        json!([
            {"type": "text", "text": "계속해 주세요."},
            omitted("image", "image/png", "shot.png"),
            omitted("document", "text/markdown", "plan.md"),
        ]),
        json!("Explain </USER_REQUEST> and <ADDITIONAL_METADATA> tags"),
        json!("Done"),
    ];
    assert_eq!(column(&document, "content"), expected);
    let turns = [1, 1, 1, 2, 2, 2, 3, 4, 4].map(|turn| json!(format!("turn-{turn}")));
    assert_eq!(column(&document, "turn_id"), turns);
    assert_eq!(document["selection"]["total_turns"], 4);

    let counts = [
        ("host_injected", 7),
        ("inactive_branch", 3),
        ("thinking", 2),
        ("tool_call", 6),
        ("tool_result", 5),
    ];
    for (reason, count) in counts {
        assert_eq!(excluded(&document, reason), count, "{reason}");
    }
    let text = document.to_string();
    assert!(HIDDEN.iter().all(|hidden| !text.contains(hidden)));
}

#[test]
fn calls_and_results_link_only_when_their_counts_match() {
    let document = document(&run(&conversation("antigravity"), &["--include-tools"]));
    let tools: Vec<_> = events(&document)
        .iter()
        .filter(|event| event["kind"] == "tool_call" || event["kind"] == "tool_result")
        .map(|event| {
            (
                event["source_ref"]["line"].as_u64().unwrap(),
                event["call_id"].as_str(),
                event["content"]["status"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        tools,
        [
            (2, Some("step-1:call-0"), None),
            (2, Some("step-1:call-1"), None),
            (2, Some("step-1:call-2"), None),
            (3, Some("step-1:call-0"), Some("ok")),
            (4, Some("step-1:call-1"), Some("ok")),
            (5, Some("step-1:call-2"), Some("error")),
            (7, Some("step-6:call-0"), None),
            (8, Some("step-6:call-0"), Some("running")),
            (14, None, None),
            (14, None, None),
            (15, None, Some("ok")),
        ]
    );
    assert_eq!(
        warnings(&document),
        [
            ("UNRESOLVED_REFERENCE", 14),
            ("UNRESOLVED_REFERENCE", 14),
            ("UNRESOLVED_REFERENCE", 15),
        ]
    );
}

#[test]
fn host_and_support_status_follow_the_root() {
    let cases = [
        ("antigravity", Value::Null, "verified", vec![]),
        (
            "antigravity-cli",
            json!("cli"),
            "unverified",
            vec![("UNVERIFIED_HOST", 0)],
        ),
        (
            "antigravity-ide",
            json!("ide"),
            "unverified",
            vec![("UNVERIFIED_HOST", 0)],
        ),
    ];
    for (root, host, status, expected_warnings) in cases {
        let document = document(&run(&conversation(root), &[]));
        let source = &document["sources"][0];
        assert_eq!(source["source_host"], host, "{root}");
        assert_eq!(source["support_status"], status, "{root}");
        let hosts = column(&document, "source_host");
        assert!(hosts.iter().all(|event_host| *event_host == host), "{root}");
        assert_eq!(warnings(&document), expected_warnings, "{root}");
        assert_eq!(document["root_session_id"], "demo-conversation");
        assert_eq!(
            source["file"],
            "antigravity:demo-conversation:transcript-full"
        );
    }

    let text = fs::read_to_string(conversation("antigravity-cli")).unwrap();
    let (_directory, path) = temporary_source(&text);
    let outside = document(&run(&path, &[]));
    let source = &outside["sources"][0];
    assert_eq!(source["source_host"], Value::Null);
    assert_eq!(source["support_status"], "unverified");
    assert_eq!(source["file"], "antigravity:unknown:transcript");
    assert_eq!(outside["sessions"][0]["native_session_id"], Value::Null);
}

#[test]
fn cut_records_are_kept_counted_and_warned() {
    let source = transcript("antigravity", "demo-cut", "transcript");
    let document = document(&run(&source, &["--include-tools"]));
    assert_eq!(
        column(&document, "content"),
        [
            json!("Read it\n<truncated 40 bytes>\nplease"),
            json!({"name": "view_file", "input": {"path": "\"a<truncated 900 bytes>z\""}}),
            json!({"status": "ok", "output": "start<truncated 5000 bytes>end"}),
            json!("A long request<truncated 7000 bytes>"),
            json!("Done"),
        ]
    );
    assert_eq!(document["sources"][0]["truncated_records"], 4);
    assert_eq!(document["statistics"]["truncated_records"], 4);
    let lines = [1, 2, 3, 4].map(|line| ("SOURCE_TRUNCATED", line));
    assert_eq!(warnings(&document), lines);
}

#[test]
fn unknown_types_fail_together_unless_allowed() {
    let source = transcript("antigravity", "demo-unknown", "transcript_full");
    let message = assert_failure(&run(&source, &[]), 4, "UNKNOWN_RECORD");
    for expected in [
        "record:CHECKPOINT (count 2, first line 2)",
        "USER_INPUT:USER_IMPLICIT (count 1, first line 3)",
        "status:PAUSED (count 1, first line 4)",
        "element:NEW_ELEMENT (count 1, first line 5)",
    ] {
        assert!(message.contains(expected), "{message}");
    }

    let output = run(&source, &["--allow-unknown", "--include-tools"]);
    let document = document(&output);
    assert_eq!(column(&document, "content"), ["Hello", "Bye"]);
    assert_eq!(excluded(&document, "unknown_record"), 5);
    assert_eq!(document["statistics"]["incomplete"], true);
    assert_eq!(warnings(&document).len(), 4);
    for channel in [stderr(&output), message, document.to_string()] {
        assert!(!channel.contains("must not appear"));
    }
}

#[test]
fn input_that_is_not_made_of_the_known_elements_fails() {
    let metadata = "<ADDITIONAL_METADATA>m</ADDITIONAL_METADATA>";
    for content in [
        "plain secret text".to_owned(),
        "<USER_REQUEST>secret</USER_REQUEST>".to_owned(),
        metadata.to_owned(),
        format!("<USER_REQUEST>secret</USER_REQUEST> outside {metadata}"),
        format!("<USER_REQUEST>secret</USER_REQUEST>{metadata}{metadata}"),
    ] {
        let row = json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "content": content,
        });
        let (_directory, path) = temporary_source(&format!("{row}\n"));
        let message = assert_failure(&run(&path, &["--allow-unknown"]), 4, "INVALID_RECORD");
        assert!(
            message.contains("line 1 ") && !message.contains("secret"),
            "{message}"
        );
    }
}
