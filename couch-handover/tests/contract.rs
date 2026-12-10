use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest, Sha256};

const EXPORTS: [(&str, &[&str]); 3] = [
    (
        "contract-claude",
        &[
            "--session",
            "k-main",
            "--include-tools",
            "--include-agents",
            "--include-ancestors",
        ],
    ),
    (
        "contract-codex",
        &[
            "--session",
            "y-main",
            "--include-tools",
            "--include-agents",
            "--include-ancestors",
        ],
    ),
    (
        "contract-antigravity",
        &["--session", "w-main", "--include-tools"],
    ),
];

struct Setup {
    directory: tempfile::TempDir,
    time_zone: &'static str,
    locale: &'static str,
}

impl Setup {
    fn new(files: &[PathBuf], time_zone: &'static str, locale: &'static str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let roots = directory.path().join("roots");
        for file in files {
            let target = roots.join(file);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, fs::read(fixtures().join(file)).unwrap()).unwrap();
        }
        fs::create_dir(directory.path().join("programs")).unwrap();
        Self {
            directory,
            time_zone,
            locale,
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.directory.path().join(relative)
    }

    fn run(&self, work: &str, arguments: &[&str]) -> Output {
        let work = self.path(work);
        fs::create_dir_all(&work).unwrap();
        Command::new(env!("CARGO_BIN_EXE_couch-handover"))
            .env_clear()
            .env("PATH", self.path("programs"))
            .env("HOME", self.path("roots/home"))
            .env("CLAUDE_CONFIG_DIR", self.path("roots/claude"))
            .env("CODEX_HOME", self.path("roots/codex"))
            .env("TZ", self.time_zone)
            .env("LANG", self.locale)
            .env("LC_ALL", self.locale)
            .current_dir(work)
            .args(arguments)
            .output()
            .unwrap()
    }
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/contract")
}

fn fixture_files() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = entries(&fixtures())
        .into_iter()
        .filter(|path| path.is_file())
        .map(|path| path.strip_prefix(fixtures()).unwrap().to_owned())
        .collect();
    files.sort();
    files
}

fn entries(directory: &Path) -> Vec<PathBuf> {
    let mut found = vec![directory.to_owned()];
    let mut next = 0;
    while next < found.len() {
        if found[next].is_dir() {
            let children = fs::read_dir(&found[next]).unwrap();
            found.extend(children.map(|entry| entry.unwrap().path()));
        }
        next += 1;
    }
    found
}

fn state(directory: &Path) -> BTreeMap<PathBuf, (u32, i64, i64, Vec<u8>)> {
    let describe = |path: PathBuf| {
        let metadata = fs::symlink_metadata(&path).unwrap();
        let bytes = if metadata.is_file() {
            fs::read(&path).unwrap()
        } else {
            Vec::new()
        };
        let (modified, part) = (metadata.mtime(), metadata.mtime_nsec());
        (path, (metadata.mode(), modified, part, bytes))
    };
    entries(directory).into_iter().map(describe).collect()
}

fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn assert_success(output: &Output) -> &str {
    let message = std::str::from_utf8(&output.stderr).unwrap();
    assert!(output.status.success(), "{message}");
    message
}

#[test]
fn every_environment_gives_the_committed_hash() {
    let files = fixture_files();
    let mut reversed = files.clone();
    reversed.reverse();
    let mut rotated = files.clone();
    rotated.rotate_left(files.len() / 2);
    let setups = [
        Setup::new(&files, "UTC", "C"),
        Setup::new(&reversed, "Asia/Seoul", "ko_KR.UTF-8"),
        Setup::new(&rotated, "America/St_Johns", "tr_TR.UTF-8"),
    ];

    for (name, arguments) in EXPORTS {
        let snapshots = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
        let golden = fs::read(snapshots.join(format!("{name}.toon"))).unwrap();
        let committed = fs::read_to_string(snapshots.join(format!("{name}.toon.sha256"))).unwrap();
        let committed = committed.split_whitespace().next().unwrap();
        assert_eq!(sha256(&golden), committed, "{name}");
        for (index, setup) in setups.iter().enumerate() {
            for work in ["work", "other/작업 폴더"] {
                let output = setup.run(&format!("{work}/{name}"), arguments);
                let message = assert_success(&output);
                let exported = setup.path(&format!("{work}/{name}/handover.toon"));
                let actual = sha256(&fs::read(exported).unwrap());
                assert_eq!(actual, committed, "{name}, setup {index}, {work}");
                assert!(message.ends_with(&format!("sha256: {committed}\n")));
            }
        }
    }

    let lists = setups.iter().map(|setup| {
        let output = setup.run("work", &["list"]);
        assert_success(&output);
        output.stdout
    });
    let lists: Vec<Vec<u8>> = lists.collect();
    assert!(!lists[0].is_empty());
    assert!(lists.iter().all(|list| *list == lists[0]));
}

#[test]
fn an_export_starts_no_agent_and_changes_no_provider_file() {
    let setup = Setup::new(&fixture_files(), "UTC", "C");
    let marker = setup.path("trap");
    for name in ["claude", "codex", "agy"] {
        let trap = setup.path(&format!("programs/{name}"));
        fs::write(
            &trap,
            format!("#!/bin/sh\necho {name} >> '{}'\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&trap, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Command::new(&trap).status().unwrap().success());
    }
    assert_eq!(fs::read_to_string(&marker).unwrap(), "claude\ncodex\nagy\n");
    fs::remove_file(&marker).unwrap();

    let before = state(&setup.path("roots"));
    for (_, arguments) in EXPORTS {
        assert_success(&setup.run("work", &[arguments, &["--stdout"]].concat()));
    }
    assert_success(&setup.run("work", &["list"]));
    assert_success(&setup.run("work", &["--provider", "codex", "--latest"]));
    let missing = setup.run("work", &["--session", "no-such-session"]);
    assert_eq!(missing.status.code(), Some(3));

    assert!(!marker.exists());
    assert!(
        before == state(&setup.path("roots")),
        "the provider roots changed"
    );
}
