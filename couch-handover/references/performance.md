# Performance

Measured on 2026-12-10 with version 0.1.0 of the binary on an Apple M5 with 16 GiB of memory, macOS 26.5.1 (arm64), and a release build by rustc 1.100.1.

All tables except the one under "Real sessions" and those under "Auto format" come from one run. The machine was not idle: other programs kept the load average at about 16 to 17, swap was in use, and it ran on battery power. The times are therefore longer than on an idle machine. Peak memory can also differ there, because the system moves memory out of a process when it runs short.

## Method

`examples/measure.rs` writes a synthetic transcript, runs the release binary on it, and prints the tables below. It is a development tool, is not part of the binary and is not run by `cargo test`.

```bash
cargo build --release --locked
cargo run --release --locked --example measure
```

- A turn is a request of 3 lines, a tool call, a tool result of 20 lines and an answer of 6 lines. The text is a fixed pseudo-random mix of English, Korean and code words, so every run uses the same input.
- A row marked "images" adds two images of 256 KiB of generated base64 text to every turn, one in the request and one in the tool result. Each transcript holds one of them twice, as the provider records it: Claude repeats the image of the tool result in `toolUseResult`, and Codex records the request as a response record and as an item. More than 99 % of such a transcript is image data. These rows have no token counts.
- The export uses `--input`, `--include-tools` and file output.
- Time is the median wall time of 5 runs, process start included. Peak memory is the highest maximum resident set size of these runs, from `/usr/bin/time`.
- JSON is the output of `--format json`, which is indented. Compact JSON is the same document without white space.
- Tokens are counted, not estimated, with `tiktoken-rs` 0.12.1 and its `o200k_base` encoding. Other models use other tokenizers, so their counts differ.

## Time, memory and size

| Provider | Input MiB | Time s | Peak memory MiB | TOON MiB | JSON MiB | Compact JSON MiB |
| --- | --- | --- | --- | --- | --- | --- |
| claude | 10.0 | 0.70 | 258 | 10.7 | 12.2 | 10.2 |
| claude | 100.0 | 10.32 | 2007 | 106.9 | 121.9 | 102.3 |
| codex | 10.0 | 0.65 | 231 | 8.4 | 9.6 | 8.0 |
| codex | 100.0 | 7.05 | 1647 | 84.3 | 95.6 | 80.5 |
| antigravity | 10.0 | 0.93 | 362 | 14.0 | 16.1 | 13.3 |
| antigravity | 100.0 | 11.10 | 2057 | 140.9 | 161.6 | 133.2 |
| claude, images | 100.2 | 0.29 | 19 | 0.5 | 0.6 | 0.4 |
| codex, images | 100.3 | 0.27 | 19 | 0.5 | 0.6 | 0.4 |

For the text transcripts, time grows by a factor of 11 to 15 from 10 MiB to 100 MiB and peak memory by a factor of 6 to 8. Peak memory is 16 to 36 times the input size. For the image transcripts it is about a fifth of the input size.

A source is read as a stream. Only the line being read, fixed-size buffers, the window of a zstd source and the parsed records are in memory, never the whole text of the source. Data that cannot reach the document is released as soon as its line is parsed:

- Claude: the data of image and document blocks, of which a SHA-256 digest stays to compare repeated rows, and every part of `toolUseResult` except `agentId` and `answers`
- Codex: the data of data-URL images and MCP images, and the result of an image generation

Everything else in the records stays in memory. The records without the released data, the document and its decoded copy are held as value trees, because the whole document is encoded and then decoded again to verify it. The peak was not broken down by step. A transcript with several hundred MiB of text can need more memory than a small machine has.

A source is read a second time to detect a change. This pass compares SHA-256 digests, and it decompresses and parses nothing.

## Real sessions

The synthetic text transcripts are a heavy case: almost all of their input reaches the document. To compare, the 8 largest Claude sessions and the 6 largest Codex rollouts (by stored size) on the same machine were exported with `--input` and `--stdout`, once without and once with `--include-tools`. Each row is one session and each value is from a single run. The load average was about 9 shortly before, and swap was almost full. All 28 exports succeeded.

"Input" is the size of the JSONL text; the Codex rollouts are zstd files and were decompressed during the export. "Output" is the TOON document with `--include-tools`.

| Provider | Stored MiB | Input MiB | Output MiB | Peak memory MiB, default | Peak memory MiB, `--include-tools` |
| --- | --- | --- | --- | --- | --- |
| claude | 82 | 82 | 0.9 | 49 | 54 |
| claude | 72 | 72 | 0.7 | 51 | 59 |
| claude | 61 | 61 | 0.9 | 27 | 32 |
| claude | 55 | 55 | 2.0 | 55 | 72 |
| claude | 45 | 45 | 0.4 | 23 | 28 |
| claude | 44 | 44 | 1.2 | 36 | 45 |
| claude | 39 | 39 | 1.2 | 33 | 42 |
| claude | 36 | 36 | 1.5 | 41 | 53 |
| codex | 143 | 195 | 1.0 | 56 | 65 |
| codex | 136 | 183 | 0.8 | 65 | 73 |
| codex | 73 | 101 | 0.6 | 43 | 37 |
| codex | 69 | 97 | 1.7 | 56 | 67 |
| codex | 41 | 56 | 0.5 | 58 | 61 |
| codex | 30 | 67 | 10.1 | 137 | 229 |

Input size does not predict peak memory here. The highest peak belongs to the smallest rollout by stored size, which has by far the largest output. Output size alone does not explain it either: without `--include-tools` the same session wrote only 1.1 MiB and still reached 137 MiB. This fits the way a source is read: what counts is the text that stays in the records after the data above is released, plus the document built from it. The peaks were not broken down by step, so this is an explanation and not a measurement.

## Tokens

| Provider | Input MiB | TOON tokens | JSON tokens | Compact JSON tokens |
| --- | --- | --- | --- | --- |
| claude | 10.0 | 3072793 | 3481098 | 2791875 |
| claude | 100.0 | 30682525 | 34748295 | 27884359 |
| codex | 10.0 | 2395700 | 2690494 | 2179491 |
| codex | 100.0 | 23939510 | 26875097 | 21785868 |
| antigravity | 10.0 | 4056843 | 4587921 | 3645976 |
| antigravity | 100.0 | 40554818 | 45854299 | 36454050 |

In these documents TOON takes 11 to 12 % fewer tokens than the indented JSON and 10 to 11 % more tokens than the compact JSON. Most of a document is text, which TOON does not shorten. The share depends on the transcript, and no saving is promised.

## Auto format

These numbers come from later runs on the same day and machine, with a load average of about 6 to 10. They must not be compared with the times above; the TOON columns here were measured again under the same conditions.

The synthetic transcripts, from `examples/measure.rs`, medians of 5 runs:

| Provider | Input MiB | TOON time s | Auto time s | TOON peak memory MiB | Auto peak memory MiB | TOON tokens | Auto tokens |
| --- | --- | --- | --- | --- | --- | --- | --- |
| claude | 10.0 | 0.32 | 1.98 | 270 | 353 | 3072793 | 2791875 |
| claude | 100.0 | 4.05 | 20.21 | 2115 | 2047 | 30682525 | 27884359 |
| codex | 10.0 | 0.25 | 1.49 | 237 | 315 | 2395700 | 2179491 |
| codex | 100.0 | 2.74 | 22.57 | 1941 | 1640 | 23939510 | 21785868 |
| antigravity | 10.0 | 0.56 | 3.56 | 366 | 403 | 4056843 | 3645976 |
| antigravity | 100.0 | 5.10 | 26.58 | 2617 | 2520 | 40554818 | 36454050 |

The compact JSON form was the smallest in all six. Auto takes 5 to 8 times as long as TOON.

Ten real sessions, 5 from Claude and 5 from Codex, each exported once without and once with `--include-tools`. Each value is from a single run.

| Session | Tools | TOON tokens | Compact JSON tokens | Hybrid tokens | Chosen | TOON time s | Auto time s | TOON peak memory MiB | Auto peak memory MiB |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| claude 1 | no | 59822 | 56062 | 51263 | hybrid | 0.14 | 0.21 | 46 | 90 |
| claude 1 | yes | 344380 | 326274 | 326061 | json | 0.15 | 0.35 | 53 | 99 |
| claude 2 | no | 24793 | 23727 | 23334 | hybrid | 0.06 | 0.12 | 20 | 67 |
| claude 2 | yes | 117112 | 110487 | 110503 | json | 0.06 | 0.16 | 23 | 69 |
| claude 3 | no | 8438 | 9837 | 8433 | toon | 0.04 | 0.09 | 21 | 67 |
| claude 3 | yes | 260526 | 252113 | 252011 | json | 0.05 | 0.24 | 26 | 74 |
| claude 4 | no | 19398 | 18444 | 17242 | hybrid | 0.04 | 0.10 | 17 | 64 |
| claude 4 | yes | 127614 | 120708 | 120739 | json | 0.04 | 0.16 | 21 | 67 |
| claude 5 | no | 61462 | 57121 | 49860 | hybrid | 0.08 | 0.15 | 67 | 113 |
| claude 5 | yes | 691885 | 661141 | 660920 | json | 0.09 | 0.62 | 86 | 132 |
| codex 1 | no | 16060 | 16122 | 16055 | toon | 0.00 | 0.06 | 12 | 58 |
| codex 1 | yes | 293983 | 292002 | 292031 | json | 0.01 | 0.21 | 16 | 65 |
| codex 2 | no | 11332 | 11393 | 11327 | toon | 0.00 | 0.05 | 7 | 55 |
| codex 2 | yes | 77187 | 76831 | 76861 | json | 0.00 | 0.09 | 8 | 56 |
| codex 3 | no | 13247 | 13310 | 13242 | toon | 0.00 | 0.05 | 9 | 55 |
| codex 3 | yes | 94283 | 93413 | 93444 | json | 0.00 | 0.10 | 10 | 57 |
| codex 4 | no | 8612 | 8674 | 8607 | toon | 0.00 | 0.05 | 8 | 55 |
| codex 4 | yes | 27190 | 26451 | 26482 | json | 0.00 | 0.06 | 8 | 56 |
| codex 5 | no | 8740 | 8844 | 8735 | toon | 0.00 | 0.06 | 7 | 55 |
| codex 5 | yes | 19528 | 19250 | 19238 | json | 0.00 | 0.07 | 7 | 55 |

Without tools the hybrid form was up to 13 % smaller than the better pure form, but in six of the ten sessions by only 5 tokens. With tools it was never more than 0.1 % smaller. A hybrid text is therefore written only when it saves at least 1 %. The "Chosen" column applies this rule to the measured counts; the rule was added after the runs and changes neither the counts nor the work that is timed.

Auto adds about 0.05 s and 45 MiB even to a small export, which is mostly the vocabulary of the tokenizer. The library makes the release binary about 8.1 MiB instead of 4.0 MiB, also for exports that do not use it.

Units of 4 events were chosen by a test with units of 1, 4, 8, 16, 32 and 64 events on 27 documents. 4 gave the smallest or nearly the smallest hybrid text in most of them; a unit of 1 was better in some and much worse in others.

## Parts

Single runs on the same day and machine, with a load average of about 10 to 12, `--include-tools` and `--split-tokens 50000`. The synthetic transcripts here are not those of `examples/measure.rs`: a step is a tool call, a result of 250 words and an answer of 60 words, with one step per turn, or with all steps in one turn. "Auto" is `--format auto` without splitting, measured right before.

| Transcript | Input MiB | Parts | Largest part, tokens | Auto tokens | Tokens of all parts | Auto time s | Split time s | Auto peak memory MiB | Split peak memory MiB |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| many turns | 10 | 50 | 49992 | 2423380 | 2424335 | 1.98 | 3.74 | 264 | 308 |
| one turn | 10 | 48 | 49993 | 2367719 | 2368620 | 1.54 | 5.84 | 319 | 270 |
| many turns | 100 | 492 | 50000 | 24249664 | 24261669 | 16.69 | 38.90 | 1671 | 2406 |

Six real sessions, 4 from Claude and 2 from Codex, were split at 50000 tokens, each without and with `--include-tools`. 11 of the 12 exports succeeded, with 1 to 15 parts in 0.1 to 2.9 s. For these a separate script found that the file hashes match, the `seq` ranges have no gap and `document_sha256` equals the hash of the unsplit TOON output. The twelfth failed with `TOKEN_BUDGET_EXCEEDED`, because one tool event needs 52059 tokens. With a budget of 60000 it gave 59 parts in 9.4 s.

## Not measured

- Linux and x86-64 machines
- exports with linked sessions (`--include-agents`, `--include-ancestors`)
- real Antigravity sessions
- tokenizers other than `o200k_base`
