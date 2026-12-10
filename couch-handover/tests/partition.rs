use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use couch_handover::encode::decode_document;
use couch_handover::output::OutputFile;
use couch_handover::partition::{Boundary, Partition, restore, split};
use couch_handover::tokens::Tokenizer;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const TOKENIZER: Tokenizer = Tokenizer::O200kBase;

fn document(contents: &[Value]) -> Value {
    let events: Vec<Value> = contents
        .iter()
        .enumerate()
        .map(|(index, content)| {
            let source = json!({"file": "source", "line": index + 10});
            json!({"seq": index + 1, "source_ref": source, "turn_id": null, "content": content})
        })
        .collect();
    json!({
        "schema_version": 1,
        "provider": "claude",
        "root_session_id": "demo",
        "warnings": [{"code": "A"}],
        "events": events,
    })
}

fn words(count: usize) -> Value {
    json!(" word".repeat(count))
}

fn split_at(document: &Value, boundaries: &[Boundary], budget: usize) -> Partition {
    let partition = split(document.clone(), boundaries, budget, TOKENIZER).unwrap();
    check_parts(&partition.files, budget);
    let restored = restore(&partition.files).unwrap();
    assert_eq!(restored.to_string(), document.to_string());
    partition
}

fn manifest(files: &[OutputFile]) -> Value {
    let manifest = files.last().unwrap();
    assert_eq!(manifest.name, "manifest.json");
    serde_json::from_slice(&manifest.bytes).unwrap()
}

fn check_parts(files: &[OutputFile], budget: usize) {
    let manifest = manifest(files);
    let parts = manifest["parts"].as_array().unwrap();
    assert_eq!(parts.len() + 1, files.len());
    for (part, file) in parts.iter().zip(files) {
        let text = std::str::from_utf8(&file.bytes).unwrap();
        let tokens = TOKENIZER.count(text);
        assert!(tokens <= budget, "{} has {tokens} of {budget}", file.name);
        assert_eq!(part["tokens"], tokens);
        assert_eq!(part["file"], file.name);
        assert_eq!(part["sha256"], sha256(&file.bytes));
    }
}

fn ranges(files: &[OutputFile]) -> Vec<(u64, u64)> {
    let manifest = manifest(files);
    let parts = manifest["parts"].as_array().unwrap();
    parts
        .iter()
        .map(|part| {
            (
                part["seq_from"].as_u64().unwrap(),
                part["seq_to"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn whole_turns_are_kept_together_when_they_fit() {
    use Boundary::{ToolGroup, Turn};

    let document = document(&[words(100), words(100), words(100), words(100), words(100)]);
    let boundaries = [Turn, ToolGroup, Turn, ToolGroup, ToolGroup];
    let partition = split_at(&document, &boundaries, 420);
    assert_eq!(ranges(&partition.files), [(1, 2), (3, 5)]);

    let partition = split_at(&document, &boundaries, 10_000);
    assert_eq!(ranges(&partition.files), [(1, 5)]);
}

#[test]
fn a_turn_above_the_budget_is_split_between_tool_groups_then_events() {
    use Boundary::{Event, ToolGroup, Turn};

    let document = document(&[words(100), words(100), words(100), words(100), words(100)]);
    let grouped = [Turn, ToolGroup, ToolGroup, Event, ToolGroup];
    let partition = split_at(&document, &grouped, 420);
    assert_eq!(ranges(&partition.files), [(1, 2), (3, 5)]);

    let linked = [Turn, Event, Event, Event, Event];
    let partition = split_at(&document, &linked, 420);
    let ranges = ranges(&partition.files);
    assert_eq!(ranges.first().unwrap().0, 1);
    assert_eq!(ranges.last().unwrap().1, 5);
    assert!(ranges.len() == 2, "{ranges:?}");
}

#[test]
fn the_exact_need_of_one_event_is_the_smallest_budget() {
    let document = document(&[words(5), words(300), words(5)]);
    let boundaries = [Boundary::Turn; 3];
    let error = split(document.clone(), &boundaries, 200, TOKENIZER).unwrap_err();
    assert_eq!((error.code, error.exit_code), ("TOKEN_BUDGET_EXCEEDED", 6));
    assert!(
        error
            .message
            .starts_with("event 2 (source line 11) alone needs ")
    );
    assert!(!error.message.contains("word"));

    let needed = error.message.split(' ').find_map(|word| {
        let number: usize = word.parse().ok()?;
        (number > 200).then_some(number)
    });
    let needed = needed.unwrap();
    assert!(split(document.clone(), &boundaries, needed - 1, TOKENIZER).is_err());
    let partition = split_at(&document, &boundaries, needed);
    assert_eq!(partition.summary.largest_tokens, needed);
}

#[test]
fn a_document_without_events_has_one_part() {
    let document = document(&[]);
    let partition = split_at(&document, &[], 1000);
    let part = &manifest(&partition.files)["parts"][0];
    assert_eq!(partition.summary.parts, 1);
    assert_eq!(part["seq_from"], Value::Null);
    assert_eq!(part["seq_to"], Value::Null);

    let error = split(document, &[], 1, TOKENIZER).unwrap_err();
    assert_eq!(error.code, "TOKEN_BUDGET_EXCEEDED");
}

#[test]
fn each_part_takes_its_own_format() {
    let call = |_| {
        let edits = json!([{"old": "a\"b", "new": ["c", {"d": null}]}, {"at": {"line": 3}}]);
        json!({"input": {"edits": edits}})
    };
    let text = |_| json!("line one\nline \"two\"\n".repeat(20));
    let mut contents: Vec<Value> = (0..20).map(call).collect();
    contents.extend((0..20).map(text));
    contents.extend((0..20).map(call));
    let document = document(&contents);
    let boundaries = vec![Boundary::Turn; contents.len()];

    let mut formats = HashSet::new();
    for budget in [600, 1200, 4000] {
        let partition = split_at(&document, &boundaries, budget);
        for part in manifest(&partition.files)["parts"].as_array().unwrap() {
            let format = part["format"].as_str().unwrap();
            let extension = if format == "hybrid" { "txt" } else { format };
            assert!(part["file"].as_str().unwrap().ends_with(extension));
            formats.insert(format.to_owned());
        }
    }
    assert!(formats.len() > 1, "{formats:?}");
}

#[test]
fn a_long_turn_is_split_into_full_parts() {
    let contents: Vec<Value> = (0..1000).map(|number| words(number % 40)).collect();
    let mut boundaries = vec![Boundary::ToolGroup; contents.len()];
    boundaries[0] = Boundary::Turn;
    let partition = split_at(&document(&contents), &boundaries, 2000);
    let fewest = partition.summary.total_tokens.div_ceil(2000);
    assert!(
        partition.summary.parts <= fewest + 1,
        "{}",
        partition.summary
    );
}

#[test]
fn damaged_parts_are_not_restored() {
    let document = document(&[words(100), words(100), words(100)]);
    let files = split_at(&document, &[Boundary::Turn; 3], 200).files;
    assert_eq!(files.len(), 4);

    let mut missing = files.clone();
    missing.remove(1);
    let mut changed = files.clone();
    changed[1].bytes.push(b'\n');
    let mut swapped = files.clone();
    let (left, right) = swapped.split_at_mut(1);
    std::mem::swap(&mut left[0].bytes, &mut right[0].bytes);
    let edit_manifest = |edit: fn(&mut Value)| {
        let mut files = files.clone();
        let mut manifest = manifest(&files);
        edit(&mut manifest);
        files.last_mut().unwrap().bytes = manifest.to_string().into_bytes();
        files
    };
    let reordered = edit_manifest(|manifest| manifest["parts"].as_array_mut().unwrap().swap(0, 1));
    let shortened = edit_manifest(|manifest| {
        manifest["parts"].as_array_mut().unwrap().pop();
    });
    let edited = edit_manifest(|manifest| manifest["document"]["warnings"] = json!([]));
    let newer = edit_manifest(|manifest| manifest["manifest_version"] = json!(2));
    let mut extra = files.clone();
    extra.insert(
        0,
        OutputFile {
            name: "part-9999.json".to_owned(),
            bytes: b"mine".to_vec(),
        },
    );
    for files in [
        missing, changed, swapped, reordered, shortened, edited, newer, extra,
    ] {
        assert_eq!(restore(&files).unwrap_err().code, "ENCODE_VERIFY_FAILED");
    }
}

struct Workspace(TempDir);

impl Workspace {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("work")).unwrap();
        Self(directory)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join("work").join(name)
    }

    fn command(&self, provider: &str, source: &Path, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_couch-handover"));
        command
            .env_clear()
            .env("HOME", self.0.path())
            .current_dir(self.0.path().join("work"))
            .args(["--provider", provider, "--input"])
            .arg(source)
            .args(arguments);
        command
    }

    fn split(&self, arguments: &[&str]) -> Output {
        let common = ["--format", "auto", "--include-tools", "--split-tokens"];
        let arguments = [&common[..], arguments].concat();
        self.command("claude", &fixture("claude/conversation.jsonl"), &arguments)
            .output()
            .unwrap()
    }

    fn names(&self, directory: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.path(directory))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn files(&self, directory: &str) -> Vec<OutputFile> {
        let mut names = self.names(directory);
        names.sort_by_key(|name| name == "manifest.json");
        names
            .into_iter()
            .map(|name| OutputFile {
                bytes: fs::read(self.path(directory).join(&name)).unwrap(),
                name,
            })
            .collect()
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn assert_success(output: &Output) {
    assert!(output.status.success(), "{}", stderr(output));
    assert!(output.stdout.is_empty());
}

fn assert_failure(output: &Output, exit_code: i32, code: &str) {
    let message = stderr(output);
    assert_eq!(output.status.code(), Some(exit_code), "{message}");
    assert!(output.stdout.is_empty());
    assert!(message.contains(&format!("error[{code}]: ")), "{message}");
}

#[test]
fn the_parts_of_a_session_restore_the_unsplit_document() {
    for (provider, source) in [
        ("claude", "claude/conversation.jsonl"),
        ("claude", "selection/turns.jsonl"),
        ("codex", "codex/conversation.jsonl"),
    ] {
        let workspace = Workspace::new();
        let source = fixture(source);
        let run = |arguments: &[&str]| {
            let arguments = [&["--include-tools"], arguments].concat();
            let mut command = workspace.command(provider, &source, &arguments);
            let output = command.output().unwrap();
            assert!(output.status.success(), "{}", stderr(&output));
            output
        };
        let toon = run(&["--stdout"]).stdout;
        let unsplit = decode_document(std::str::from_utf8(&toon).unwrap()).unwrap();

        let mut counts = Vec::new();
        for budget in [700, 1500, 50_000] {
            let name = budget.to_string();
            let arguments = ["--format", "auto", "--split-tokens", &name, "--output"];
            let first = run(&[&arguments[..], &[&name]].concat());
            let again = format!("{name}-again");
            run(&[&arguments[..], &[&again]].concat());

            let files = workspace.files(&name);
            assert_eq!(files, workspace.files(&again));
            check_parts(&files, budget);
            assert_eq!(restore(&files).unwrap().to_string(), unsplit.to_string());
            assert_eq!(manifest(&files)["document_sha256"], sha256(&toon));
            let hash = sha256(&files.last().unwrap().bytes);
            let message = stderr(&first);
            assert!(
                message.ends_with(&format!("output: {name}\nsha256: {hash}\n")),
                "{message}"
            );
            counts.push(files.len() - 1);
        }
        assert!(counts[0] > counts[1] && counts[2] == 1, "{counts:?}");
    }
}

#[test]
fn tool_calls_stay_with_their_results() {
    let workspace = Workspace::new();
    assert_success(&workspace.split(&["1000"]));
    let files = workspace.files("handover");
    assert!(files.len() > 2, "{}", files.len());

    let mut parts_of_calls = HashMap::<String, HashSet<usize>>::new();
    for (index, file) in files[..files.len() - 1].iter().enumerate() {
        let part = decode_document(std::str::from_utf8(&file.bytes).unwrap()).unwrap();
        for event in part["events"].as_array().unwrap() {
            if let Some(call_id) = event["call_id"].as_str() {
                let parts = parts_of_calls.entry(call_id.to_owned()).or_default();
                parts.insert(index);
            }
        }
    }
    assert!(!parts_of_calls.is_empty());
    let split: Vec<_> = parts_of_calls
        .iter()
        .filter(|(_, parts)| parts.len() > 1)
        .collect();
    assert!(split.is_empty(), "{split:?}");
}

#[test]
fn the_directory_is_private_and_an_equal_one_is_left_untouched() {
    let workspace = Workspace::new();
    let first = workspace.split(&["1500"]);
    assert_success(&first);
    assert_eq!(workspace.names(""), ["handover"]);
    let directory = fs::metadata(workspace.path("handover")).unwrap();
    assert_eq!(directory.mode() & 0o777, 0o700);
    for name in workspace.names("handover") {
        let file = fs::metadata(workspace.path("handover").join(name)).unwrap();
        assert_eq!(file.mode() & 0o777, 0o600);
    }

    fs::write(workspace.path("handover/notes.md"), "mine").unwrap();
    for arguments in [&["1500"][..], &["1500", "--force"]] {
        let output = workspace.split(arguments);
        assert_eq!(output, first);
        let current = fs::metadata(workspace.path("handover")).unwrap();
        assert_eq!(current.ino(), directory.ino());
    }

    for (name, mode) in [("handover", 0o755), ("handover/manifest.json", 0o644)] {
        fs::set_permissions(workspace.path(name), fs::Permissions::from_mode(mode)).unwrap();
    }
    let output = workspace.split(&["1500"]);
    assert_success(&output);
    let message = stderr(&output);
    assert!(
        message.contains("warning[OUTPUT_NOT_PRIVATE]: ") && message.contains(", count 2\n"),
        "{message}"
    );
    let current = fs::metadata(workspace.path("handover")).unwrap();
    assert_eq!(current.mode() & 0o777, 0o755);
}

#[test]
fn force_keeps_a_directory_that_is_not_an_unchanged_export() {
    type Edit = fn(&Path);
    let edits: [Edit; 6] = [
        |directory| fs::remove_file(directory.join("manifest.json")).unwrap(),
        |directory| fs::write(directory.join("manifest.json"), "{\"name\": \"app\"}").unwrap(),
        |directory| fs::write(directory.join("manifest.json"), "my notes").unwrap(),
        |directory| fs::write(directory.join("part-9999.json"), "mine").unwrap(),
        |directory| {
            let entries = fs::read_dir(directory).unwrap();
            let mut paths = entries.map(|entry| entry.unwrap().path());
            let part = paths.find(|path| !path.ends_with("manifest.json"));
            fs::write(part.unwrap(), "edited").unwrap();
        },
        |directory| {
            let entries = fs::read_dir(directory).unwrap();
            let mut paths = entries.map(|entry| entry.unwrap().path());
            let part = paths.find(|path| !path.ends_with("manifest.json"));
            fs::remove_file(part.unwrap()).unwrap();
        },
    ];
    let workspace = Workspace::new();
    fs::create_dir(workspace.path("handover")).unwrap();
    let path = workspace.path("handover/manifest.json");
    let empty = r#"{"manifest_version":1,"parts":[]}"#;
    fs::write(&path, empty).unwrap();
    for arguments in [&["50000"][..], &["50000", "--force"]] {
        assert_failure(&workspace.split(arguments), 5, "OUTPUT_NOT_VERIFIED");
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), empty);

    for edit in edits {
        let workspace = Workspace::new();
        assert_success(&workspace.split(&["700"]));
        edit(&workspace.path("handover"));
        let before = workspace.files("handover");
        for arguments in [&["50000"][..], &["50000", "--force"]] {
            assert_failure(&workspace.split(arguments), 5, "OUTPUT_NOT_VERIFIED");
        }
        assert_eq!(workspace.files("handover"), before);
        assert_eq!(workspace.names(""), ["handover"]);
    }
}

#[test]
fn force_keeps_a_directory_whose_manifest_was_edited() {
    let workspace = Workspace::new();
    assert_success(&workspace.split(&["700"]));
    let path = workspace.path("handover/manifest.json");
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let edits: [fn(&mut Value); 11] = [
        |manifest| manifest["note"] = json!("mine"),
        |manifest| manifest["tokenizer"] = json!("other"),
        |manifest| manifest["token_budget"] = json!("700"),
        |manifest| manifest["token_budget"] = json!(1),
        |manifest| manifest["document"]["warnings"] = json!(["edited"]),
        |manifest| manifest["parts"][0]["note"] = json!("mine"),
        |manifest| manifest["parts"][0]["tokens"] = json!(1),
        |manifest| manifest["parts"][0]["format"] = json!("other"),
        |manifest| manifest["parts"][0]["turn_id_from"] = json!("other"),
        |manifest| manifest["parts"][0]["turn_id_to"] = json!("other"),
        |manifest| {
            let part = manifest["parts"][0].as_object_mut().unwrap();
            part.remove("turn_id_to").unwrap();
        },
    ];
    for (index, edit) in edits.iter().enumerate() {
        let mut manifest = original.clone();
        edit(&mut manifest);
        let edited = format!("{manifest:#}\n");
        fs::write(&path, &edited).unwrap();
        let output = workspace.split(&["50000", "--force"]);
        assert!(!output.status.success(), "edit {index}");
        assert_failure(&output, 5, "OUTPUT_NOT_VERIFIED");
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    }

    fs::write(&path, format!("{original:#}\n")).unwrap();
    assert_success(&workspace.split(&["50000", "--force"]));
}

#[test]
fn force_replaces_all_old_parts_and_nothing_else() {
    let workspace = Workspace::new();
    assert_success(&workspace.split(&["700"]));
    let many = workspace.files("handover");

    assert_failure(&workspace.split(&["50000"]), 5, "OUTPUT_EXISTS");
    assert_eq!(workspace.files("handover"), many);

    fs::write(workspace.path("handover/notes.md"), "mine").unwrap();
    for arguments in [&["50000"][..], &["50000", "--force"]] {
        assert_failure(&workspace.split(arguments), 5, "OUTPUT_HAS_OTHER_FILES");
    }
    assert_eq!(
        fs::read(workspace.path("handover/notes.md")).unwrap(),
        b"mine"
    );
    fs::remove_file(workspace.path("handover/notes.md")).unwrap();
    assert_eq!(workspace.files("handover"), many);

    assert_success(&workspace.split(&["50000", "--force", "--output", "handover/"]));
    assert_eq!(workspace.files("handover").len(), 2);
    assert_eq!(workspace.names(""), ["handover"]);
}

#[test]
fn only_a_missing_or_empty_directory_is_filled() {
    let workspace = Workspace::new();
    fs::create_dir(workspace.path("empty")).unwrap();
    assert_success(&workspace.split(&["1500", "--output", "empty"]));
    assert!(
        workspace
            .names("empty")
            .contains(&"manifest.json".to_owned())
    );

    fs::write(workspace.path("file"), "mine").unwrap();
    symlink("empty", workspace.path("link")).unwrap();
    symlink("nowhere", workspace.path("dangling")).unwrap();
    fs::create_dir_all(workspace.path("nested/manifest.json")).unwrap();
    for target in ["file", "link", "link/", "dangling", "nested"] {
        for force in [&[][..], &["--force"]] {
            let arguments = [&["1500", "--output", target][..], force].concat();
            assert_failure(&workspace.split(&arguments), 5, "OUTPUT_NOT_REGULAR");
        }
    }
    let missing = workspace.split(&["1500", "--output", "missing/out"]);
    assert_failure(&missing, 5, "OUTPUT_FAILED");
    assert_eq!(
        workspace.names(""),
        ["dangling", "empty", "file", "link", "nested"]
    );
}

#[test]
fn a_directory_that_holds_the_source_is_not_replaced() {
    let workspace = Workspace::new();
    fs::create_dir(workspace.path("handover")).unwrap();
    let source = workspace.path("handover/part-0001.json");
    fs::copy(fixture("claude/conversation.jsonl"), &source).unwrap();
    let arguments = ["--format", "auto", "--split-tokens", "5000", "--force"];
    let output = workspace.command("claude", &source, &arguments).output();
    assert_failure(&output.unwrap(), 5, "OUTPUT_IS_SOURCE");
    assert_eq!(workspace.names("handover"), ["part-0001.json"]);
}

#[test]
fn only_one_of_several_competing_runs_creates_the_directory() {
    let workspace = Workspace::new();
    let source = fixture("claude/conversation.jsonl");
    let runs: Vec<_> = (1..=6)
        .map(|last| {
            let last = last.to_string();
            let arguments = [
                "--format",
                "auto",
                "--split-tokens",
                "5000",
                "--last",
                &last,
            ];
            workspace
                .command("claude", &source, &arguments)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut winners = 0;
    for run in runs {
        let output = run.wait_with_output().unwrap();
        if output.status.success() {
            winners += 1;
        } else {
            assert_failure(&output, 5, "OUTPUT_EXISTS");
        }
    }
    assert_eq!(winners, 1);
    assert_eq!(workspace.names(""), ["handover"]);
    restore(&workspace.files("handover")).unwrap();
}

#[test]
fn an_event_above_the_budget_leaves_no_directory() {
    let workspace = Workspace::new();
    assert_failure(&workspace.split(&["50"]), 6, "TOKEN_BUDGET_EXCEEDED");
    assert!(workspace.names("").is_empty());
}

#[test]
fn wrong_options_fail_before_the_source_is_read() {
    let workspace = Workspace::new();
    let source = Path::new("/nonexistent/transcript.jsonl");
    for arguments in [
        &["--split-tokens", "500"][..],
        &["--split-tokens", "500", "--format", "json"],
        &["--split-tokens", "0", "--format", "auto"],
        &["--split-tokens", "500", "--format", "auto", "--stdout"],
        &["--split-tokens", "500", "--format", "auto", "--copy"],
        &[
            "--split-tokens",
            "500",
            "--format",
            "auto",
            "--max-bytes",
            "9",
        ],
    ] {
        let output = workspace.command("claude", source, arguments).output();
        assert_failure(&output.unwrap(), 2, "USAGE");
    }
}
