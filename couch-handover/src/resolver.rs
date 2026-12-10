use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use ruzstd::decoding::StreamingDecoder;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::adapters::antigravity::{self, Location, StorageRoot};
use crate::adapters::{claude, codex, is_identifier};
use crate::cli::{ListOptions, Options, Provider};
use crate::model::{Error, SessionHead, Warning};
use crate::output::FileIdentity;
use crate::snapshot::{self, Snapshot};

const CHUNK: usize = 64 * 1024;

const POINTERS: [(Provider, &str); 3] = [
    (Provider::Claude, "CLAUDE_CODE_SESSION_ID"),
    (Provider::Codex, "CODEX_THREAD_ID"),
    (Provider::Antigravity, "ANTIGRAVITY_CONVERSATION_ID"),
];

type Record = Map<String, Value>;

#[derive(Debug)]
pub struct Resolved {
    pub provider: Provider,
    pub files: Vec<PathBuf>,
    pub snapshots: Vec<Snapshot>,
    pub sources: Vec<FileIdentity>,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Serialize)]
pub struct ListedSession {
    pub provider: &'static str,
    pub host: Option<&'static str>,
    pub session_id: String,
    pub last_record_time: Option<String>,
    pub cwd: Option<String>,
    pub from_cache: bool,
}

#[derive(Debug)]
struct Found {
    provider: Provider,
    root: Option<StorageRoot>,
    head: SessionHead,
    files: Vec<PathBuf>,
    is_readable: bool,
}

impl Found {
    fn host(&self) -> Option<&'static str> {
        self.root.and_then(StorageRoot::source_host)
    }

    fn last_time(&self) -> Option<String> {
        let times = self.files.iter().map(|file| last_time(self.provider, file));
        let times = times.collect::<Option<Vec<_>>>()?;
        times.into_iter().max_by_key(|time| instant(time))
    }
}

struct Scope {
    providers: Vec<Provider>,
    roots: Vec<StorageRoot>,
    cwd: Option<PathBuf>,
    warnings: Vec<Warning>,
}

impl Scope {
    fn of(
        provider: Option<Provider>,
        host: Option<StorageRoot>,
        cwd: Option<&Path>,
    ) -> Result<Self, Error> {
        let mut scope = Self {
            providers: provider.map_or_else(|| Provider::ALL.to_vec(), |provider| vec![provider]),
            roots: host.map_or_else(|| StorageRoot::ALL.to_vec(), |root| vec![root]),
            cwd: cwd.map(normalized),
            warnings: Vec::new(),
        };
        if cwd.is_none() {
            return Ok(scope);
        }
        if provider == Some(Provider::Antigravity) {
            return Err(Error::selection(
                "CWD_UNSUPPORTED",
                "Antigravity transcripts record no working directory, so --cwd cannot select one",
            ));
        }
        scope
            .providers
            .retain(|provider| *provider != Provider::Antigravity);
        if provider.is_none()
            && scope
                .roots
                .iter()
                .any(|root| root_directory(*root).is_some())
        {
            scope.warnings.push(Warning {
                code: "CWD_UNSUPPORTED",
                file: None,
                line: None,
                block: None,
                subject: None,
                count: 1,
                text: "Antigravity sessions record no working directory and were not searched",
            });
        }
        Ok(scope)
    }

    fn find(&self) -> Vec<Found> {
        let mut found = Vec::new();
        for provider in &self.providers {
            match provider {
                Provider::Claude => found.extend(claude_sessions()),
                Provider::Codex => found.extend(codex_sessions()),
                Provider::Antigravity => found.extend(self.antigravity_sessions()),
            }
        }
        found.retain(|session| !session.is_readable || self.matches_cwd(&session.head));
        found
    }

    fn matches_cwd(&self, head: &SessionHead) -> bool {
        self.cwd.as_ref().is_none_or(|cwd| {
            let recorded = head.cwd.as_ref();
            recorded.is_some_and(|recorded| normalized(Path::new(recorded)) == *cwd)
        })
    }

    fn antigravity_sessions(&self) -> Vec<Found> {
        let mut found = Vec::new();
        for root in &self.roots {
            let Some(directory) = root_directory(*root) else {
                continue;
            };
            for conversation in children(&directory.join("brain")) {
                let mut transcripts = antigravity::transcripts_of(&conversation).into_iter();
                let Some(file) = transcripts.next() else {
                    continue;
                };
                let Some(session_id) = Location::of(&file).conversation_id else {
                    continue;
                };
                found.push(Found {
                    provider: Provider::Antigravity,
                    root: Some(*root),
                    head: SessionHead {
                        session_id,
                        ..SessionHead::default()
                    },
                    files: vec![file],
                    is_readable: true,
                });
            }
        }
        found
    }

    fn unsupported_conversations(&self) -> Vec<String> {
        if !self.providers.contains(&Provider::Antigravity) {
            return Vec::new();
        }
        let directories = self.roots.iter().filter_map(|root| root_directory(*root));
        directories
            .flat_map(|directory| antigravity::stored_conversations(&directory))
            .collect()
    }

    fn ordered(&mut self) -> Vec<(Found, String)> {
        let mut unsupported: HashSet<String> =
            self.unsupported_conversations().into_iter().collect();
        let mut skipped: BTreeMap<&'static str, u64> = BTreeMap::new();
        let mut sessions = Vec::new();
        for session in self.find() {
            unsupported.remove(&session.head.session_id);
            if session.head.is_child {
                continue;
            }
            match session.last_time().filter(|_| session.is_readable) {
                Some(time) => sessions.push((session, time)),
                None => *skipped.entry(session.provider.name()).or_default() += 1,
            }
        }
        self.warnings
            .extend(skipped.into_iter().map(|(provider, count)| Warning {
                code: "SESSION_SKIPPED",
                file: None,
                line: None,
                block: None,
                subject: Some(provider.to_owned()),
                count,
                text: "sessions without a readable id or record time were left out",
            }));
        if !unsupported.is_empty() {
            self.warnings.push(Warning {
                code: "UNSUPPORTED_STORAGE",
                file: None,
                line: None,
                block: None,
                subject: Some(Provider::Antigravity.name().to_owned()),
                count: unsupported.len() as u64,
                text: "conversations exist only in an unsupported store",
            });
        }
        sessions.sort_by_cached_key(|(session, time)| {
            (
                Reverse(instant(time)),
                session.provider.name(),
                session.host(),
                session.head.session_id.clone(),
                session.files.clone(),
            )
        });
        sessions
    }
}

#[derive(Debug)]
pub struct LinkedSessions {
    provider: Provider,
    allow_partial: bool,
    found: Option<Vec<Found>>,
    agent_directories: Vec<AgentDirectory>,
    started_by: BTreeMap<String, Vec<String>>,
}

#[derive(Debug)]
struct AgentDirectory {
    session: PathBuf,
    agents: PathBuf,
}

impl LinkedSessions {
    pub fn new(provider: Provider, allow_partial: bool) -> Self {
        Self {
            provider,
            allow_partial,
            found: None,
            agent_directories: Vec::new(),
            started_by: BTreeMap::new(),
        }
    }

    pub fn find(&mut self, id: &str) -> Result<Option<Resolved>, Error> {
        if !is_identifier(id) {
            return Err(escape());
        }
        let found = match self.found.take() {
            Some(found) => found,
            None => Scope::of(Some(self.provider), None, None)?.find(),
        };
        let is_linked = |session: &Found| {
            let is_agent_file = self.provider == Provider::Claude && session.head.is_child;
            session.head.session_id == id && !is_agent_file
        };
        let (mut matches, others): (Vec<_>, Vec<_>) = found.into_iter().partition(is_linked);
        self.found = Some(others);
        if matches.len() > 1 {
            return Err(ambiguous(&matches));
        }
        let Some(mut session) = matches.pop() else {
            return Ok(None);
        };

        let roots = match self.provider {
            Provider::Codex => codex_roots(),
            _ => claude_root().into_iter().collect(),
        };
        let roots: Vec<PathBuf> = roots
            .iter()
            .filter_map(|r| fs::canonicalize(r).ok())
            .collect();
        for file in &mut session.files {
            *file = fs::canonicalize(&file).map_err(|_| not_found())?;
            if !roots.iter().any(|root| file.starts_with(root)) {
                return Err(escape());
            }
        }
        read(session, self.allow_partial).map(Some)
    }

    pub fn add_agents_of(&mut self, transcript: &Path, session_id: &str) -> Result<(), Error> {
        let transcript = fs::canonicalize(transcript).map_err(|_| not_found())?;
        let mut parents = transcript.ancestors().skip(1).map(Path::to_owned);
        let (Some(directory), outer) = (parents.next(), parents.next()) else {
            return Ok(());
        };
        let session = outer
            .filter(|_| directory.ends_with("subagents"))
            .unwrap_or_else(|| directory.join(session_id));
        let agents = session.join("subagents");
        for path in children(&agents) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let agent_id = name
                .strip_prefix("agent-")
                .and_then(|name| name.strip_suffix(".meta.json"));
            let Some(agent_id) = agent_id.filter(|id| is_identifier(id)) else {
                continue;
            };
            let file = contained(&path, &session)?;
            let bytes = file
                .and_then(|file| fs::read(file).ok())
                .unwrap_or_default();
            let metadata: Record = serde_json::from_slice(&bytes).unwrap_or_default();
            if let Some(call_id) = claude::start_call(&metadata) {
                let agents = self.started_by.entry(call_id.to_owned()).or_default();
                agents.push(agent_id.to_owned());
            }
        }
        self.agent_directories
            .push(AgentDirectory { session, agents });
        Ok(())
    }

    pub fn agents_started_by(&self, call_id: &str, recorded: Option<&String>) -> Vec<String> {
        let mut agents = self.started_by.get(call_id).cloned().unwrap_or_default();
        agents.dedup();
        let has_start_call = |agent: &&String| {
            let mut started = self.started_by.values();
            started.any(|agents| agents.contains(agent))
        };
        agents.extend(recorded.filter(|agent| !has_start_call(agent)).cloned());
        agents
    }

    pub fn find_agent(&self, id: &str) -> Result<Option<Resolved>, Error> {
        if !is_identifier(id) {
            return Err(escape());
        }
        for directory in self.agent_directories.iter().rev() {
            let path = directory.agents.join(format!("agent-{id}.jsonl"));
            let Some(file) = contained(&path, &directory.session)? else {
                continue;
            };
            return Ok(Some(Resolved {
                provider: self.provider,
                snapshots: vec![snapshot::read_source(&file, self.allow_partial)?],
                sources: vec![FileIdentity::of_source(&file)?],
                files: vec![file],
                warnings: Vec::new(),
            }));
        }
        Ok(None)
    }
}

fn contained(path: &Path, directory: &Path) -> Result<Option<PathBuf>, Error> {
    match fs::canonicalize(path) {
        Err(_) => Ok(None),
        Ok(file) if file.starts_with(directory) => Ok(Some(file)),
        Ok(_) => Err(escape()),
    }
}

pub fn resolve(options: &Options) -> Result<Resolved, Error> {
    let provider = options.provider();
    if let Some(input) = &options.input {
        return read_input(input, provider, options.allow_partial);
    }
    let mut scope = Scope::of(provider, options.host, options.cwd.as_deref())?;
    let session = if let Some(id) = &options.session {
        find_one(&scope, id)?
    } else if options.latest {
        find_latest(&mut scope)?
    } else {
        return resolve_current(options, &scope);
    };
    let mut resolved = read(session, options.allow_partial)?;
    resolved.warnings = scope.warnings;
    Ok(resolved)
}

pub fn list_sessions(options: &ListOptions) -> Result<(Vec<ListedSession>, Vec<Warning>), Error> {
    let provider = options.provider();
    if options.host == Some(StorageRoot::Cli)
        && let Some(cwd) = &options.cwd
    {
        return Ok((cached_sessions(&normalized(cwd)), Vec::new()));
    }
    let mut scope = Scope::of(provider, options.host, options.cwd.as_deref())?;
    let sessions = scope.ordered();
    let listed = sessions.into_iter().map(|(session, time)| ListedSession {
        provider: session.provider.name(),
        host: session.host(),
        session_id: session.head.session_id,
        last_record_time: Some(time),
        cwd: session.head.cwd.map(|cwd| below_home(&cwd)),
        from_cache: false,
    });
    Ok((listed.collect(), scope.warnings))
}

fn cached_sessions(cwd: &Path) -> Vec<ListedSession> {
    let directory = root_directory(StorageRoot::Cli);
    let cached = directory.map(|directory| antigravity::cached_conversations(&directory));
    let matching = cached
        .into_iter()
        .flatten()
        .filter(|(workspace, _)| normalized(Path::new(workspace)) == *cwd);
    matching
        .map(|(workspace, session_id)| ListedSession {
            provider: Provider::Antigravity.name(),
            host: StorageRoot::Cli.source_host(),
            session_id,
            last_record_time: None,
            cwd: Some(below_home(&workspace)),
            from_cache: true,
        })
        .collect()
}

fn read_input(
    input: &Path,
    provider: Option<Provider>,
    allow_partial: bool,
) -> Result<Resolved, Error> {
    let snapshot = snapshot::read_source(input, allow_partial)?;
    let sources = vec![FileIdentity::of_source(input)?];
    let has_record = |provider: &Provider| {
        let is_record = match provider {
            Provider::Claude => claude::is_record,
            Provider::Codex => codex::is_record,
            Provider::Antigravity => antigravity::is_record,
        };
        snapshot.rows.iter().any(|row| is_record(&row.value))
    };
    let detected: Vec<Provider> = Provider::ALL.into_iter().filter(has_record).collect();
    let provider = match (provider, &detected[..]) {
        (Some(provider), [only]) if provider != *only => {
            return Err(Error::selection(
                "PROVIDER_MISMATCH",
                format!(
                    "the records are from {}, not from {}",
                    only.name(),
                    provider.name()
                ),
            ));
        }
        (_, [only]) => *only,
        (_, _) => {
            return Err(Error::selection(
                "PROVIDER_UNDETERMINED",
                "the records do not show exactly one provider",
            ));
        }
    };
    Ok(Resolved {
        provider,
        files: vec![input.to_owned()],
        snapshots: vec![snapshot],
        sources,
        warnings: Vec::new(),
    })
}

fn find_one(scope: &Scope, id: &str) -> Result<Found, Error> {
    let found = scope.find().into_iter();
    let mut matches: Vec<Found> = found
        .filter(|session| session.head.session_id == id)
        .collect();
    if matches.len() > 1 {
        return Err(ambiguous(&matches));
    }
    if let Some(session) = matches.pop() {
        return Ok(session);
    }
    if scope
        .unsupported_conversations()
        .iter()
        .any(|stored| stored == id)
    {
        return Err(Error::source(
            "UNSUPPORTED_STORAGE",
            "the conversation exists only in an Antigravity store that is not supported",
        ));
    }
    Err(not_found())
}

fn find_latest(scope: &mut Scope) -> Result<Found, Error> {
    let mut sessions = scope.ordered().into_iter().map(|(session, _)| session);
    let latest = sessions.next().ok_or_else(not_found)?;
    let same = sessions.filter(|session| {
        session.root == latest.root && session.head.session_id == latest.head.session_id
    });
    let mut candidates: Vec<Found> = same.collect();
    if candidates.is_empty() {
        return Ok(latest);
    }
    candidates.insert(0, latest);
    Err(ambiguous(&candidates))
}

fn read(session: Found, allow_partial: bool) -> Result<Resolved, Error> {
    let mut snapshots = Vec::with_capacity(session.files.len());
    let mut sources = Vec::with_capacity(session.files.len());
    for file in &session.files {
        snapshots.push(snapshot::read_source(file, allow_partial)?);
        sources.push(FileIdentity::of_source(file)?);
    }
    if !session.is_readable {
        return Err(not_found());
    }
    Ok(Resolved {
        provider: session.provider,
        files: session.files,
        snapshots,
        sources,
        warnings: Vec::new(),
    })
}

fn resolve_current(options: &Options, scope: &Scope) -> Result<Resolved, Error> {
    if options.hook_stdin {
        let input = io::read_to_string(io::stdin()).map_err(|_| invalid_hook())?;
        let hook = Hook::parse(&input).ok_or_else(invalid_hook)?;
        return hook.resolve(scope, options.allow_partial);
    }

    let recorded = POINTERS.iter().filter_map(|(provider, name)| {
        let id = env::var(name).ok().filter(|id| !id.is_empty())?;
        scope
            .providers
            .contains(provider)
            .then_some((*provider, id))
    });
    let pointers: Vec<(Provider, String)> = recorded.collect();
    let [(provider, id)] = &pointers[..] else {
        return Err(if pointers.is_empty() {
            Error::selection(
                "NO_CURRENT_SESSION",
                "no current session is recorded; use --session, --input or --latest",
            )
        } else {
            Error::selection(
                "AMBIGUOUS_POINTER",
                "several current sessions are recorded; name one with --provider",
            )
        });
    };
    if *provider == Provider::Antigravity {
        return Err(Error::selection(
            "POINTER_UNVERIFIED",
            "an Antigravity id alone does not prove the current session; use --session, --input or --hook-stdin",
        ));
    }

    let scope = Scope::of(Some(*provider), None, None)?;
    let session = find_one(&scope, id).map_err(|error| match error.code {
        "SESSION_NOT_FOUND" => mismatch("no transcript holds the session id"),
        _ => error,
    })?;
    let resolved = read(session, options.allow_partial)?;
    let current = env::current_dir().map_err(|_| mismatch("the working directory is not known"))?;
    let current = normalized(&current);
    if !resolved.recorded_cwds().any(|cwd| current.starts_with(cwd)) {
        return Err(mismatch(
            "the session did not record this working directory",
        ));
    }
    Ok(resolved)
}

impl Resolved {
    fn recorded_cwds(&self) -> impl Iterator<Item = PathBuf> {
        let recorded_cwd = match self.provider {
            Provider::Codex => codex::recorded_cwd,
            _ => claude::recorded_cwd,
        };
        let rows = self.snapshots.iter().flat_map(|snapshot| &snapshot.rows);
        let cwds: HashSet<&str> = rows.filter_map(|row| recorded_cwd(&row.value)).collect();
        cwds.into_iter().map(|cwd| normalized(Path::new(cwd)))
    }
}

struct Hook {
    session_id: String,
    transcript: PathBuf,
    cwd: PathBuf,
    workspaces: Option<Vec<PathBuf>>,
}

impl Hook {
    fn parse(input: &str) -> Option<Self> {
        let hook: Record = serde_json::from_str(input).ok()?;
        let text = |key: &str| hook.get(key).and_then(Value::as_str);
        let cwd = PathBuf::from(text("cwd")?);
        if let Some(session_id) = text("session_id") {
            return Some(Self {
                session_id: session_id.to_owned(),
                transcript: PathBuf::from(text("transcript_path")?),
                cwd,
                workspaces: None,
            });
        }
        let workspaces = hook.get("workspacePaths")?.as_array()?.iter();
        let workspaces = workspaces.map(|path| path.as_str().map(PathBuf::from));
        Some(Self {
            session_id: text("conversationId")?.to_owned(),
            transcript: PathBuf::from(text("transcriptPath")?),
            cwd,
            workspaces: Some(workspaces.collect::<Option<_>>()?),
        })
    }

    fn resolve(&self, scope: &Scope, allow_partial: bool) -> Result<Resolved, Error> {
        let outside = || mismatch("the hook names no transcript in a provider directory");
        let transcript = fs::canonicalize(&self.transcript).map_err(|_| outside())?;
        let provider = self.provider(&transcript).ok_or_else(outside)?;
        if !scope.providers.contains(&provider) {
            return Err(mismatch("the hook names a transcript of another provider"));
        }

        let transcript = match provider {
            Provider::Antigravity => preferred_transcript(&transcript).ok_or_else(outside)?,
            _ => transcript,
        };
        let scope = Scope::of(Some(provider), None, None)?;
        let is_named = |session: &Found| {
            session.head.session_id == self.session_id
                && session
                    .files
                    .iter()
                    .any(|file| fs::canonicalize(file).is_ok_and(|file| file == transcript))
        };
        let session = scope.find().into_iter().find(is_named);
        let session = session
            .ok_or_else(|| mismatch("the transcript that the hook names holds another session"))?;

        let cwd = normalized(&self.cwd);
        let foreign_cwd = || mismatch("the working directory of the hook is not in the session");
        if let Some(workspaces) = &self.workspaces {
            let mut workspaces = workspaces.iter();
            if !workspaces.any(|workspace| cwd.starts_with(normalized(workspace))) {
                return Err(foreign_cwd());
            }
            return read(session, allow_partial);
        }
        let resolved = read(session, allow_partial)?;
        if !resolved.recorded_cwds().any(|recorded| recorded == cwd) {
            return Err(foreign_cwd());
        }
        Ok(resolved)
    }

    fn provider(&self, transcript: &Path) -> Option<Provider> {
        if self.workspaces.is_some() {
            let location = Location::of(transcript);
            return location.root.map(|_| Provider::Antigravity);
        }
        let is_below = |directory: &PathBuf| {
            let directory = fs::canonicalize(directory);
            directory.is_ok_and(|directory| transcript.starts_with(directory))
        };
        if claude_root().iter().any(is_below) {
            return Some(Provider::Claude);
        }
        codex_roots()
            .iter()
            .any(is_below)
            .then_some(Provider::Codex)
    }
}

fn preferred_transcript(transcript: &Path) -> Option<PathBuf> {
    let transcripts = antigravity::transcripts_of(transcript.ancestors().nth(3)?);
    let is_named = transcripts.iter().any(|file| file == transcript);
    transcripts.into_iter().next().filter(|_| is_named)
}

fn claude_root() -> Option<PathBuf> {
    let configured = env::var_os("CLAUDE_CONFIG_DIR").filter(|path| !path.is_empty());
    let directory = configured
        .map(PathBuf::from)
        .or_else(|| Some(env::home_dir()?.join(".claude")))?;
    Some(directory.join("projects"))
}

fn codex_roots() -> Vec<PathBuf> {
    let configured = env::var_os("CODEX_HOME").filter(|path| !path.is_empty());
    let directory = configured
        .map(PathBuf::from)
        .or_else(|| Some(env::home_dir()?.join(".codex")));
    let directories = directory.into_iter();
    directories
        .flat_map(|directory| ["sessions", "archived_sessions"].map(|name| directory.join(name)))
        .collect()
}

fn root_directory(root: StorageRoot) -> Option<PathBuf> {
    let directory = env::home_dir()?.join(root.directory());
    directory.is_dir().then_some(directory)
}

fn claude_sessions() -> Vec<Found> {
    let mut found = Vec::new();
    for project in claude_root().iter().flat_map(|root| children(root)) {
        for path in children(&project) {
            if is_transcript(&path, &[".jsonl"]) {
                found.push(session_in(Provider::Claude, path));
                continue;
            }
            for path in children(&path.join("subagents")) {
                if is_transcript(&path, &[".jsonl"]) {
                    let mut session = session_in(Provider::Claude, path);
                    session.head.is_child = true;
                    found.push(session);
                }
            }
        }
    }
    found
}

fn codex_sessions() -> Vec<Found> {
    let mut directories = codex_roots();
    let mut by_id: BTreeMap<String, Vec<Found>> = BTreeMap::new();
    while let Some(directory) = directories.pop() {
        for path in children(&directory) {
            if is_transcript(&path, &[".jsonl", ".jsonl.zst"]) {
                let session = session_in(Provider::Codex, path);
                let same = by_id.entry(session.head.session_id.clone());
                same.or_default().push(session);
            } else if path.is_dir() && !path.is_symlink() {
                directories.push(path);
            }
        }
    }

    let mut found = Vec::new();
    for mut sessions in by_id.into_values() {
        sessions.sort_by_cached_key(|session| (session.head.is_rewind, session.files.clone()));
        let is_linked = sessions
            .iter()
            .skip(1)
            .all(|session| session.head.is_rewind);
        if !is_linked || sessions.iter().any(|session| !session.is_readable) {
            found.extend(sessions);
            continue;
        }
        let mut segments = sessions.into_iter();
        if let Some(mut first) = segments.next() {
            first
                .files
                .extend(segments.flat_map(|segment| segment.files));
            found.push(first);
        }
    }
    found
}

fn session_in(provider: Provider, path: PathBuf) -> Found {
    let head = head(provider, &path);
    let is_readable = head.is_some();
    let named = || SessionHead {
        session_id: named_id(&path),
        ..SessionHead::default()
    };
    Found {
        provider,
        root: None,
        head: head.unwrap_or_else(named),
        files: vec![path],
        is_readable,
    }
}

fn named_id(path: &Path) -> String {
    static STEM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:agent-|rollout-[0-9-]{10}T[0-9-]{8}-)?(.*?)\.jsonl(?:\.zst)?$")
            .expect("the file name pattern compiles")
    });
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let id = STEM.captures(&name).and_then(|captures| captures.get(1));
    id.map_or_else(String::new, |id| id.as_str().to_owned())
}

fn children(directory: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(directory).into_iter().flatten().flatten();
    let mut paths: Vec<PathBuf> = entries.map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

fn is_transcript(path: &Path, endings: &[&str]) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    endings.iter().any(|ending| name.ends_with(ending)) && path.is_file()
}

fn head(provider: Provider, path: &Path) -> Option<SessionHead> {
    let mut size = CHUNK;
    loop {
        let (bytes, is_whole) = read_start(path, size).ok()?;
        let mut records = Vec::new();
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            match serde_json::from_slice::<Record>(line) {
                Ok(record) if is_whole || line.ends_with(b"\n") => records.push(record),
                Err(_) if line.ends_with(b"\n") => return None,
                _ => {}
            }
        }
        let head = match provider {
            Provider::Codex => codex::head(&records),
            _ => claude::head(&records, is_whole),
        };
        if head.is_some() || is_whole {
            return head;
        }
        size *= 4;
    }
}

fn last_time(provider: Provider, path: &Path) -> Option<String> {
    let recorded_time = match provider {
        Provider::Claude => claude::recorded_time,
        Provider::Codex => codex::recorded_time,
        Provider::Antigravity => antigravity::recorded_time,
    };
    let mut size = CHUNK;
    loop {
        let (bytes, is_whole) = read_end(path, size).ok()?;
        let lines = bytes.split_inclusive(|byte| *byte == b'\n');
        let complete = lines.skip(usize::from(!is_whole)).collect::<Vec<_>>();
        for line in complete.into_iter().rev() {
            match serde_json::from_slice::<Record>(line) {
                Ok(record) => {
                    if let Some(time) = recorded_time(&record) {
                        return instant(time).map(|_| time.to_owned());
                    }
                }
                Err(_) if line.ends_with(b"\n") => return None,
                Err(_) => {}
            }
        }
        if is_whole {
            return None;
        }
        size *= 4;
    }
}

fn is_compressed(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "zst")
}

fn read_start(path: &Path, size: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut start = Vec::new();
    let is_whole = read_chunks(path, |chunk| {
        start.extend_from_slice(chunk);
        start.len() < size
    })?;
    Ok((start, is_whole))
}

fn read_end(path: &Path, size: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut end = Vec::new();
    if !is_compressed(path) {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        let position = length.saturating_sub(size as u64);
        file.seek(SeekFrom::Start(position))?;
        file.take(length - position).read_to_end(&mut end)?;
        return Ok((end, position == 0));
    }

    let mut is_whole = true;
    read_chunks(path, |chunk| {
        end.extend_from_slice(chunk);
        if end.len() > size * 2 {
            end.drain(..end.len() - size);
            is_whole = false;
        }
        true
    })?;
    Ok((end, is_whole))
}

fn read_chunks(path: &Path, mut wants_more: impl FnMut(&[u8]) -> bool) -> io::Result<bool> {
    let mut source = BufReader::with_capacity(CHUNK, File::open(path)?);
    let mut buffer = vec![0; CHUNK];
    if !is_compressed(path) {
        return read_all(&mut source, &mut buffer, &mut wants_more);
    }
    while !source.fill_buf()?.is_empty() {
        let mut frame = StreamingDecoder::new(&mut source).map_err(io::Error::other)?;
        if !read_all(&mut frame, &mut buffer, &mut wants_more)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn read_all(
    source: &mut impl Read,
    buffer: &mut [u8],
    wants_more: &mut impl FnMut(&[u8]) -> bool,
) -> io::Result<bool> {
    loop {
        let length = source.read(buffer)?;
        if length == 0 {
            return Ok(true);
        }
        if !wants_more(&buffer[..length]) {
            return Ok(false);
        }
    }
}

fn instant(time: &str) -> Option<(i64, u32)> {
    static TIME: LazyLock<Regex> = LazyLock::new(|| {
        let date = r"^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})";
        let rest = r"(?:\.([0-9]{1,9}))?(?:Z|([+-][0-9]{2}):([0-9]{2}))$";
        Regex::new(&format!("{date}{rest}")).expect("the time pattern compiles")
    });
    let parts = TIME.captures(time)?;
    let number = |index: usize| -> i64 {
        let part = parts.get(index).map_or("0", |part| part.as_str());
        part.parse().unwrap_or_default()
    };
    let (year, month, day) = (number(1), number(2), number(3));
    let (hour, minute, second) = (number(4), number(5), number(6));
    let is_valid = (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        && second <= 60;
    if !is_valid {
        return None;
    }

    let shifted_year = if month > 2 { year } else { year - 1 };
    let shifted_month = (month + 9) % 12;
    let leap_days = shifted_year / 4 - shifted_year / 100 + shifted_year / 400;
    let days = shifted_year * 365 + leap_days + (shifted_month * 153 + 2) / 5 + day;
    let is_negative = parts
        .get(8)
        .is_some_and(|hours| hours.as_str().starts_with('-'));
    let offset_minutes = if is_negative { -number(9) } else { number(9) };
    let offset = number(8) * 3600 + offset_minutes * 60;
    let fraction = parts.get(7).map_or("0", |part| part.as_str());
    let nanoseconds = format!("{fraction:0<9}").parse().ok()?;
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset;
    Some((seconds, nanoseconds))
}

fn normalized(path: &Path) -> PathBuf {
    if let Ok(path) = fs::canonicalize(path) {
        return path;
    }
    let mut normalized = PathBuf::new();
    for component in std::path::absolute(path)
        .iter()
        .flat_map(|path| path.components())
    {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component),
        }
    }
    normalized
}

fn below_home(path: &str) -> String {
    let home = env::home_dir().filter(|home| !home.as_os_str().is_empty());
    let rest = home.and_then(|home| Path::new(path).strip_prefix(home).ok().map(Path::to_owned));
    match rest {
        None => path.to_owned(),
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
    }
}

fn ambiguous(candidates: &[Found]) -> Error {
    let described: Vec<String> = candidates
        .iter()
        .map(|session| {
            let time = session.last_time();
            format!(
                "{} {} {} {}",
                session.provider.name(),
                session.host().unwrap_or("-"),
                session.head.session_id,
                time.as_deref().unwrap_or("-")
            )
        })
        .collect();
    Error::selection(
        "AMBIGUOUS_SESSION",
        format!(
            "{} sessions match, select one with --provider, --host or --input: {}",
            candidates.len(),
            described.join("; ")
        ),
    )
}

fn not_found() -> Error {
    Error::selection("SESSION_NOT_FOUND", "no transcript of such a session")
}

fn escape() -> Error {
    Error::source(
        "PATH_ESCAPE",
        "a recorded session link leads out of the session directory or the provider directory",
    )
}

fn mismatch(reason: &str) -> Error {
    Error::selection("POINTER_MISMATCH", reason)
}

fn invalid_hook() -> Error {
    Error::selection(
        "INVALID_HOOK_INPUT",
        "stdin holds no hook object with a session id, transcript path and cwd",
    )
}
