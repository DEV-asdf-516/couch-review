use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use sha2::{Digest, Sha256};
use tempfile::TempDir;

struct Workspace {
    directory: TempDir,
    source: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("work")).unwrap();
        fs::create_dir(directory.path().join("bin")).unwrap();
        let source = directory.path().join("transcript.jsonl");
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude/conversation.jsonl");
        fs::copy(fixture, &source).unwrap();
        Self { directory, source }
    }

    fn work(&self) -> PathBuf {
        self.directory.path().join("work")
    }

    fn bin(&self) -> PathBuf {
        self.directory.path().join("bin")
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_couch-handover"));
        command
            .env_clear()
            .env("HOME", self.directory.path())
            .env("CLAUDE_CONFIG_DIR", self.directory.path())
            .env("CODEX_HOME", self.directory.path())
            .env("PATH", self.bin())
            .current_dir(self.work())
            .args(["--provider", "claude", "--input"])
            .arg(&self.source)
            .args(arguments);
        command
    }

    fn run(&self, arguments: &[&str]) -> Output {
        self.command(arguments).output().unwrap()
    }

    fn document(&self) -> Vec<u8> {
        let output = self.run(&["--stdout"]);
        assert!(output.status.success(), "{}", stderr(&output));
        output.stdout
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.work())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn add_program(&self, name: &str, script: &str) {
        let path = self.bin().join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
    }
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
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o777
}

#[test]
fn a_new_file_is_private_and_holds_the_document() {
    let workspace = Workspace::new();
    let document = workspace.document();
    let hash: String = Sha256::digest(&document)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    let output = workspace.run(&[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(output.stdout.is_empty());
    assert_eq!(
        stderr(&output),
        format!("output: ./handover.toon\nsha256: {hash}\n")
    );
    let target = workspace.work().join("handover.toon");
    assert_eq!(fs::read(&target).unwrap(), document);
    assert_eq!(mode(&target), 0o600);

    let named = workspace.run(&["--output", "named.toon"]);
    assert!(named.status.success(), "{}", stderr(&named));
    assert_eq!(workspace.files(), ["handover.toon", "named.toon"]);
}

#[test]
fn the_default_file_is_named_after_the_written_format() {
    for format in ["toon", "json", "auto"] {
        let workspace = Workspace::new();
        let output = workspace.run(&["--format", format]);
        let message = stderr(&output);
        assert!(output.status.success(), "{message}");
        let chosen = message
            .strip_prefix("format: ")
            .and_then(|line| line.split(' ').next());
        let extension = match chosen.unwrap_or(format) {
            "hybrid" => "txt",
            pure => pure,
        };
        let name = format!("handover.{extension}");
        assert!(
            message.contains(&format!("output: ./{name}\n")),
            "{message}"
        );
        assert_eq!(workspace.files(), [name]);

        let named = workspace.run(&["--format", format, "--output", "named.toon"]);
        assert!(named.status.success(), "{}", stderr(&named));
        assert!(workspace.work().join("named.toon").is_file());
    }
}

#[test]
fn an_equal_file_is_left_untouched() {
    let workspace = Workspace::new();
    let target = workspace.work().join("handover.toon");
    fs::write(&target, workspace.document()).unwrap();
    fs::set_permissions(&target, Permissions::from_mode(0o640)).unwrap();
    let before = fs::metadata(&target).unwrap();

    for arguments in [&[][..], &["--force"]] {
        let output = workspace.run(arguments);
        assert!(output.status.success(), "{}", stderr(&output));
        assert!(stderr(&output).starts_with("warning[OUTPUT_NOT_PRIVATE]: "));
        let after = fs::metadata(&target).unwrap();
        assert_eq!(after.ino(), before.ino());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
        assert_eq!(mode(&target), 0o640);
    }
    assert_eq!(workspace.files(), ["handover.toon"]);
}

#[test]
fn a_different_file_is_replaced_only_with_force() {
    let workspace = Workspace::new();
    let target = workspace.work().join("handover.toon");
    fs::write(&target, "my notes").unwrap();

    assert_failure(&workspace.run(&[]), 5, "OUTPUT_EXISTS");
    assert_eq!(fs::read(&target).unwrap(), b"my notes");
    assert_eq!(workspace.files(), ["handover.toon"]);

    let output = workspace.run(&["--force"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(fs::read(&target).unwrap(), workspace.document());
    assert_eq!(mode(&target), 0o600);
    assert_eq!(workspace.files(), ["handover.toon"]);
}

#[test]
fn symlinks_and_directories_are_never_replaced() {
    let workspace = Workspace::new();
    let victim = workspace.directory.path().join("victim");
    fs::write(&victim, workspace.document()).unwrap();
    symlink(&victim, workspace.work().join("link")).unwrap();
    symlink("nowhere", workspace.work().join("dangling")).unwrap();
    fs::create_dir(workspace.work().join("folder")).unwrap();

    for target in ["link", "dangling", "folder"] {
        for force in [&[][..], &["--force"]] {
            let arguments = [&["--output", target][..], force].concat();
            assert_failure(&workspace.run(&arguments), 5, "OUTPUT_NOT_REGULAR");
        }
    }
    assert_eq!(workspace.files(), ["dangling", "folder", "link"]);
    assert!(workspace.work().join("link").is_symlink());
    assert!(!workspace.work().join("nowhere").exists());

    assert_failure(
        &workspace.run(&["--output", "missing/out.toon"]),
        5,
        "OUTPUT_FAILED",
    );
}

#[test]
fn a_source_is_never_the_target() {
    let workspace = Workspace::new();
    let original = fs::read(&workspace.source).unwrap();
    let source = workspace.source.to_str().unwrap().to_owned();
    fs::hard_link(&source, workspace.work().join("alias")).unwrap();

    for target in [source.as_str(), "../transcript.jsonl", "alias"] {
        for force in [&[][..], &["--force"]] {
            let arguments = [&["--output", target][..], force].concat();
            assert_failure(&workspace.run(&arguments), 5, "OUTPUT_IS_SOURCE");
        }
    }
    assert_eq!(fs::read(&source).unwrap(), original);
    assert_eq!(workspace.files(), ["alias"]);
}

#[test]
fn only_one_of_several_competing_runs_creates_the_file() {
    let workspace = Workspace::new();
    let runs: Vec<_> = (1..=6)
        .map(|last| {
            workspace
                .command(&["--last", &last.to_string()])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();

    let mut winners = Vec::new();
    for (index, run) in runs.into_iter().enumerate() {
        let output = run.wait_with_output().unwrap();
        if output.status.success() {
            winners.push((index + 1).to_string());
        } else {
            assert_failure(&output, 5, "OUTPUT_EXISTS");
        }
    }
    let [winner] = &winners[..] else {
        panic!("{winners:?}");
    };
    let expected = workspace.run(&["--stdout", "--last", winner]).stdout;
    let written = fs::read(workspace.work().join("handover.toon")).unwrap();
    assert_eq!(written, expected);
    assert_eq!(workspace.files(), ["handover.toon"]);
}

#[test]
fn a_failed_export_leaves_no_file() {
    let workspace = Workspace::new();
    let output = workspace.run(&["--max-bytes", "10"]);
    assert_failure(&output, 6, "OUTPUT_TOO_LARGE");
    assert!(workspace.files().is_empty());
}

#[test]
fn stdout_holds_only_the_document() {
    let workspace = Workspace::new();
    let output = workspace.run(&["--stdout"]);
    assert!(output.status.success());
    assert!(output.stdout.starts_with(b"schema_version: 1\n"));
    assert!(output.stderr.is_empty());
    let golden =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/claude-conversation.toon");
    assert_eq!(output.stdout, fs::read(golden).unwrap());
    assert!(workspace.files().is_empty());
}

const CLIPBOARD: &str = if cfg!(target_os = "macos") {
    "pbcopy"
} else {
    "wl-copy"
};

#[test]
fn copy_sends_the_document_to_the_clipboard_program() {
    let workspace = Workspace::new();
    workspace.add_program(
        CLIPBOARD,
        "echo noise; echo noise >&2; echo $# > \"$0.count\"; /bin/cat > \"$0.received\"",
    );
    let output = workspace.run(&["--copy"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
    let received = workspace.bin().join(format!("{CLIPBOARD}.received"));
    assert_eq!(fs::read(received).unwrap(), workspace.document());
    let count = workspace.bin().join(format!("{CLIPBOARD}.count"));
    assert_eq!(fs::read_to_string(count).unwrap().trim(), "0");
    assert!(workspace.files().is_empty());
}

#[test]
#[cfg(not(target_os = "macos"))]
fn copy_uses_xclip_when_wl_copy_is_not_installed() {
    let workspace = Workspace::new();
    workspace.add_program(
        "xclip",
        "echo \"$@\" > \"$0.arguments\"; /bin/cat > \"$0.received\"",
    );
    let output = workspace.run(&["--copy"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let received = workspace.bin().join("xclip.received");
    assert_eq!(fs::read(received).unwrap(), workspace.document());
    let arguments = fs::read_to_string(workspace.bin().join("xclip.arguments")).unwrap();
    assert_eq!(arguments.trim(), "-selection clipboard");
}

#[test]
fn a_clipboard_failure_saves_nothing() {
    let workspace = Workspace::new();
    assert_failure(&workspace.run(&["--copy"]), 5, "CLIPBOARD_FAILED");

    for script in ["/bin/cat > /dev/null; exit 1", "exit 3"] {
        workspace.add_program(CLIPBOARD, script);
        assert_failure(&workspace.run(&["--copy"]), 5, "CLIPBOARD_FAILED");
    }
    assert!(workspace.files().is_empty());
}

#[test]
fn destinations_cannot_be_combined() {
    let mut workspace = Workspace::new();
    workspace.source = PathBuf::from("/nonexistent/transcript.jsonl");
    for arguments in [
        &["--output", "a", "--stdout"][..],
        &["--output", "a", "--copy"],
        &["--stdout", "--copy"],
        &["--force", "--stdout"],
        &["--force", "--copy"],
    ] {
        assert_failure(&workspace.run(arguments), 2, "USAGE");
    }
    assert!(workspace.files().is_empty());
}
