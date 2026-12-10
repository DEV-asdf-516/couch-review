use std::collections::HashSet;

use crate::model::{AppliedOptions, Counts, Error, Event, EventKind, TurnRange, Warning};

pub fn turn_range(options: &AppliedOptions, total_turns: u64) -> Result<Option<TurnRange>, Error> {
    let Some(whole) = TurnRange::whole(total_turns) else {
        return match options.from_turn.or(options.to_turn) {
            Some(_) => Err(out_of_range(total_turns)),
            None => Ok(None),
        };
    };
    if let Some(last) = options.last {
        let skipped = total_turns.saturating_sub(last);
        return Ok(Some(TurnRange {
            from: skipped + 1,
            to: total_turns,
        }));
    }
    let range = TurnRange {
        from: options.from_turn.unwrap_or(whole.from),
        to: options.to_turn.unwrap_or(whole.to),
    };
    if range.from > total_turns || range.to > total_turns {
        return Err(out_of_range(total_turns));
    }
    Ok(Some(range))
}

pub fn turn_limit(options: &AppliedOptions, turn_range: Option<TurnRange>) -> Option<TurnRange> {
    const NO_TURN: TurnRange = TurnRange { from: 1, to: 0 };
    let bound = options.last.or(options.from_turn).or(options.to_turn);
    bound.map(|_| turn_range.unwrap_or(NO_TURN))
}

pub fn is_within(event: &Event, limit: Option<TurnRange>) -> bool {
    limit.is_none_or(|range| {
        let turn = event.turn.as_ref();
        turn.is_some_and(|turn| (range.from..=range.to).contains(turn))
    })
}

pub fn select(
    events: Vec<Event>,
    limit: Option<TurnRange>,
    include_tools: bool,
    exclusions: &mut Counts,
) -> (Vec<Event>, Option<Warning>) {
    let mut selected = Vec::with_capacity(events.len());
    let mut answers: Option<Warning> = None;
    for event in events {
        if !is_within(&event, limit) {
            exclusions.add("outside_turn_range", 1);
            continue;
        }
        let tool_reason = match event.kind {
            EventKind::ToolCall => "tool_call",
            EventKind::ToolResult => "tool_result",
            EventKind::ToolExecution => "tool_execution",
            EventKind::Message | EventKind::Compaction | EventKind::Lifecycle => {
                selected.push(event);
                continue;
            }
        };
        if include_tools {
            selected.push(event);
            continue;
        }
        exclusions.add(tool_reason, 1);
        if event.holds_user_answer {
            answers
                .get_or_insert(Warning {
                    code: "USER_ANSWERS_IN_TOOLS",
                    file: Some(event.source_ref.file),
                    line: Some(event.source_ref.line),
                    block: None,
                    subject: None,
                    count: 0,
                    text: "answers of the user are in tool results; --include-tools exports them",
                })
                .count += 1;
        }
    }

    (selected, answers)
}

pub fn unresolved_references(events: &[Event], linked: &[Vec<Event>]) -> Vec<Warning> {
    let ids_of = |kind: EventKind| -> HashSet<&str> {
        linked
            .iter()
            .flatten()
            .filter(|event| event.kind == kind)
            .filter_map(|event| event.call_id.as_deref())
            .collect()
    };
    let calls = ids_of(EventKind::ToolCall);
    let results = ids_of(EventKind::ToolResult);
    events
        .iter()
        .filter(|event| {
            let counterparts = match event.kind {
                EventKind::ToolCall => &results,
                EventKind::ToolResult => &calls,
                _ => return false,
            };
            let call_id = event.call_id.as_deref();
            call_id.is_none_or(|id| !counterparts.contains(id))
        })
        .map(|event| Warning {
            code: "UNRESOLVED_REFERENCE",
            file: Some(event.source_ref.file.clone()),
            line: Some(event.source_ref.line),
            block: event.source_ref.block,
            subject: None,
            count: 1,
            text: "the other half of this tool call is outside the range or not recorded",
        })
        .collect()
}

fn out_of_range(total_turns: u64) -> Error {
    Error::selection(
        "TURN_OUT_OF_RANGE",
        format!("the turn range is outside the {total_turns} user turns of this session"),
    )
}
