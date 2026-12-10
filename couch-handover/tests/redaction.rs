use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

const MARKER: &str = "S3NT1NEL";

struct Workspace(TempDir);

impl Workspace {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn source(&self, fixture: &str) -> PathBuf {
        let api_key = format!("{}{}", "ghp_", MARKER.repeat(3));
        let aws_key = format!("{}{}", "AKIA", MARKER.repeat(2));
        let pem_body = format!("{}\\n{MARKER}", MARKER.repeat(8));
        let pem = format!(
            "-----BEGIN RSA {0}-----\\n{pem_body}\\n-----END RSA {0}-----",
            "PRIVATE KEY"
        );
        let cut_pem = format!(
            "1→-----BEGIN {0}-----\\n2→{1}\\n3→{MARKER}\\n\\nsee -----BEGIN {0}----- above",
            "PRIVATE KEY",
            MARKER.repeat(8)
        );
        let template = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/redaction")
            .join(format!("{fixture}.jsonl"));
        let text = fs::read_to_string(template)
            .unwrap()
            .replace("{{API_KEY}}", &api_key)
            .replace("{{AWS_KEY}}", &aws_key)
            .replace("{{PEM}}", &pem)
            .replace("{{CUT_PEM}}", &cut_pem)
            .replace("{{PHRASE}}", &format!("{MARKER} with spaces {MARKER}"))
            .replace("{{OPAQUE}}", &format!("{MARKER}-opaque.1"));
        assert!(!text.contains("{{") && text.contains(MARKER));
        let path = self.path("source.jsonl");
        fs::write(&path, text).unwrap();
        path
    }

    fn rules(&self, rules: &str) -> String {
        let path = self.path("rules.json");
        fs::write(&path, rules).unwrap();
        path.to_str().unwrap().to_owned()
    }

    fn run(&self, source: &Path, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_couch-handover"))
            .env_clear()
            .env("HOME", self.0.path())
            .env("CLAUDE_CONFIG_DIR", self.0.path())
            .env("CODEX_HOME", self.0.path())
            .current_dir(self.0.path())
            .args(["--provider", "claude", "--input"])
            .arg(source)
            .args(arguments)
            .output()
            .unwrap()
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn document(output: &Output) -> Value {
    assert!(output.status.success(), "{}", stderr(output));
    toon_format::decode_strict(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
}

fn assert_failure(output: &Output, exit_code: i32, code: &str) -> String {
    let message = stderr(output);
    assert_eq!(output.status.code(), Some(exit_code), "{message}");
    assert!(output.stdout.is_empty());
    assert!(
        message.starts_with(&format!("error[{code}]: ")),
        "{message}"
    );
    assert!(!message.contains(MARKER), "{message}");
    message
}

fn content<'a>(document: &'a Value, event_id: &str) -> &'a Value {
    let events = document["events"].as_array().unwrap();
    let event = events.iter().find(|event| event["event_id"] == event_id);
    &event.unwrap()["content"]
}

#[test]
fn every_built_in_rule_masks_its_form() {
    let workspace = Workspace::new();
    let source = workspace.source("secrets");
    let document = document(&workspace.run(&source, &["--stdout", "--include-tools"]));

    assert_eq!(
        content(&document, "r1"),
        "키는[REDACTED:api-key]입니다. AWS [REDACTED:api-key]\n\
         curl -H \"[REDACTED:authorization-header]\" -H '[REDACTED:authorization-header]'\n\
         [REDACTED:authorization-header]\n\
         then [REDACTED:bearer-token]"
    );
    assert_eq!(
        content(&document, "r2"),
        "export DB_PASSWORD='[REDACTED:credential-assignment]'\n\
         client_secret = [REDACTED:credential-assignment]\n\
         mysql --password [REDACTED:credential-assignment] demo\n\
         if token == other: max_tokens = 10, Token::new()"
    );
    assert_eq!(
        content(&document, "r3"),
        "[REDACTED:private-key]\nkept after the key"
    );
    let key = "[REDACTED:credential-key]";
    assert_eq!(
        content(&document, "r4"),
        &json!({"name": "Deploy", "input": {
            "env": {
                "API_KEY": key,
                "credentials": {"list": [key, 7], "user": key},
                "region": "eu",
            },
            "headers": [{"Authorization": key}],
            "note": "plain",
            "payload": "{\"password\":\"[REDACTED:credential-assignment]\",\"port\":1}",
            "[REDACTED:api-key]": "value",
        }})
    );
    assert_eq!(
        content(&document, "r5")["output"],
        "{\"body\":\"{\\\"refresh_token\\\": \\\"[REDACTED:credential-assignment]\\\", \\\"ok\\\": true}\"}"
    );
    assert_eq!(content(&document, "r6"), "ticket ACME-1234 for customer");
    assert_eq!(
        content(&document, "r7"),
        &format!(
            "1→[REDACTED:private-key]\n\nsee -----BEGIN {}----- above",
            "PRIVATE KEY"
        )
    );

    let statistics = &document["statistics"];
    assert_eq!(statistics["redacted_records"], 6);
    assert_eq!(
        statistics["redactions"],
        json!([
            {"name": "api-key", "count": 3},
            {"name": "authorization-header", "count": 3},
            {"name": "bearer-token", "count": 1},
            {"name": "credential-assignment", "count": 5},
            {"name": "credential-key", "count": 4},
            {"name": "private-key", "count": 2},
        ])
    );
}

#[test]
fn no_secret_reaches_any_output() {
    let workspace = Workspace::new();
    let source = workspace.source("secrets");
    for format in ["toon", "json", "auto"] {
        let arguments = ["--stdout", "--include-tools", "--format", format];
        let output = workspace.run(&source, &arguments);
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout.clone()).unwrap();
        assert!(!text.contains(MARKER) && !stderr(&output).contains(MARKER));
    }

    let output = workspace.run(&source, &["--include-tools"]);
    assert!(output.status.success() && output.stdout.is_empty());
    let file = fs::read_to_string(workspace.path("handover.toon")).unwrap();
    assert!(file.contains("[REDACTED:") && !file.contains(MARKER));
    assert!(!stderr(&output).contains(MARKER));
}

#[test]
fn diagnostics_and_metadata_are_masked() {
    let workspace = Workspace::new();
    let source = workspace.source("type-name");
    let message = assert_failure(&workspace.run(&source, &["--stdout"]), 4, "UNKNOWN_RECORD");
    assert!(message.contains("record:[REDACTED:api-key]"), "{message}");

    let output = workspace.run(&source, &["--stdout", "--allow-unknown"]);
    let warning = &document(&output)["warnings"][0];
    assert_eq!(warning["code"], "UNKNOWN_RECORD");
    assert_eq!(warning["subject"], "record:[REDACTED:api-key]");
    let printed = stderr(&output);
    assert!(printed.starts_with("warning[UNKNOWN_RECORD]: "));
    assert!(printed.contains("[REDACTED:api-key]") && !printed.contains(MARKER));
}

#[test]
fn equal_keys_after_masking_fail() {
    let workspace = Workspace::new();
    let source = workspace.source("collision");
    let arguments = ["--stdout", "--include-tools"];
    let message = assert_failure(
        &workspace.run(&source, &arguments),
        6,
        "REDACTION_KEY_COLLISION",
    );
    assert!(message.contains("line 2"), "{message}");
    assert!(workspace.run(&source, &["--stdout"]).status.success());
}

#[test]
fn user_rules_run_first_and_in_file_order() {
    let workspace = Workspace::new();
    let source = workspace.source("secrets");
    let rules = workspace.rules(
        r#"[
            {"id": "ticket", "pattern": "ACME-[0-9]+"},
            {"id": "ticket-late", "pattern": "ticket ACME-[0-9]{4}"},
            {"id": "any-marker", "pattern": "S3NT1NEL"},
            {"id": "region", "key": "REGION"},
            {"id": "port", "key": "port"},
            {"id": "kind-word", "pattern": "message|Deploy|redacted|REDACTED"}
        ]"#,
    );
    let arguments = ["--stdout", "--include-tools", "--redact-rules", &rules];
    let output = workspace.run(&source, &arguments);
    let document = document(&output);
    assert_eq!(
        content(&document, "r6"),
        "[REDACTED:ticket-late][REDACTED:ticket] for customer"
    );
    let header = content(&document, "r1").as_str().unwrap();
    assert!(
        header.contains(
            "[REDACTED:authorization-header][REDACTED:any-marker][REDACTED:authorization-header]"
        ),
        "{header}"
    );
    assert!(!header.contains("opaque"), "{header}");
    let input = &content(&document, "r4")["input"];
    assert_eq!(input["env"]["region"], "[REDACTED:region]");
    let payload = input["payload"].as_str().unwrap();
    assert!(payload.ends_with("\"port\":[REDACTED:port]"), "{payload}");
    assert_eq!(content(&document, "r4")["name"], "[REDACTED:kind-word]");

    assert_eq!(document["events"][0]["kind"], "message");
    assert_eq!(document["selection"]["options"]["user_redact_rules"], 6);
    assert!(!String::from_utf8(output.stdout).unwrap().contains(MARKER));
}

#[test]
fn bad_rules_fail_before_the_source_is_read() {
    let workspace = Workspace::new();
    let missing = workspace.path("missing.jsonl");
    for rules in [
        "not json S3NT1NEL",
        r#"{"id": "a", "pattern": "x"}"#,
        r#"[{"id": "a"}]"#,
        r#"[{"id": "a", "pattern": "x", "key": "y"}]"#,
        r#"[{"id": "a", "pattern": "x", "extra": 1}]"#,
        r#"[{"id": "a", "pattern": "S3NT1NEL("}]"#,
        r#"[{"id": "a", "pattern": "x*"}]"#,
        r#"[{"id": "a", "key": ""}]"#,
        r#"[{"id": "S3NT1NEL id", "pattern": "x"}]"#,
        r#"[{"id": "a", "pattern": "x"}, {"id": "a", "key": "y"}]"#,
        r#"[{"id": "api-key", "pattern": "x"}]"#,
    ] {
        let path = workspace.rules(rules);
        let output = workspace.run(&missing, &["--stdout", "--redact-rules", &path]);
        assert_failure(&output, 2, "INVALID_REDACT_RULES");
    }
    let output = workspace.run(&missing, &["--stdout", "--redact-rules", "absent.json"]);
    assert_failure(&output, 2, "INVALID_REDACT_RULES");
}

#[test]
fn no_redact_is_explicit_and_reported() {
    let workspace = Workspace::new();
    let source = workspace.source("secrets");
    let output = workspace.run(&source, &["--stdout", "--no-redact"]);
    let document = document(&output);
    assert!(stderr(&output).starts_with("warning[REDACTION_DISABLED]: "));
    assert!(content(&document, "r2").as_str().unwrap().contains(MARKER));
    assert_eq!(document["selection"]["options"]["no_redact"], true);
    assert_eq!(document["statistics"]["redactions"], json!([]));
}
