use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::model::{Error, Warning};
use crate::partition;

pub const DEFAULT_STEM: &str = "./handover";
const TEMPORARY_PREFIX: &str = ".couch-handover-";

#[cfg(target_os = "macos")]
const CLIPBOARD_PROGRAMS: &[(&str, &[&str])] = &[("pbcopy", &[])];
#[cfg(not(target_os = "macos"))]
const CLIPBOARD_PROGRAMS: &[(&str, &[&str])] =
    &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    device: u64,
    inode: u64,
}

impl FileIdentity {
    pub fn of_source(path: &Path) -> Result<Self, Error> {
        let metadata = fs::metadata(path)
            .map_err(|_| Error::source("SOURCE_CHANGED", "the source changed while it was read"))?;
        Ok(Self::of(&metadata))
    }

    fn of(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

pub fn write_output(
    bytes: &[u8],
    target: &Path,
    force: bool,
    sources: &[FileIdentity],
) -> Result<String, Error> {
    let checked = check_target(target, sources)?;
    let exists = checked.is_some();
    if exists && holds(target, bytes)? {
        return Ok(sha256(bytes));
    }
    if exists && !force {
        return Err(already_exists());
    }
    replace_target(bytes, target, force, sources, checked)?;
    Ok(sha256(bytes))
}

fn check_target(target: &Path, sources: &[FileIdentity]) -> Result<Option<FileIdentity>, Error> {
    let metadata = match fs::symlink_metadata(target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(write_failed()),
    };
    if !metadata.is_file() {
        return Err(Error::output(
            "OUTPUT_NOT_REGULAR",
            "the output path is a symlink or not a regular file",
        ));
    }
    let identity = FileIdentity::of(&metadata);
    if sources.contains(&identity) {
        return Err(Error::output(
            "OUTPUT_IS_SOURCE",
            "the output path is one of the source files",
        ));
    }
    Ok(Some(identity))
}

fn holds(target: &Path, bytes: &[u8]) -> Result<bool, Error> {
    let file = File::open(target).map_err(|_| write_failed())?;
    let limit = bytes.len() as u64 + 1;
    let mut current = Vec::new();
    file.take(limit)
        .read_to_end(&mut current)
        .map_err(|_| write_failed())?;
    Ok(current == bytes)
}

fn replace_target(
    bytes: &[u8],
    target: &Path,
    force: bool,
    sources: &[FileIdentity],
    checked: Option<FileIdentity>,
) -> Result<(), Error> {
    let mut temporary = tempfile::Builder::new()
        .prefix(TEMPORARY_PREFIX)
        .permissions(Permissions::from_mode(0o600))
        .tempfile_in(parent_of(target))
        .map_err(|_| write_failed())?;
    temporary
        .write_all(bytes)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|_| write_failed())?;

    let replaces = if force {
        let current = check_target(target, sources)?;
        if current != checked {
            return Err(already_exists());
        }
        current.is_some()
    } else {
        false
    };
    let moved = if replaces {
        temporary.persist(target)
    } else {
        temporary.persist_noclobber(target)
    };
    match moved {
        Ok(_) => Ok(()),
        Err(failure) if failure.error.kind() == ErrorKind::AlreadyExists => Err(already_exists()),
        Err(_) => Err(write_failed()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
struct ExistingDirectory {
    identity: FileIdentity,
    hashes: BTreeMap<String, String>,
    has_other_files: bool,
}

pub fn write_directory(
    files: &[OutputFile],
    target: &Path,
    force: bool,
    sources: &[FileIdentity],
) -> Result<(), Error> {
    let without_final_slash: PathBuf = target.components().collect();
    let target = without_final_slash.as_path();
    let existing = check_directory(target, sources)?;
    if let Some(existing) = &existing {
        if holds_all(existing, files) {
            return Ok(());
        }
        if existing.has_other_files {
            return Err(Error::output(
                "OUTPUT_HAS_OTHER_FILES",
                "the output directory holds files that are not parts; --force does not replace it",
            ));
        }
        if !existing.hashes.is_empty() {
            check_export(target, existing)?;
            if !force {
                return Err(already_exists());
            }
        }
    }

    let new = temporary_directory(target)?;
    for file in files {
        write_new_file(&new.path().join(&file.name), &file.bytes)?;
    }
    match existing.filter(|existing| !existing.hashes.is_empty()) {
        Some(existing) => replace_directory(new, target, sources, &existing),
        None => move_directory(new, target),
    }
}

fn move_directory(mut new: TempDir, target: &Path) -> Result<(), Error> {
    fs::rename(new.path(), target).map_err(|error| rename_failed(&error))?;
    new.disable_cleanup(true);
    Ok(())
}

fn replace_directory(
    new: TempDir,
    target: &Path,
    sources: &[FileIdentity],
    checked: &ExistingDirectory,
) -> Result<(), Error> {
    let mut retired = temporary_directory(target)?;
    let old = retired.path().join("old");
    fs::rename(target, &old).map_err(|_| write_failed())?;
    let replaced = match check_directory(&old, sources) {
        Ok(Some(current)) if current == *checked => move_directory(new, target),
        Ok(_) => Err(already_exists()),
        Err(error) => Err(error),
    };
    if replaced.is_err() && fs::rename(&old, target).is_err() {
        retired.disable_cleanup(true);
    }
    replaced
}

fn check_directory(
    target: &Path,
    sources: &[FileIdentity],
) -> Result<Option<ExistingDirectory>, Error> {
    let metadata = match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.is_dir() => metadata,
        Ok(_) => {
            return Err(Error::output(
                "OUTPUT_NOT_REGULAR",
                "the output path is a symlink or not a directory",
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(write_failed()),
    };
    let mut existing = ExistingDirectory {
        identity: FileIdentity::of(&metadata),
        hashes: BTreeMap::new(),
        has_other_files: false,
    };
    for entry in fs::read_dir(target).map_err(|_| write_failed())? {
        let entry = entry.map_err(|_| write_failed())?;
        match entry.file_name().into_string() {
            Ok(name) if partition::is_output_name(&name) => {
                check_target(&entry.path(), sources)?;
                let bytes = fs::read(entry.path()).map_err(|_| write_failed())?;
                existing.hashes.insert(name, sha256(&bytes));
            }
            _ => existing.has_other_files = true,
        }
    }
    Ok(Some(existing))
}

fn holds_all(existing: &ExistingDirectory, files: &[OutputFile]) -> bool {
    existing.hashes.len() == files.len()
        && files
            .iter()
            .all(|file| existing.hashes.get(&file.name) == Some(&sha256(&file.bytes)))
}

fn check_export(directory: &Path, existing: &ExistingDirectory) -> Result<(), Error> {
    let mut files = Vec::new();
    for (name, hash) in &existing.hashes {
        let bytes = fs::read(directory.join(name)).map_err(|_| write_failed())?;
        if sha256(&bytes) != *hash {
            return Err(already_exists());
        }
        files.push(OutputFile {
            name: name.clone(),
            bytes,
        });
    }
    partition::check_unchanged(&files).map_err(|_| not_verified())
}

pub fn access_warning(paths: &[PathBuf]) -> Option<Warning> {
    let is_open = |path: &&PathBuf| {
        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.mode() & 0o077 != 0)
    };
    let count = paths.iter().filter(is_open).count() as u64;
    (count > 0).then_some(Warning {
        code: "OUTPUT_NOT_PRIVATE",
        file: None,
        line: None,
        block: None,
        subject: None,
        count,
        text: "the permissions of the output give access to other users",
    })
}

fn temporary_directory(target: &Path) -> Result<TempDir, Error> {
    tempfile::Builder::new()
        .prefix(TEMPORARY_PREFIX)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent_of(target))
        .map_err(|_| write_failed())
}

fn write_new_file(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()))
        .map_err(|_| write_failed())
}

fn parent_of(target: &Path) -> &Path {
    match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn rename_failed(error: &io::Error) -> Error {
    match error.kind() {
        ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty | ErrorKind::NotADirectory => {
            already_exists()
        }
        _ => write_failed(),
    }
}

pub fn write_stdout(bytes: &[u8]) -> Result<(), Error> {
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(bytes)
        .and_then(|()| stdout.flush())
        .map_err(|_| Error::output("OUTPUT_FAILED", "stdout could not be written"))
}

pub fn copy_to_clipboard(bytes: &[u8]) -> Result<(), Error> {
    let mut child = start_clipboard_program()?;
    let written = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(bytes).is_ok());
    let finished = child.wait().is_ok_and(|status| status.success());
    if written && finished {
        Ok(())
    } else {
        Err(clipboard_failed("the clipboard program failed"))
    }
}

fn start_clipboard_program() -> Result<Child, Error> {
    for (program, arguments) in CLIPBOARD_PROGRAMS {
        let started = Command::new(program)
            .args(*arguments)
            .env("LC_ALL", "en_US.UTF-8")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match started {
            Ok(child) => return Ok(child),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(clipboard_failed("the clipboard program did not start")),
        }
    }
    Err(clipboard_failed("no clipboard program was found"))
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn already_exists() -> Error {
    Error::output(
        "OUTPUT_EXISTS",
        "the output exists and differs; --force replaces it",
    )
}

fn not_verified() -> Error {
    Error::output(
        "OUTPUT_NOT_VERIFIED",
        "the output directory is not an unchanged export; --force does not replace it",
    )
}

fn write_failed() -> Error {
    Error::output("OUTPUT_FAILED", "the output could not be written")
}

fn clipboard_failed(message: &str) -> Error {
    Error::output("CLIPBOARD_FAILED", message)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::tokens::Tokenizer;

    fn names(directory: &Path) -> Vec<String> {
        fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn a_target_created_after_the_check_is_not_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("out.toon");
        assert!(check_target(&target, &[]).unwrap().is_none());
        fs::write(&target, "other").unwrap();

        let error = replace_target(b"document", &target, false, &[], None).unwrap_err();
        assert_eq!(error.code, "OUTPUT_EXISTS");
        assert_eq!(fs::read(&target).unwrap(), b"other");
        assert_eq!(names(directory.path()), ["out.toon"]);
    }

    #[test]
    fn a_target_that_becomes_a_symlink_or_the_source_is_not_replaced_with_force() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        fs::write(&source, "source").unwrap();
        let sources = [FileIdentity::of_source(&source).unwrap()];
        let target = directory.path().join("out.toon");

        symlink(&source, &target).unwrap();
        let error = replace_target(b"document", &target, true, &sources, None).unwrap_err();
        assert_eq!(error.code, "OUTPUT_NOT_REGULAR");

        fs::remove_file(&target).unwrap();
        fs::hard_link(&source, &target).unwrap();
        let error = replace_target(b"document", &target, true, &sources, None).unwrap_err();
        assert_eq!(error.code, "OUTPUT_IS_SOURCE");
        assert_eq!(fs::read(&source).unwrap(), b"source");
        assert_eq!(names(directory.path()).len(), 2);
    }

    fn export(text: &str) -> Vec<OutputFile> {
        let document = serde_json::json!({"events": [{"seq": 1, "content": text}]});
        let boundaries = [partition::Boundary::Turn];
        let parts = partition::split(document, &boundaries, 1000, Tokenizer::O200kBase);
        parts.unwrap().files
    }

    #[test]
    fn a_directory_swapped_or_edited_after_the_check_is_not_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("handover");
        let other = directory.path().join("other");
        let files = export("old");
        write_directory(&files, &target, false, &[]).unwrap();
        write_directory(&files, &other, false, &[]).unwrap();
        let checked = check_directory(&target, &[]).unwrap().unwrap();

        for file in &files {
            let path = target.join(&file.name);
            fs::write(&path, "edited").unwrap();
            let new = temporary_directory(&target).unwrap();
            let error = replace_directory(new, &target, &[], &checked).unwrap_err();
            assert_eq!(error.code, "OUTPUT_EXISTS");
            let error = check_export(&target, &checked).unwrap_err();
            assert_eq!(error.code, "OUTPUT_EXISTS");
            assert_eq!(fs::read(&path).unwrap(), b"edited");
            fs::write(&path, &file.bytes).unwrap();
        }

        fs::rename(&target, directory.path().join("moved")).unwrap();
        fs::rename(&other, &target).unwrap();
        let new = temporary_directory(&target).unwrap();
        let error = replace_directory(new, &target, &[], &checked).unwrap_err();
        assert_eq!(error.code, "OUTPUT_EXISTS");
        let kept = fs::read(target.join(&files[0].name)).unwrap();
        assert_eq!(kept, files[0].bytes);

        let mut left = names(directory.path());
        left.sort();
        assert_eq!(left, ["handover", "moved"]);
    }
}
