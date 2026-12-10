use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const MIB: u64 = 1024 * 1024;
const TRANSCRIPTS: [(&str, u64, bool); 8] = [
    ("claude", 10 * MIB, false),
    ("claude", 100 * MIB, false),
    ("codex", 10 * MIB, false),
    ("codex", 100 * MIB, false),
    ("antigravity", 10 * MIB, false),
    ("antigravity", 100 * MIB, false),
    ("claude", 100 * MIB, true),
    ("codex", 100 * MIB, true),
];
const IMAGE_SIZE: usize = 256 * 1024;
const RUNS: usize = 5;
const BINARY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target/release/couch-handover");

const WORDS: [&str; 32] = [
    "session",
    "token",
    "the",
    "file",
    "returns",
    "a",
    "result",
    "when",
    "parser",
    "reads",
    "value",
    "and",
    "test",
    "fails",
    "with",
    "error",
    "세션을",
    "확인하고",
    "결과를",
    "저장합니다",
    "테스트가",
    "실패하면",
    "다시",
    "실행해",
    "주세요",
    "src/main.rs",
    "fn",
    "let",
    "0x1f",
    "42",
    "{}",
    "=>",
];

struct Words(u64);

impl Words {
    fn step(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005);
        self.0 = self.0.wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn next(&mut self) -> &'static str {
        WORDS[(self.step() >> 59) as usize]
    }

    fn image(&mut self) -> String {
        const BASE64: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        (0..IMAGE_SIZE)
            .map(|_| char::from(BASE64[(self.step() >> 58) as usize]))
            .collect()
    }

    fn text(&mut self, lines: usize) -> String {
        let mut line = || (0..10).map(|_| self.next()).collect::<Vec<_>>().join(" ");
        (0..lines).map(|_| line()).collect::<Vec<_>>().join("\n")
    }
}

struct Run {
    time: Duration,
    peak_memory: u64,
}

fn main() -> Result<(), Box<dyn Error>> {
    if !Path::new(BINARY).is_file() {
        return Err("run `cargo build --release --locked` first".into());
    }
    let directory = tempfile::tempdir()?;
    let tokenizer = tiktoken_rs::o200k_base()?;
    println!(
        "| Provider | Input MiB | Time s | Peak memory MiB | TOON MiB | JSON MiB | Compact JSON MiB |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- |");
    let mut token_rows = Vec::new();
    let mut auto_rows = Vec::new();
    for (provider, size, has_images) in TRANSCRIPTS {
        let input = directory.path().join(format!("{provider}.jsonl"));
        let input_size = write_input(provider, &input, size, has_images)?;
        let toon = directory.path().join("handover.toon");
        let json = directory.path().join("handover.json");
        let (time, peak_memory) = export_repeatedly(provider, &input, &toon, "toon")?;
        export(provider, &input, &json, "json")?;

        let toon = fs::read_to_string(&toon)?;
        let json = fs::read_to_string(&json)?;
        let compact = serde_json::from_str::<Value>(&json)?.to_string();
        let sizes = [&toon, &json, &compact].map(|text| mib(text.len() as u64));
        let content = if has_images { ", images" } else { "" };
        println!(
            "| {provider}{content} | {:.1} | {time:.2} | {:.0} | {:.1} | {:.1} | {:.1} |",
            mib(input_size),
            mib(peak_memory),
            sizes[0],
            sizes[1],
            sizes[2],
        );
        if has_images {
            continue;
        }
        let tokens = [&toon, &json, &compact].map(|text| tokenizer.count_ordinary(text));
        token_rows.push(format!(
            "| {provider} | {:.1} | {} | {} | {} |",
            mib(input_size),
            tokens[0],
            tokens[1],
            tokens[2],
        ));
        let auto = directory.path().join("handover.auto");
        let (time, peak_memory) = export_repeatedly(provider, &input, &auto, "auto")?;
        auto_rows.push(format!(
            "| {provider} | {:.1} | {time:.2} | {:.0} | {} |",
            mib(input_size),
            mib(peak_memory),
            tokenizer.count_ordinary(&fs::read_to_string(&auto)?),
        ));
    }
    println!("\n| Provider | Input MiB | TOON tokens | JSON tokens | Compact JSON tokens |");
    println!("| --- | --- | --- | --- | --- |");
    println!("{}", token_rows.join("\n"));
    println!("\n| Provider | Input MiB | Auto time s | Auto peak memory MiB | Auto tokens |");
    println!("| --- | --- | --- | --- | --- |");
    println!("{}", auto_rows.join("\n"));
    Ok(())
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / MIB as f64
}

fn export_repeatedly(
    provider: &str,
    input: &Path,
    output: &Path,
    format: &str,
) -> Result<(f64, u64), Box<dyn Error>> {
    let mut runs = Vec::new();
    for _ in 0..RUNS {
        runs.push(export(provider, input, output, format)?);
    }
    runs.sort_by_key(|run| run.time);
    let peak_memory = runs.iter().map(|run| run.peak_memory).max();
    Ok((
        runs[RUNS / 2].time.as_secs_f64(),
        peak_memory.unwrap_or_default(),
    ))
}

fn export(
    provider: &str,
    input: &Path,
    output: &Path,
    format: &str,
) -> Result<Run, Box<dyn Error>> {
    let report_option = if cfg!(target_os = "macos") {
        "-l"
    } else {
        "-v"
    };
    let started = Instant::now();
    let finished = Command::new("/usr/bin/time")
        .args([report_option, BINARY, "--provider", provider, "--input"])
        .arg(input)
        .args(["--include-tools", "--force", "--format", format, "--output"])
        .arg(output)
        .output()?;
    let time = started.elapsed();
    let report = String::from_utf8_lossy(&finished.stderr);
    if !finished.status.success() {
        return Err(format!("the export failed: {report}").into());
    }
    let memory_line = report
        .lines()
        .find(|line| line.to_lowercase().contains("maximum resident set size"))
        .ok_or("/usr/bin/time reports no peak memory")?;
    let number: String = memory_line.chars().filter(char::is_ascii_digit).collect();
    let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
    Ok(Run {
        time,
        peak_memory: number.parse::<u64>()? * unit,
    })
}

fn write_input(
    provider: &str,
    path: &Path,
    size: u64,
    has_images: bool,
) -> Result<u64, Box<dyn Error>> {
    let mut file = BufWriter::new(File::create(path)?);
    let mut words = Words(1);
    let mut written = 0;
    if provider == "codex" {
        let meta =
            json!({"id": "demo", "cwd": "/work/demo", "cli_version": "0.160.1", "source": "exec"});
        written += write_row(&mut file, &codex_row(0, "session_meta", meta))?;
    }
    let mut turn = 0;
    while written < size {
        let (request, answer, result) = (words.text(3), words.text(6), words.text(20));
        let command = words.text(1);
        let mut records = match provider {
            "claude" => claude_turn(turn, &request, &answer, &command, &result),
            "codex" => codex_turn(turn, &request, &answer, &command, &result),
            _ => antigravity_turn(turn, &request, &answer, &command, &result),
        };
        if has_images {
            add_images(provider, &mut records, &words.image(), &words.image());
        }
        for record in &records {
            written += write_row(&mut file, record)?;
        }
        turn += 1;
    }
    file.flush()?;
    Ok(written)
}

fn write_row(file: &mut impl Write, record: &Value) -> std::io::Result<u64> {
    let line = format!("{record}\n");
    file.write_all(line.as_bytes())?;
    Ok(line.len() as u64)
}

fn claude_turn(turn: u64, request: &str, answer: &str, command: &str, result: &str) -> Vec<Value> {
    let row = |step: u64, kind: &str, message: Value| {
        let number = turn * 4 + step;
        json!({
            "type": kind,
            "uuid": format!("row-{number}"),
            "parentUuid": number.checked_sub(1).map(|parent| format!("row-{parent}")),
            "sessionId": "demo",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "version": "2.1.300",
            "cwd": "/work/demo",
            "isSidechain": false,
            "turnOrigin": (step == 0).then_some("human"),
            "message": message,
        })
    };
    let call_id = format!("call-{turn}");
    let call =
        json!({"type": "tool_use", "id": call_id, "name": "Bash", "input": {"command": command}});
    let output = json!({"type": "tool_result", "tool_use_id": call_id, "content": result, "is_error": false});
    let text = json!({"type": "text", "text": answer});
    vec![
        row(0, "user", json!({"role": "user", "content": request})),
        row(
            1,
            "assistant",
            json!({"role": "assistant", "id": format!("a-{turn}"), "content": [call]}),
        ),
        row(2, "user", json!({"role": "user", "content": [output]})),
        row(
            3,
            "assistant",
            json!({"role": "assistant", "id": format!("b-{turn}"), "content": [text]}),
        ),
    ]
}

fn add_images(provider: &str, records: &mut [Value], requested: &str, returned: &str) {
    if provider == "claude" {
        let blocks = |text: &Value, data: &str| {
            let source = json!({"type": "base64", "media_type": "image/png", "data": data});
            json!([{"type": "text", "text": text}, {"type": "image", "source": source}])
        };
        let request = &mut records[0]["message"]["content"];
        *request = blocks(request, requested);
        let result = &mut records[2]["message"]["content"][0]["content"];
        *result = blocks(result, returned);
        records[2]["toolUseResult"] = json!({"type": "image", "file": {"base64": returned}});
        return;
    }
    let image = |kind: &str, data: &str| {
        let url = format!("data:image/png;base64,{data}");
        json!({"type": kind, "image_url": url})
    };
    let message = &mut records[1]["payload"]["content"];
    *message = json!([message[0], image("input_image", requested)]);
    let item = &mut records[2]["payload"]["item"]["content"];
    *item = json!([item[0], image("image", requested)]);
    let output = &mut records[4]["payload"]["output"];
    *output = json!([{"type": "input_text", "text": output}, image("input_image", returned)]);
}

fn codex_row(ordinal: u64, kind: &str, payload: Value) -> Value {
    json!({"timestamp": "2026-01-01T00:00:00.000Z", "ordinal": ordinal, "type": kind, "payload": payload})
}

fn codex_turn(turn: u64, request: &str, answer: &str, command: &str, result: &str) -> Vec<Value> {
    let turn_id = format!("turn-{turn}");
    let call_id = format!("call-{turn}");
    let item = |item: Value| json!({"type": "item_completed", "turn_id": turn_id, "item": item});
    let payloads = [
        (
            "event_msg",
            json!({"type": "task_started", "turn_id": turn_id}),
        ),
        (
            "response_item",
            json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": request}]}),
        ),
        (
            "event_msg",
            item(
                json!({"type": "UserMessage", "id": format!("u-{turn}"), "content": [{"type": "text", "text": request}]}),
            ),
        ),
        (
            "response_item",
            json!({"type": "custom_tool_call", "call_id": call_id, "name": "exec", "input": command}),
        ),
        (
            "response_item",
            json!({"type": "custom_tool_call_output", "call_id": call_id, "output": result}),
        ),
        (
            "event_msg",
            item(
                json!({"type": "AgentMessage", "id": format!("a-{turn}"), "content": [{"type": "Text", "text": answer}]}),
            ),
        ),
        (
            "response_item",
            json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": answer}]}),
        ),
        (
            "event_msg",
            json!({"type": "task_complete", "turn_id": turn_id}),
        ),
    ];
    let first = turn * payloads.len() as u64 + 1;
    let numbered = (first..).zip(payloads);
    numbered
        .map(|(ordinal, (kind, payload))| codex_row(ordinal, kind, payload))
        .collect()
}

fn antigravity_turn(
    turn: u64,
    request: &str,
    answer: &str,
    command: &str,
    result: &str,
) -> Vec<Value> {
    let row = |step: u64, source: &str, kind: &str, content: &str| {
        json!({
            "step_index": turn * 4 + step,
            "source": source,
            "type": kind,
            "status": "DONE",
            "created_at": "2026-01-01T00:00:00Z",
            "content": content,
        })
    };
    let request = format!(
        "<USER_REQUEST>\n{request}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\ndemo\n</ADDITIONAL_METADATA>"
    );
    let mut call = row(1, "MODEL", "PLANNER_RESPONSE", "");
    call["tool_calls"] = json!([{"name": "run_command", "args": {"command": command}}]);
    vec![
        row(0, "USER_EXPLICIT", "USER_INPUT", &request),
        call,
        row(2, "MODEL", "GENERIC", result),
        row(3, "MODEL", "PLANNER_RESPONSE", answer),
    ]
}
