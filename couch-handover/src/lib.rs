pub mod adapters;
pub mod cli;
pub mod encode;
pub mod filter;
pub mod hybrid;
pub mod lineage;
pub mod model;
pub mod output;
pub mod partition;
pub mod redact;
pub mod resolver;
pub mod snapshot;
pub mod tokens;

use cli::Options;
use encode::Encoded;
use lineage::Lineage;
use model::{
    AppliedOptions, Counts, Document, Error, Event, SCHEMA_VERSION, Selection, Statistics, Warning,
};
use output::FileIdentity;
use partition::Partition;
use redact::Redactor;

#[derive(Debug)]
pub struct Export {
    pub content: Content,
    pub sources: Vec<FileIdentity>,
    pub warnings: Vec<Warning>,
}

#[derive(Debug)]
pub enum Content {
    Document(Encoded),
    Parts(Partition),
}

pub fn redaction_disabled_warning() -> Warning {
    Warning {
        code: "REDACTION_DISABLED",
        file: None,
        line: None,
        block: None,
        subject: None,
        count: 1,
        text: "--no-redact is set and credentials are not masked",
    }
}

pub fn export(options: &Options, redactor: &Redactor) -> Result<Export, Error> {
    options.check()?;
    let mut resolved = resolver::resolve(options)?;
    let provider = resolved.provider;
    let mut lookup_warnings = std::mem::take(&mut resolved.warnings);
    let applied = AppliedOptions {
        last: options.last,
        from_turn: options.from_turn,
        to_turn: options.to_turn,
        include_tools: options.include_tools,
        include_agents: options.include_agents,
        include_ancestors: options.include_ancestors,
        branch: options.branch.clone(),
        max_bytes: options.max_bytes,
        allow_partial: options.allow_partial,
        allow_unknown: options.allow_unknown,
        user_redact_rules: redactor.user_rules,
        no_redact: redactor.is_disabled,
    };
    let Lineage {
        mut blocks,
        selected,
        files,
    } = lineage::collect(resolved, options, &applied)?;

    let mut exclusions = Counts::default();
    let mut events = Vec::with_capacity(blocks.len());
    let mut answers = Vec::with_capacity(blocks.len());
    for block in &mut blocks {
        exclusions.merge(&block.adapted.exclusions);
        let (kept, answer_warning) = filter::select(
            std::mem::take(&mut block.adapted.events),
            block.turn_limit,
            options.include_tools,
            &mut exclusions,
        );
        events.push(kept);
        answers.push(answer_warning);
    }

    let root_session = &blocks[selected].adapted.session;
    let root_session_id = root_session.session_id.clone();
    let turn_range = root_session.turn_range;
    let total_turns = blocks[selected].adapted.total_turns;
    let mut sources = Vec::new();
    let mut sessions = Vec::with_capacity(blocks.len());
    let mut warnings = Vec::new();
    let mut duplicate_records = 0;
    for (index, (block, answer_warning)) in blocks.into_iter().zip(answers).enumerate() {
        let is_in_line = index <= selected;
        let linked = if is_in_line {
            &events[..=selected]
        } else {
            &events[index..=index]
        };
        warnings.extend(block.adapted.warnings);
        warnings.extend(filter::unresolved_references(&events[index], linked));
        warnings.extend(answer_warning);
        duplicate_records += block.adapted.duplicate_records;
        sources.extend(block.sources);
        sessions.push(block.adapted.session);
    }
    if redactor.is_disabled {
        warnings.push(redaction_disabled_warning());
    }

    let boundaries: Vec<_> = events
        .iter()
        .flat_map(|events| partition::boundaries(events))
        .collect();
    let mut events: Vec<Event> = events.into_iter().flatten().collect();
    check_precision(&events)?;
    for (index, event) in events.iter_mut().enumerate() {
        event.seq = index as u64 + 1;
    }
    let has_unknown = warnings
        .iter()
        .any(|warning| warning.code == "UNKNOWN_RECORD");
    let has_dropped_line = sources.iter().any(|source| source.dropped_line.is_some());

    let document = Document {
        schema_version: SCHEMA_VERSION,
        exporter_version: env!("CARGO_PKG_VERSION"),
        toon_spec_version: encode::TOON_SPEC_VERSION,
        provider: provider.name(),
        root_session_id,
        selection: Selection {
            turn_range,
            total_turns,
            options: applied,
        },
        statistics: Statistics {
            records_read: sources.iter().map(|source| source.records).sum(),
            events_emitted: events.len() as u64,
            duplicate_records,
            truncated_records: sources.iter().map(|source| source.truncated_records).sum(),
            incomplete: has_unknown || has_dropped_line,
            exclusions,
            ..Statistics::default()
        },
        sources,
        sessions,
        warnings,
        events,
    };

    let mut value = encode::to_value(&document)?;
    lookup_warnings.extend(document.warnings);
    drop(document.events);
    redactor.document(&mut value)?;

    let tokenizer = options.tokenizer.unwrap_or_default();
    let content = match options.split_tokens {
        Some(budget) => {
            let budget = usize::try_from(budget).unwrap_or(usize::MAX);
            Content::Parts(partition::split(value, &boundaries, budget, tokenizer)?)
        }
        None => {
            let encoded = encode::encode_document(value, options.format, tokenizer)?;
            check_size(&encoded, options.max_bytes)?;
            Content::Document(encoded)
        }
    };
    Ok(Export {
        content,
        sources: files,
        warnings: lookup_warnings,
    })
}

fn check_size(encoded: &Encoded, max_bytes: Option<u64>) -> Result<(), Error> {
    let size = encoded.bytes.len();
    match max_bytes {
        Some(limit) if size as u64 > limit => Err(Error::document(
            "OUTPUT_TOO_LARGE",
            format!("the document has {size} bytes, more than --max-bytes {limit}"),
        )),
        _ => Ok(()),
    }
}

fn check_precision(events: &[Event]) -> Result<(), Error> {
    let Some(event) = events.iter().find(|event| event.loses_precision) else {
        return Ok(());
    };
    Err(Error::document(
        "NUMBER_PRECISION_LOSS",
        format!(
            "{} line {} holds a number that cannot be kept exactly",
            event.source_ref.file, event.source_ref.line
        ),
    ))
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[test]
    fn only_emitted_numbers_can_lose_precision() {
        let source = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/claude/lossy-number.jsonl"
        );
        let arguments = ["", "--provider", "claude", "--input", source, "--stdout"];
        let mut options = Options::try_parse_from(arguments).unwrap();
        let redactor = Redactor::built_in();
        export(&options, &redactor).unwrap();

        options.include_tools = true;
        let error = export(&options, &redactor).unwrap_err();
        assert_eq!(error.code, "NUMBER_PRECISION_LOSS");
        assert!(error.message.contains("line 2 "), "{}", error.message);
    }
}
