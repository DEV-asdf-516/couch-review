use std::collections::HashMap;

use crate::adapters::{Adapted, antigravity, claude, codex, is_identifier};
use crate::cli::{Options, Provider};
use crate::filter;
use crate::model::{
    AncestorLink, AppliedOptions, Counts, Error, EventKind, Session, Source, SourceRef, TurnRange,
    Warning,
};
use crate::output::FileIdentity;
use crate::resolver::{LinkedSessions, Resolved};

#[derive(Debug)]
pub struct Lineage {
    pub blocks: Vec<Block>,
    pub selected: usize,
    pub files: Vec<FileIdentity>,
}

#[derive(Debug)]
pub struct Block {
    pub adapted: Adapted,
    pub sources: Vec<Source>,
    pub turn_limit: Option<TurnRange>,
    ancestors: Vec<AncestorLink>,
    started_agents: HashMap<String, String>,
}

struct Member {
    session_id: String,
    resolved: Resolved,
    ancestors: Vec<AncestorLink>,
    end_ordinal: Option<u64>,
    parent: Option<String>,
}

struct ChildLink {
    session_id: String,
    event_id: Option<String>,
    source_ref: SourceRef,
}

struct Walk<'a> {
    provider: Provider,
    options: &'a Options,
    linked: LinkedSessions,
    blocks: Vec<Block>,
    files: Vec<FileIdentity>,
}

pub fn collect(
    selected: Resolved,
    options: &Options,
    applied: &AppliedOptions,
) -> Result<Lineage, Error> {
    let provider = selected.provider;
    let wants_links = options.include_agents || options.include_ancestors;
    if provider == Provider::Antigravity && wants_links {
        return Err(Error::selection(
            "UNSUPPORTED_FOR_PROVIDER",
            "Antigravity transcripts record no links between sessions, so --include-agents and --include-ancestors cannot be used",
        ));
    }

    let mut walk = Walk {
        provider,
        options,
        linked: LinkedSessions::new(provider, options.allow_partial),
        blocks: Vec::new(),
        files: Vec::new(),
    };
    let mut line = Vec::new();
    walk.trace(Member::of(selected, None), &mut Vec::new(), &mut line)?;
    walk.adapt_line(line)?;

    let last = walk.blocks.len() - 1;
    let block = &mut walk.blocks[last];
    let turn_range = filter::turn_range(applied, block.adapted.total_turns)?;
    block.adapted.session.turn_range = turn_range;
    block.turn_limit = filter::turn_limit(applied, turn_range);

    if options.include_agents {
        let sessions = walk.blocks.iter().map(Block::session_id);
        let mut open: Vec<String> = sessions.map(str::to_owned).collect();
        for index in 0..=last {
            walk.add_children(index, &mut open)?;
        }
    }
    walk.warn_missing_ancestors();
    Ok(Lineage {
        blocks: walk.blocks,
        selected: last,
        files: walk.files,
    })
}

impl Walk<'_> {
    fn trace(
        &mut self,
        mut member: Member,
        open: &mut Vec<String>,
        line: &mut Vec<Member>,
    ) -> Result<(), Error> {
        open.push(member.session_id.clone());
        for link in &member.ancestors {
            let lacks_boundary = self.provider == Provider::Codex && link.end_ordinal.is_none();
            if !self.options.include_ancestors || lacks_boundary {
                continue;
            }
            if open.contains(&link.session_id) {
                return Err(cycle());
            }
            let is_included = |known: &Member| known.session_id == link.session_id;
            if !line.iter().any(is_included) {
                let Some(resolved) = self.linked.find(&link.session_id)? else {
                    continue;
                };
                let ends = link.end_ordinal.into_iter().chain(member.end_ordinal);
                self.trace(Member::of(resolved, ends.min()), open, line)?;
            }
            member.parent = Some(link.session_id.clone());
        }
        open.pop();
        line.push(member);
        Ok(())
    }

    fn adapt_line(&mut self, line: Vec<Member>) -> Result<(), Error> {
        for (index, member) in line.iter().enumerate() {
            let is_selected = index + 1 == line.len();
            let snapshots = &member.resolved.snapshots;
            let mut source_host = None;
            let mut adapted = match self.provider {
                Provider::Claude => {
                    let first_files = line.iter().map(|member| &member.resolved.snapshots[0]);
                    let files: Vec<_> = first_files.collect();
                    let branch = self.options.branch.as_deref();
                    let context = claude::Context {
                        branch: branch.filter(|_| is_selected),
                        allow_unknown: self.options.allow_unknown,
                        earlier: &files[..index],
                        later: &files[index + 1..],
                    };
                    claude::adapt(&snapshots[0], context)?
                }
                Provider::Codex => {
                    let context = codex::Context {
                        allow_unknown: self.options.allow_unknown,
                        end_ordinal: member.end_ordinal,
                        is_base_read: member.parent.is_some(),
                    };
                    codex::adapt(snapshots, context)?
                }
                Provider::Antigravity => {
                    let location = antigravity::Location::of(&member.resolved.files[0]);
                    source_host = location.source_host();
                    antigravity::adapt(&snapshots[0], &location, self.options.allow_unknown)?
                }
            };
            if !is_selected {
                adapted.session.relation = "ancestor";
            }
            adapted.session.parent_session_id.clone_from(&member.parent);
            if self.options.include_agents && self.provider == Provider::Claude {
                let session = &adapted.session;
                let native_id = session.native_session_id.as_ref();
                let native_id = native_id.unwrap_or(&session.session_id);
                let file = &member.resolved.files[0];
                self.linked.add_agents_of(file, native_id)?;
            }
            self.add_block(adapted, &member.resolved, source_host);
        }
        Ok(())
    }

    fn add_block(
        &mut self,
        mut adapted: Adapted,
        resolved: &Resolved,
        source_host: Option<&'static str>,
    ) {
        let snapshots = &resolved.snapshots;
        let mut sources = Vec::with_capacity(snapshots.len());
        for (snapshot, file) in snapshots.iter().zip(&adapted.files) {
            let is_cut_record = |warning: &&Warning| {
                warning.code == "SOURCE_TRUNCATED" && warning.file.as_ref() == Some(&file.file)
            };
            let cut_warnings = adapted.warnings.iter().filter(is_cut_record);
            sources.push(Source {
                file: file.file.clone(),
                compression: snapshot.compression,
                bytes_read: snapshot.bytes_read,
                records: snapshot.rows.len() as u64,
                dropped_bytes: snapshot.dropped.map_or(0, |dropped| dropped.bytes),
                dropped_line: snapshot.dropped.map(|dropped| dropped.line),
                truncated_records: cut_warnings.map(|warning| warning.count).sum(),
                provider_versions: file.provider_versions.clone(),
                source_host,
                support_status: file.support_status,
            });
        }
        let dropped_lines = sources.iter().filter_map(|source| {
            Some(Warning {
                code: "PARTIAL_LAST_LINE",
                file: Some(source.file.clone()),
                line: Some(source.dropped_line?),
                block: None,
                subject: None,
                count: 1,
                text: "an incomplete last line was dropped",
            })
        });
        adapted.warnings.extend(dropped_lines);

        let started_agents = match resolved.provider {
            Provider::Claude if self.options.include_agents => {
                claude::started_agents(&snapshots[0])
            }
            Provider::Codex if self.options.include_agents => codex::started_agents(snapshots),
            _ => HashMap::new(),
        };
        self.files.extend(&resolved.sources);
        self.blocks.push(Block {
            adapted,
            sources,
            turn_limit: None,
            ancestors: resolved.ancestors(),
            started_agents,
        });
    }

    fn add_children(&mut self, parent: usize, open: &mut Vec<String>) -> Result<(), Error> {
        let parent_id = self.blocks[parent].session_id().to_owned();
        for link in self.child_links(parent) {
            if link.session_id == parent_id {
                continue;
            }
            if open.contains(&link.session_id) {
                return Err(cycle());
            }
            let is_included = |block: &Block| block.session_id() == link.session_id;
            if self.blocks.iter().any(is_included) {
                continue;
            }
            let Some(child) = self.read_child(&link.session_id)? else {
                self.add_missing_child(parent, &parent_id, link);
                continue;
            };
            let (mut adapted, resolved) = child;
            adapted.session.relation = "subagent";
            adapted.session.parent_session_id = Some(parent_id.clone());
            adapted.session.link_event_id = link.event_id;
            let index = self.blocks.len();
            self.add_block(adapted, &resolved, None);
            drop(resolved);
            open.push(link.session_id);
            self.add_children(index, open)?;
            open.pop();
        }
        Ok(())
    }

    fn child_links(&self, parent: usize) -> Vec<ChildLink> {
        let block = &self.blocks[parent];
        let mut links = Vec::new();
        for event in &block.adapted.events {
            let is_call = event.kind == EventKind::ToolCall;
            let Some(call_id) = event.call_id.as_deref().filter(|_| is_call) else {
                continue;
            };
            if !filter::is_within(event, block.turn_limit) {
                continue;
            }
            let recorded = block.started_agents.get(call_id);
            let (agents, event_id) = match self.provider {
                Provider::Claude => (
                    self.linked.agents_started_by(call_id, recorded),
                    event.event_id.clone(),
                ),
                _ => (
                    recorded.into_iter().cloned().collect(),
                    Some(call_id.to_owned()),
                ),
            };
            links.extend(agents.into_iter().map(|session_id| ChildLink {
                session_id,
                event_id: event_id.clone(),
                source_ref: event.source_ref.clone(),
            }));
        }
        links
    }

    fn read_child(&mut self, session_id: &str) -> Result<Option<(Adapted, Resolved)>, Error> {
        let resolved = match self.provider {
            Provider::Claude => self.linked.find_agent(session_id)?,
            _ => self.linked.find(session_id)?,
        };
        let Some(resolved) = resolved else {
            return Ok(None);
        };
        let allow_unknown = self.options.allow_unknown;
        let adapted = match self.provider {
            Provider::Claude => {
                let context = claude::Context {
                    allow_unknown,
                    ..claude::Context::default()
                };
                claude::adapt(&resolved.snapshots[0], context)?
            }
            _ => {
                let context = codex::Context {
                    allow_unknown,
                    ..codex::Context::default()
                };
                codex::adapt(&resolved.snapshots, context)?
            }
        };
        let holds_child = adapted.session.session_id == session_id;
        Ok(holds_child.then_some((adapted, resolved)))
    }

    fn add_missing_child(&mut self, parent: usize, parent_id: &str, link: ChildLink) {
        self.blocks[parent].adapted.warnings.push(Warning {
            code: "CHILD_NOT_FOUND",
            file: Some(link.source_ref.file),
            line: Some(link.source_ref.line),
            block: link.source_ref.block,
            subject: Some(subject(&link.session_id)),
            count: 1,
            text: "no transcript of a subagent that this tool call started",
        });
        self.blocks.push(Block {
            adapted: Adapted {
                files: Vec::new(),
                session: Session {
                    session_id: link.session_id,
                    native_session_id: None,
                    relation: "subagent",
                    parent_session_id: Some(parent_id.to_owned()),
                    link_event_id: link.event_id,
                    status: "missing",
                    turn_range: None,
                    open_turn_id: None,
                },
                total_turns: 0,
                events: Vec::new(),
                duplicate_records: 0,
                exclusions: Counts::default(),
                warnings: Vec::new(),
            },
            sources: Vec::new(),
            turn_limit: None,
            ancestors: Vec::new(),
            started_agents: HashMap::new(),
        });
    }

    fn warn_missing_ancestors(&mut self) {
        let included = self.blocks.iter().filter(|block| !block.sources.is_empty());
        let included: Vec<String> = included
            .map(|block| block.session_id().to_owned())
            .collect();
        for block in &mut self.blocks {
            let missing = block
                .ancestors
                .iter()
                .filter(|link| !included.contains(&link.session_id));
            let files = &block.adapted.files;
            block.adapted.warnings.extend(missing.map(|link| Warning {
                code: "ANCESTOR_NOT_INCLUDED",
                file: files.get(link.file_index).map(|file| file.file.clone()),
                line: Some(link.line),
                block: None,
                subject: Some(subject(&link.session_id)),
                count: 1,
                text: "a recorded ancestor of this session is not in the document",
            }));
        }
    }
}

impl Block {
    fn session_id(&self) -> &str {
        &self.adapted.session.session_id
    }
}

impl Member {
    fn of(resolved: Resolved, end_ordinal: Option<u64>) -> Self {
        Self {
            session_id: resolved.session_id(),
            ancestors: resolved.ancestors(),
            resolved,
            end_ordinal,
            parent: None,
        }
    }
}

impl Resolved {
    fn session_id(&self) -> String {
        let session_id = match self.provider {
            Provider::Claude => claude::session_id(&self.snapshots[0]),
            Provider::Codex => codex::session_id(&self.snapshots),
            Provider::Antigravity => None,
        };
        session_id.unwrap_or_default()
    }

    fn ancestors(&self) -> Vec<AncestorLink> {
        let mut links = match self.provider {
            Provider::Claude => claude::ancestors(&self.snapshots[0]),
            Provider::Codex => codex::ancestor(&self.snapshots).into_iter().collect(),
            Provider::Antigravity => Vec::new(),
        };
        let session_id = self.session_id();
        links.retain(|link| link.session_id != session_id);
        links
    }
}

fn subject(session_id: &str) -> String {
    let printable = Some(session_id).filter(|id| is_identifier(id));
    format!("session:{}", printable.unwrap_or("<invalid>"))
}

fn cycle() -> Error {
    Error::source(
        "LINEAGE_CYCLE",
        "the recorded links between sessions form a cycle",
    )
}
