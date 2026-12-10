use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/selection/turns.jsonl")
}

fn run(input: &Path, extra: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_couch-handover"))
        .env_clear()
        .env("HOME", home.path())
        .env("CLAUDE_CONFIG_DIR", home.path())
        .env("CODEX_HOME", home.path())
        .current_dir(home.path())
        .args(["--provider", "claude", "--stdout", "--input"])
        .arg(input)
        .args(extra)
        .output()
        .unwrap()
}

fn export(extra: &[&str]) -> Value {
    let output = run(&fixture(), extra);
    assert!(output.status.success(), "{}", stderr(&output));
    toon_format::decode_strict(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn assert_failure(output: &Output, exit_code: i32, code: &str) {
    let message = stderr(output);
    assert_eq!(output.status.code(), Some(exit_code), "{message}");
    assert!(output.stdout.is_empty());
    assert!(
        message.starts_with(&format!("error[{code}]: ")),
        "{message}"
    );
    assert_eq!(message.lines().count(), 1, "{message}");
}

fn event_ids(document: &Value) -> Vec<&str> {
    let events = document["events"].as_array().unwrap();
    events
        .iter()
        .map(|event| event["event_id"].as_str().unwrap())
        .collect()
}

fn excluded(document: &Value, reason: &str) -> u64 {
    let exclusions = document["statistics"]["exclusions"].as_array().unwrap();
    exclusions
        .iter()
        .find(|entry| entry["name"] == reason)
        .map_or(0, |entry| entry["count"].as_u64().unwrap())
}

fn warnings(document: &Value) -> Vec<(&str, u64, u64)> {
    let warnings = document["warnings"].as_array().unwrap();
    warnings
        .iter()
        .map(|warning| {
            (
                warning["code"].as_str().unwrap(),
                warning["line"].as_u64().unwrap(),
                warning["count"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn assert_range(document: &Value, from: u64, to: u64) {
    let range = json!({"from": from, "to": to});
    assert_eq!(document["selection"]["turn_range"], range);
    assert_eq!(document["sessions"][0]["turn_range"], range);
    assert_eq!(document["selection"]["total_turns"], 5);
}

#[test]
fn a_full_export_keeps_the_events_before_the_first_turn() {
    let document = export(&[]);
    assert_range(&document, 1, 5);
    assert_eq!(
        event_ids(&document),
        [
            "t00", "t01", "t04", "t05", "t07", "t09", "t10", "t13", "t14", "t15"
        ]
    );
    assert_eq!(document["events"][0]["turn_id"], Value::Null);
    assert_eq!(excluded(&document, "outside_turn_range"), 0);
    assert_eq!(excluded(&document, "tool_call"), 4);
    assert_eq!(excluded(&document, "tool_result"), 3);
}

#[test]
fn ranges_are_inclusive_and_renumber_only_the_sequence() {
    let document = export(&["--from-turn", "2", "--to-turn", "3"]);
    assert_range(&document, 2, 3);
    assert_eq!(event_ids(&document), ["t05", "t07", "t09"]);
    assert_eq!(document["events"][0]["seq"], 1);
    assert_eq!(document["events"][0]["turn_id"], "turn-2");
    assert_eq!(document["events"][2]["turn_id"], "turn-3");
    assert_eq!(excluded(&document, "outside_turn_range"), 12);
    assert_eq!(excluded(&document, "tool_call"), 1);
    assert_eq!(excluded(&document, "tool_result"), 1);
    let options = &document["selection"]["options"];
    assert_eq!(
        (&options["from_turn"], &options["to_turn"], &options["last"]),
        (&json!(2), &json!(3), &Value::Null)
    );

    let open_end = export(&["--from-turn", "4"]);
    assert_range(&open_end, 4, 5);
    assert_eq!(event_ids(&open_end), ["t10", "t13", "t14", "t15"]);
    let open_start = export(&["--to-turn", "1"]);
    assert_range(&open_start, 1, 1);
    assert_eq!(event_ids(&open_start), ["t01", "t04"]);
}

#[test]
fn last_selects_the_final_turns_or_all_of_them() {
    let document = export(&["--last", "2", "--include-tools"]);
    assert_range(&document, 4, 5);
    assert_eq!(
        event_ids(&document),
        ["t10", "t11", "t12", "t13", "t14", "t15", "t16"]
    );

    for last in ["5", "99"] {
        let all = export(&["--last", last]);
        assert_range(&all, 1, 5);
        assert_eq!(event_ids(&all).first(), Some(&"t01"));
        assert_eq!(event_ids(&all).last(), Some(&"t15"));
        assert_eq!(excluded(&all, "outside_turn_range"), 1);
    }
}

#[test]
fn a_range_beyond_the_last_turn_fails() {
    for range in [
        &["--from-turn", "6"][..],
        &["--to-turn", "6"],
        &["--from-turn", "5", "--to-turn", "6"],
    ] {
        assert_failure(&run(&fixture(), range), 3, "TURN_OUT_OF_RANGE");
    }
}

#[test]
fn included_tools_keep_their_content_and_place() {
    let document = export(&["--include-tools"]);
    assert_eq!(event_ids(&document).len(), 17);
    assert_eq!(excluded(&document, "tool_call"), 0);
    let call = &document["events"][6];
    let result = &document["events"][8];
    assert_eq!(
        (&call["kind"], &result["kind"]),
        (&json!("tool_call"), &json!("tool_result"))
    );
    assert_eq!(
        (&call["call_id"], &result["call_id"]),
        (&json!("toolu_edge"), &json!("toolu_edge"))
    );
    assert_eq!(
        call["content"],
        json!({"name": "Bash", "input": {"command": "make"}})
    );
    assert_eq!(
        result["content"],
        json!({"status": null, "output": "built"})
    );
    assert_eq!(document["events"][3]["content"]["status"], "error");
    assert_eq!(warnings(&document), [("UNRESOLVED_REFERENCE", 17, 1)]);
}

#[test]
fn a_tool_pair_split_by_the_range_is_reported_and_unchanged() {
    let whole = export(&["--include-tools"]);
    let call = export(&["--from-turn", "2", "--to-turn", "2", "--include-tools"]);
    assert_eq!(event_ids(&call), ["t05", "t06"]);
    assert_eq!(call["events"][1]["content"], whole["events"][6]["content"]);
    assert_eq!(warnings(&call), [("UNRESOLVED_REFERENCE", 7, 1)]);
    assert_eq!(call["warnings"][0]["block"], 0);

    let result = export(&["--from-turn", "3", "--to-turn", "3", "--include-tools"]);
    assert_eq!(event_ids(&result), ["t07", "t08", "t09"]);
    assert_eq!(
        result["events"][1]["content"],
        whole["events"][8]["content"]
    );
    assert_eq!(warnings(&result), [("UNRESOLVED_REFERENCE", 9, 1)]);

    let both = export(&["--from-turn", "2", "--to-turn", "3", "--include-tools"]);
    assert!(warnings(&both).is_empty());
}

#[test]
fn answers_in_excluded_tools_are_reported() {
    assert_eq!(warnings(&export(&[])), [("USER_ANSWERS_IN_TOOLS", 13, 1)]);
    assert_eq!(
        warnings(&export(&["--last", "2"])),
        [("USER_ANSWERS_IN_TOOLS", 13, 1)]
    );
    assert!(warnings(&export(&["--to-turn", "3"])).is_empty());
}

#[test]
fn conflicting_options_fail_before_the_source_is_read() {
    let missing = Path::new("/nonexistent/transcript.jsonl");
    for options in [
        &["--last", "1", "--from-turn", "1"][..],
        &["--last", "1", "--to-turn", "1"],
        &["--last", "1", "--from-turn", "1", "--to-turn", "1"],
        &["--last", "0"],
        &["--from-turn", "0"],
        &["--to-turn", "0"],
        &["--from-turn", "3", "--to-turn", "2"],
        &["--last", "1", "--from-turn", "1", "--include-tools"],
    ] {
        assert_failure(&run(missing, options), 2, "USAGE");
    }
}

#[test]
fn max_bytes_fails_instead_of_cutting() {
    for format in ["toon", "json", "auto"] {
        let full = run(&fixture(), &["--format", format, "--max-bytes", "9999"]);
        assert!(full.status.success());
        let size = full.stdout.len().to_string();
        let exact = run(&fixture(), &["--format", format, "--max-bytes", &size]);
        assert!(exact.status.success(), "{}", stderr(&exact));
        assert_eq!(exact.stdout.len(), full.stdout.len());

        let below = (full.stdout.len() - 1).to_string();
        let output = run(&fixture(), &["--format", format, "--max-bytes", &below]);
        assert_failure(&output, 6, "OUTPUT_TOO_LARGE");
    }
}
