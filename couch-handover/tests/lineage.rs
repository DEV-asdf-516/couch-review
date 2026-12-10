use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const AGENTS: &str = "--include-agents";
const ANCESTORS: &str = "--include-ancestors";
const TOOLS: &str = "--include-tools";
const PROJECT: &str = "claude/projects/-work-demo";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lineage")
}

fn run_in(roots: &Path, arguments: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_couch-handover"))
        .env_clear()
        .env("HOME", home.path())
        .env("CLAUDE_CONFIG_DIR", roots.join("claude"))
        .env("CODEX_HOME", roots.join("codex"))
        .current_dir(home.path())
        .arg("--stdout")
        .args(arguments)
        .output()
        .unwrap()
}

fn export(session: &str, options: &[&str]) -> Value {
    let output = run_in(&fixtures(), &[&["--session", session], options].concat());
    assert!(output.status.success(), "{}", stderr(&output));
    toon_format::decode_strict(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
}

fn fails(roots: &Path, arguments: &[&str], exit_code: i32, code: &str) -> String {
    let output = run_in(roots, arguments);
    let message = stderr(&output);
    assert_eq!(output.status.code(), Some(exit_code), "{message}");
    assert!(output.stdout.is_empty());
    assert!(
        message.starts_with(&format!("error[{code}]: ")),
        "{message}"
    );
    assert_eq!(message.lines().count(), 1, "{message}");
    message
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn sessions(document: &Value) -> Vec<Value> {
    let sessions = document["sessions"].as_array().unwrap().iter();
    sessions
        .map(|session| {
            json!([
                session["session_id"],
                session["relation"],
                session["parent_session_id"],
                session["link_event_id"],
                session["status"],
            ])
        })
        .collect()
}

fn texts(document: &Value) -> Vec<(&str, &str)> {
    let events = document["events"].as_array().unwrap().iter();
    events
        .filter(|event| event["kind"] == "message")
        .map(|event| {
            let content = &event["content"];
            let text = content.as_str().or(content[0]["text"].as_str());
            (event["session_id"].as_str().unwrap(), text.unwrap())
        })
        .collect()
}

fn warnings(document: &Value) -> Vec<(&str, &str, u64)> {
    let warnings = document["warnings"].as_array().unwrap().iter();
    warnings
        .map(|warning| {
            (
                warning["code"].as_str().unwrap(),
                warning["subject"].as_str().unwrap_or_default(),
                warning["line"].as_u64().unwrap_or_default(),
            )
        })
        .collect()
}

fn excluded(document: &Value, reason: &str) -> u64 {
    let exclusions = document["statistics"]["exclusions"].as_array().unwrap();
    let mut counts = exclusions.iter().filter(|entry| entry["name"] == reason);
    counts
        .next()
        .map_or(0, |entry| entry["count"].as_u64().unwrap())
}

fn summaries(document: &Value) -> Vec<&Value> {
    let events = document["events"].as_array().unwrap().iter();
    events
        .filter(|event| event["kind"] == "compaction")
        .map(|event| &event["content"]["summary"])
        .collect()
}

#[test]
fn claude_children_of_the_range_follow_their_start_calls() {
    let document = export("l-root", &["--last", "1", AGENTS]);
    assert_eq!(
        sessions(&document),
        [
            json!(["l-root", "selected", null, null, "included"]),
            json!(["z-one", "subagent", "l-root", "r07", "included"]),
            json!(["a-nested", "subagent", "z-one", "z04", "included"]),
            json!(["a-two", "subagent", "l-root", "r08", "included"]),
            json!(["a-gone", "subagent", "l-root", "r10", "missing"]),
        ]
    );
    assert_eq!(
        texts(&document),
        [
            ("l-root", "Turn two"),
            ("l-root", "Waiting for the agents"),
            ("z-one", "First step"),
            ("z-one", "Also check the tests"),
            ("a-nested", "Nested task"),
            ("a-nested", "Nested answer"),
            ("a-two", "Second task"),
            ("a-two", "Second answer"),
        ]
    );
    assert_eq!(
        warnings(&document),
        [("CHILD_NOT_FOUND", "session:a-gone", 10)]
    );
    let events = document["events"].as_array().unwrap();
    assert!(events.iter().all(|event| event["kind"] == "message"));
    let files: Vec<_> = document["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| source["file"].as_str().unwrap())
        .collect();
    assert_eq!(
        files,
        [
            "claude:l-root:main",
            "claude:l-root:agent:z-one",
            "claude:l-root:agent:a-nested",
            "claude:l-root:agent:a-two",
        ]
    );
    assert_eq!(document["statistics"]["records_read"], 23);

    let alone = export("l-root", &["--last", "1"]);
    assert_eq!(sessions(&alone).len(), 1);
    assert!(warnings(&alone).is_empty());
}

#[test]
fn a_split_or_open_tool_call_is_reported_in_its_own_session() {
    let document = export("l-root", &["--last", "1", AGENTS, TOOLS]);
    assert_eq!(
        warnings(&document),
        [
            ("CHILD_NOT_FOUND", "session:a-gone", 10),
            ("UNRESOLVED_REFERENCE", "", 6),
            ("UNRESOLVED_REFERENCE", "", 7),
            ("UNRESOLVED_REFERENCE", "", 5),
            ("UNRESOLVED_REFERENCE", "", 7),
        ]
    );
}

#[test]
fn codex_children_need_a_recorded_start_call() {
    let document = export("x-root", &["--last", "1", AGENTS]);
    assert_eq!(
        sessions(&document),
        [
            json!(["x-root", "selected", null, null, "included"]),
            json!(["x-late", "subagent", "x-root", "call_late", "included"]),
            json!(["x-deep", "subagent", "x-late", "call_deep", "included"]),
            json!(["x-gone", "subagent", "x-root", "call_gone", "missing"]),
        ]
    );
    assert_eq!(document["sessions"][1]["open_turn_id"], "l1");
    assert_eq!(
        texts(&document),
        [
            ("x-root", "Second"),
            ("x-root", "Done"),
            ("x-late", "Late task"),
            ("x-late", "Still working"),
            ("x-deep", "Deep task"),
            ("x-deep", "Deep answer"),
        ]
    );
    assert_eq!(excluded(&document, "peer_message"), 1);
    assert_eq!(
        warnings(&document),
        [("CHILD_NOT_FOUND", "session:x-gone", 15)]
    );

    let whole = export("x-root", &[AGENTS]);
    assert_eq!(whole["sessions"][1]["session_id"], "x-early");
}

#[test]
fn claude_ancestors_are_exported_once_from_the_oldest() {
    let alone = export("l-new", &[]);
    assert_eq!(sessions(&alone).len(), 1);
    assert_eq!(
        warnings(&alone),
        [("ANCESTOR_NOT_INCLUDED", "session:l-mid", 1)]
    );

    let document = export("l-new", &[ANCESTORS, AGENTS]);
    assert_eq!(
        sessions(&document),
        [
            json!(["l-old", "ancestor", null, null, "included"]),
            json!(["l-mid", "ancestor", "l-old", null, "included"]),
            json!(["l-new", "selected", "l-mid", null, "included"]),
            json!(["a-old", "subagent", "l-old", "p04", "included"]),
        ]
    );
    assert_eq!(
        texts(&document),
        [
            ("l-old", "Oldest question"),
            ("l-old", "Oldest answer"),
            ("l-old", "Shared question"),
            ("l-old", "Shared answer"),
            ("l-new", "Middle question"),
            ("l-new", "Middle answer"),
            ("l-new", "New question"),
            ("l-new", "New answer"),
            ("a-old", "Old task"),
            ("a-old", "Old result"),
        ]
    );
    assert_eq!(document["root_session_id"], "l-new");
    assert_eq!(document["statistics"]["duplicate_records"], 2);
    assert!(warnings(&document).is_empty());

    let changed = ["--session", "l-changed", ANCESTORS];
    fails(&fixtures(), &changed, 4, "DUPLICATE_CONFLICT");
}

#[test]
fn an_ancestor_is_the_history_of_a_compacted_session() {
    let alone = export("l-compacted", &[]);
    assert_eq!(summaries(&alone), [&json!("Summary of the old session")]);
    assert_eq!(
        warnings(&alone),
        [
            ("HISTORY_MAY_BE_MISSING", "", 2),
            ("ANCESTOR_NOT_INCLUDED", "session:l-old", 1),
        ]
    );

    let document = export("l-compacted", &[ANCESTORS]);
    assert_eq!(summaries(&document), [&Value::Null]);
    assert_eq!(excluded(&document, "compaction_summary"), 1);
    assert_eq!(
        texts(&document),
        [
            ("l-old", "Oldest question"),
            ("l-old", "Oldest answer"),
            ("l-compacted", "Shared question"),
            ("l-compacted", "Shared answer"),
            ("l-compacted", "After the compaction"),
        ]
    );
    let old_turns = &document["sessions"][0]["turn_range"];
    assert_eq!(*old_turns, json!({"from": 1, "to": 1}));
    assert!(warnings(&document).is_empty());
}

#[test]
fn codex_ancestors_end_at_the_recorded_boundary() {
    let alone = export("x-fork", &[]);
    assert_eq!(summaries(&alone), [&json!("Summary of the base")]);
    assert_eq!(
        warnings(&alone),
        [
            ("HISTORY_MAY_BE_MISSING", "", 3),
            ("ANCESTOR_NOT_INCLUDED", "session:x-base", 1),
        ]
    );

    let document = export("x-fork", &[ANCESTORS]);
    assert_eq!(
        texts(&document),
        [
            ("x-base", "Base question"),
            ("x-base", "Base answer"),
            ("x-base", "Base second"),
            ("x-fork", "Fork question"),
            ("x-fork", "Fork answer"),
        ]
    );
    assert_eq!(summaries(&document), [&Value::Null]);
    assert_eq!(excluded(&document, "inactive_branch"), 2);
    assert_eq!(document["sessions"][0]["open_turn_id"], Value::Null);
    assert!(warnings(&document).is_empty());

    let twice = export("x-refork", &[ANCESTORS]);
    assert_eq!(
        sessions(&twice),
        [
            json!(["x-base", "ancestor", null, null, "included"]),
            json!(["x-fork", "ancestor", "x-base", null, "included"]),
            json!(["x-refork", "selected", "x-fork", null, "included"]),
        ]
    );
}

#[test]
fn an_ancestor_that_cannot_be_read_is_only_warned() {
    let cases = [
        ("l-lost", "session:l-nowhere"),
        ("x-loose", "session:x-base"),
    ];
    for (session, subject) in cases {
        let document = export(session, &[ANCESTORS]);
        assert_eq!(sessions(&document).len(), 1);
        assert_eq!(warnings(&document), [("ANCESTOR_NOT_INCLUDED", subject, 1)]);
    }
}

#[test]
fn a_cycle_of_links_fails() {
    let cases = [
        ("l-cycle", AGENTS),
        ("x-loop", AGENTS),
        ("l-loop-a", ANCESTORS),
    ];
    for (session, option) in cases {
        fails(
            &fixtures(),
            &["--session", session, option],
            4,
            "LINEAGE_CYCLE",
        );
    }
}

#[test]
fn a_link_out_of_the_allowed_directory_fails() {
    for (session, option) in [("l-outside", AGENTS), ("l-bad", ANCESTORS)] {
        let arguments = ["--session", session, option];
        fails(&fixtures(), &arguments, 4, "PATH_ESCAPE");
    }

    let roots = tempfile::tempdir().unwrap();
    let path = |relative: &str| roots.path().join(relative);
    let project = fixtures().join(PROJECT);
    let threads = fixtures().join("codex/sessions/2026/03/02");
    let agents = format!("{PROJECT}/l-linked/subagents");
    for directory in [agents.as_str(), "codex/sessions", "outside"] {
        fs::create_dir_all(path(directory)).unwrap();
    }
    let copies = [
        (
            project.join("l-linked.jsonl"),
            format!("{PROJECT}/l-linked.jsonl"),
        ),
        (
            project.join("l-lost.jsonl"),
            format!("{PROJECT}/l-lost.jsonl"),
        ),
        (
            project.join("l-root/subagents/agent-a-two.jsonl"),
            "outside/agent.jsonl".to_owned(),
        ),
        (
            project.join("l-old.jsonl"),
            "outside/session.jsonl".to_owned(),
        ),
        (
            threads.join("rollout-2026-03-02T09-00-00-x-fork.jsonl"),
            "codex/sessions/rollout-2026-03-02T09-00-00-x-fork.jsonl".to_owned(),
        ),
        (
            threads.join("rollout-2026-03-02T09-00-00-x-base.jsonl"),
            "outside/rollout.jsonl".to_owned(),
        ),
    ];
    for (source, target) in copies {
        let text = fs::read_to_string(source).unwrap();
        fs::write(path(&target), text.replace("l-nowhere", "l-old")).unwrap();
    }
    let links = [
        ("outside/agent.jsonl", format!("{agents}/agent-k-one.jsonl")),
        ("outside/session.jsonl", format!("{PROJECT}/l-old.jsonl")),
        (
            "outside/rollout.jsonl",
            "codex/sessions/rollout-2026-03-02T09-00-00-x-base.jsonl".to_owned(),
        ),
    ];
    for (target, link) in links {
        symlink(path(target), path(&link)).unwrap();
    }
    for (session, option) in [
        ("l-linked", AGENTS),
        ("l-lost", ANCESTORS),
        ("x-fork", ANCESTORS),
    ] {
        let arguments = ["--session", session, option];
        let message = fails(roots.path(), &arguments, 4, "PATH_ESCAPE");
        assert!(!message.contains("outside/"), "{message}");
    }
}

#[test]
fn unsupported_combinations_fail() {
    for range in ["--last", "--from-turn", "--to-turn"] {
        let arguments = ["--session", "l-new", ANCESTORS, range, "1"];
        fails(&fixtures(), &arguments, 2, "USAGE");
    }

    let home = "tests/fixtures/antigravity/home/.gemini/antigravity/brain";
    let transcript = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(home)
        .join("demo-conversation/.system_generated/logs/transcript_full.jsonl");
    for option in [AGENTS, ANCESTORS] {
        let arguments = ["--input", transcript.to_str().unwrap(), option];
        fails(&fixtures(), &arguments, 3, "UNSUPPORTED_FOR_PROVIDER");
    }
}
