use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Take};
use std::ops::Range;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use ruzstd::decoding::StreamingDecoder;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::adapters;
use crate::model::Error;

const PARSER_DEPTH_LIMIT: usize = 127;
const BUFFER_SIZE: usize = 64 * 1024;
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

#[derive(Debug)]
pub struct Snapshot {
    pub compression: Option<&'static str>,
    pub bytes_read: u64,
    pub rows: Vec<Row>,
    pub dropped: Option<DroppedLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DroppedLine {
    pub line: u64,
    pub bytes: u64,
}

#[derive(Debug)]
pub struct Row {
    pub line: u64,
    pub value: Map<String, Value>,
    lossy_numbers: Vec<String>,
}

impl Row {
    pub fn loses_precision(&self, pointer: &str) -> bool {
        self.lossy_numbers.iter().any(|lossy| {
            lossy
                .strip_prefix(pointer)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }
}

pub fn read_source(path: &Path, allow_partial: bool) -> Result<Snapshot, Error> {
    read_source_with(path, allow_partial, || {})
}

pub(crate) fn read_source_with(
    path: &Path,
    allow_partial: bool,
    before_check: impl FnOnce(),
) -> Result<Snapshot, Error> {
    let is_file = fs::metadata(path).map_err(|_| unreadable())?.is_file();
    if !is_file {
        return Err(unreadable());
    }
    let file = File::open(path).map_err(|_| unreadable())?;
    let opened = file.metadata().map_err(|_| unreadable())?;
    let boundary = opened.len();

    let mut stored = StoredRange::buffered(&file, boundary);
    let mut head = Vec::new();
    stored
        .by_ref()
        .take(ZSTD_MAGIC.len() as u64)
        .read_to_end(&mut head)
        .map_err(|_| unreadable())?;
    let has_zstd_name = path.extension().is_some_and(|extension| extension == "zst");
    let is_zstd = has_zstd_name || head == ZSTD_MAGIC;

    let mut rows = RowReader::new(allow_partial);
    let mut source = head.chain(stored.by_ref());
    let text_read = if is_zstd {
        read_frames(&mut source, &mut rows)
    } else {
        rows.read(&mut source)
    };
    let rest_read = io::copy(&mut source, &mut io::sink());
    let stored = stored.into_inner();
    if stored.has_failed || rest_read.is_err() {
        return Err(unreadable());
    }
    if stored.bytes.limit() > 0 {
        return Err(changed());
    }

    before_check();

    if !range_is_unchanged(&file, boundary, stored.digest)? {
        return Err(changed());
    }
    let current = fs::metadata(path).map_err(|_| changed())?;
    if !is_same_file(&opened, &current) || current.len() < boundary {
        return Err(changed());
    }
    text_read.map_err(|_| damaged())?;
    let (rows, dropped) = rows.finish()?;
    Ok(Snapshot {
        compression: is_zstd.then_some("zstd"),
        bytes_read: boundary,
        rows,
        dropped,
    })
}

struct StoredRange<'a> {
    bytes: Take<&'a File>,
    digest: Sha256,
    has_failed: bool,
}

impl<'a> StoredRange<'a> {
    fn buffered(file: &'a File, boundary: u64) -> BufReader<Self> {
        let range = Self {
            bytes: file.take(boundary),
            digest: Sha256::new(),
            has_failed: false,
        };
        BufReader::with_capacity(BUFFER_SIZE, range)
    }
}

impl Read for StoredRange<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.bytes.read(buffer);
        match &read {
            Ok(count) => self.digest.update(&buffer[..*count]),
            Err(error) => self.has_failed |= error.kind() != ErrorKind::Interrupted,
        }
        read
    }
}

fn range_is_unchanged(mut file: &File, boundary: u64, expected: Sha256) -> Result<bool, Error> {
    file.seek(SeekFrom::Start(0)).map_err(|_| unreadable())?;
    let mut range = StoredRange::buffered(file, boundary);
    let is_read = io::copy(&mut range, &mut io::sink()).is_ok();
    Ok(is_read && range.into_inner().digest.finalize() == expected.finalize())
}

fn read_frames(stored: &mut impl BufRead, rows: &mut RowReader) -> io::Result<()> {
    while !stored.fill_buf()?.is_empty() {
        let mut frame = StreamingDecoder::new(&mut *stored).map_err(io::Error::other)?;
        rows.read(&mut BufReader::with_capacity(BUFFER_SIZE, &mut frame))?;
        let recorded = frame.decoder.get_checksum_from_data();
        if recorded.is_some() && recorded != frame.decoder.get_calculated_checksum() {
            return Err(io::Error::other("the frame checksum differs"));
        }
    }
    Ok(())
}

fn is_same_file(left: &Metadata, right: &Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

struct RowReader {
    allow_partial: bool,
    line: u64,
    pending: Vec<u8>,
    rows: Vec<Row>,
    dropped: Option<DroppedLine>,
    failure: Option<Error>,
}

impl RowReader {
    fn new(allow_partial: bool) -> Self {
        Self {
            allow_partial,
            line: 0,
            pending: Vec::new(),
            rows: Vec::new(),
            dropped: None,
            failure: None,
        }
    }

    fn read(&mut self, text: &mut impl BufRead) -> io::Result<()> {
        while self.failure.is_none() {
            if text.read_until(b'\n', &mut self.pending)? == 0 {
                return Ok(());
            }
            if self.pending.ends_with(b"\n") {
                self.end_line();
            }
        }
        io::copy(text, &mut io::sink())?;
        Ok(())
    }

    fn end_line(&mut self) {
        self.line += 1;
        match parse_row(&self.pending, self.line, self.allow_partial) {
            Ok(Some(row)) => self.rows.push(row),
            Ok(None) => {
                self.dropped = Some(DroppedLine {
                    line: self.line,
                    bytes: self.pending.len() as u64,
                });
            }
            Err(error) => self.failure = Some(error),
        }
        self.pending.clear();
    }

    fn finish(mut self) -> Result<(Vec<Row>, Option<DroppedLine>), Error> {
        if !self.pending.is_empty() {
            self.end_line();
        }
        if let Some(error) = self.failure {
            return Err(error);
        }
        if self.rows.is_empty() {
            return Err(Error::source("EMPTY_SOURCE", "the source has no record"));
        }
        Ok((self.rows, self.dropped))
    }
}

fn parse_row(raw: &[u8], line: u64, allow_partial: bool) -> Result<Option<Row>, Error> {
    let terminated = raw.ends_with(b"\n");
    let text = raw.strip_suffix(b"\n").unwrap_or(raw);
    let scan = scan_line(text);

    let Some(value) = parse_line(text, &scan) else {
        if scan.depth > PARSER_DEPTH_LIMIT && scan.closed {
            return Err(Error::document(
                "DEPTH_EXCEEDED",
                format!("line {line} is nested deeper than {PARSER_DEPTH_LIMIT} levels"),
            ));
        }
        if terminated {
            return Err(invalid_record(line));
        }
        if !allow_partial {
            return Err(Error::source(
                "PARTIAL_LAST_LINE",
                format!(
                    "line {line} is incomplete, {} bytes; --allow-partial drops it",
                    raw.len()
                ),
            ));
        }
        return Ok(None);
    };
    let Value::Object(mut value) = value else {
        return Err(invalid_record(line));
    };
    adapters::release_bodies(&mut value);
    Ok(Some(Row {
        line,
        value,
        lossy_numbers: scan.lossy.into_iter().map(|lossy| lossy.pointer).collect(),
    }))
}

fn parse_line(text: &[u8], scan: &LineScan) -> Option<Value> {
    if scan.lossy.iter().all(|lossy| !lossy.overflows) {
        return serde_json::from_slice(text).ok();
    }
    let mut finite = text.to_vec();
    for lossy in scan.lossy.iter().filter(|lossy| lossy.overflows) {
        finite[lossy.range.clone()].fill(b' ');
        finite[lossy.range.start] = b'0';
    }
    serde_json::from_slice(&finite).ok()
}

struct LineScan {
    depth: usize,
    closed: bool,
    lossy: Vec<LossyNumber>,
}

struct LossyNumber {
    pointer: String,
    range: Range<usize>,
    overflows: bool,
}

enum Container {
    Object {
        key: Range<usize>,
        expects_key: bool,
    },
    Array {
        index: usize,
    },
}

fn scan_line(text: &[u8]) -> LineScan {
    let mut open: Vec<Container> = Vec::new();
    let mut depth = 0;
    let mut lossy = Vec::new();
    let mut position = 0;
    while position < text.len() {
        let start = position;
        position += 1;
        match text[start] {
            b'"' => {
                position = string_end(text, position);
                if let Some(Container::Object {
                    key,
                    expects_key: true,
                }) = open.last_mut()
                {
                    *key = start..position;
                }
            }
            b'{' => open.push(Container::Object {
                key: 0..0,
                expects_key: true,
            }),
            b'[' => open.push(Container::Array { index: 0 }),
            b'}' | b']' => {
                open.pop();
            }
            b':' => {
                if let Some(Container::Object { expects_key, .. }) = open.last_mut() {
                    *expects_key = false;
                }
            }
            b',' => match open.last_mut() {
                Some(Container::Object { expects_key, .. }) => *expects_key = true,
                Some(Container::Array { index }) => *index += 1,
                None => {}
            },
            b'-' | b'0'..=b'9' => {
                while position < text.len()
                    && matches!(
                        text[position],
                        b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
                    )
                {
                    position += 1;
                }
                let token = std::str::from_utf8(&text[start..position]).unwrap_or_default();
                if !is_kept_exactly(token) {
                    lossy.push(LossyNumber {
                        pointer: pointer_of(text, &open),
                        range: start..position,
                        overflows: token.parse::<f64>().is_ok_and(f64::is_infinite),
                    });
                }
            }
            _ => {}
        }
        depth = depth.max(open.len());
    }
    LineScan {
        depth,
        closed: open.is_empty(),
        lossy,
    }
}

fn string_end(text: &[u8], mut position: usize) -> usize {
    while position < text.len() {
        match text[position] {
            b'"' => return position + 1,
            b'\\' => position += 2,
            _ => position += 1,
        }
    }
    text.len()
}

fn pointer_of(text: &[u8], open: &[Container]) -> String {
    let mut pointer = String::new();
    for container in open {
        pointer.push('/');
        match container {
            Container::Array { index } => pointer.push_str(&index.to_string()),
            Container::Object { key, .. } => {
                let key: String = serde_json::from_slice(&text[key.clone()]).unwrap_or_default();
                pointer.push_str(&key.replace('~', "~0").replace('/', "~1"));
            }
        }
    }
    pointer
}

fn is_kept_exactly(token: &str) -> bool {
    if token.parse::<i64>().is_ok() || token.parse::<u64>().is_ok() {
        return true;
    }
    let Ok(float) = token.parse::<f64>() else {
        return true;
    };
    float.is_finite() && decimal_value(token) == decimal_value(&format!("{float:e}"))
}

fn decimal_value(token: &str) -> Option<(bool, String, i64)> {
    let (negative, unsigned) = match token.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, token),
    };
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let significant = digits.trim_start_matches('0');
    let trimmed = significant.trim_end_matches('0');
    if trimmed.is_empty() {
        return Some((false, String::new(), 0));
    }
    let exponent = exponent.parse::<i64>().ok()?;
    let removed_zeros = (significant.len() - trimmed.len()) as i64;
    let scale = exponent
        .checked_sub(fraction.len() as i64)?
        .checked_add(removed_zeros)?;
    Some((negative, trimmed.to_owned(), scale))
}

fn unreadable() -> Error {
    Error::source(
        "SOURCE_UNREADABLE",
        "the source is not a readable regular file",
    )
}

fn damaged() -> Error {
    Error::source(
        "DAMAGED_COMPRESSION",
        "the zstd data is damaged or incomplete",
    )
}

fn changed() -> Error {
    Error::source("SOURCE_CHANGED", "the source changed while it was read")
}

pub(crate) fn invalid_record(line: u64) -> Error {
    Error::source(
        "INVALID_RECORD",
        format!("line {line} is not a valid record"),
    )
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use ruzstd::encoding::{CompressionLevel, compress_to_vec};

    use super::*;

    const TWO_ROWS: &[u8] = b"{\"a\":1}\n{\"a\":2}\n";

    fn source(bytes: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.jsonl");
        fs::write(&path, bytes).unwrap();
        (dir, path)
    }

    fn parse_lines(bytes: &[u8], allow_partial: bool) -> Result<Snapshot, Error> {
        let (_dir, path) = source(bytes);
        read_source(&path, allow_partial)
    }

    fn code(bytes: &[u8], allow_partial: bool) -> &'static str {
        parse_lines(bytes, allow_partial).unwrap_err().code
    }

    #[test]
    fn appended_bytes_are_ignored() {
        let (_dir, path) = source(TWO_ROWS);
        let snapshot = read_source_with(&path, false, || {
            let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
            file.write_all(b"{\"a\":3}\n{\"broken").unwrap();
        })
        .unwrap();
        assert_eq!(snapshot.rows.len(), 2);
        assert_eq!(snapshot.bytes_read, TWO_ROWS.len() as u64);
    }

    #[test]
    fn replaced_shrunk_edited_and_removed_sources_fail() {
        let (dir, path) = source(TWO_ROWS);
        let replace = || {
            let other = dir.path().join("other.jsonl");
            fs::write(&other, TWO_ROWS).unwrap();
            fs::rename(&other, &path).unwrap();
        };
        assert_eq!(
            read_source_with(&path, false, replace).unwrap_err().code,
            "SOURCE_CHANGED"
        );

        let shrink = || fs::write(&path, &TWO_ROWS[..8]).unwrap();
        assert_eq!(
            read_source_with(&path, false, shrink).unwrap_err().code,
            "SOURCE_CHANGED"
        );

        fs::write(&path, TWO_ROWS).unwrap();
        let edit = || fs::write(&path, b"{\"a\":1}\n{\"a\":9}\n").unwrap();
        assert_eq!(
            read_source_with(&path, true, edit).unwrap_err().code,
            "SOURCE_CHANGED"
        );

        let remove = || fs::remove_file(&path).unwrap();
        assert_eq!(
            read_source_with(&path, false, remove).unwrap_err().code,
            "SOURCE_CHANGED"
        );
    }

    #[test]
    fn a_line_error_does_not_hide_a_changed_or_damaged_source() {
        let broken = b"{\"a\":1}\n{\"a\"\n{\"a\":2}\n";
        let (_dir, path) = source(broken);
        let edit = || fs::write(&path, b"{\"a\":1}\n{\"a\"\n{\"a\":9}\n").unwrap();
        assert_eq!(
            read_source_with(&path, false, edit).unwrap_err().code,
            "SOURCE_CHANGED"
        );

        let frame = compress_to_vec(&broken[..], CompressionLevel::Fastest);
        assert_eq!(code(&frame, false), "INVALID_RECORD");
        let damaged = [&frame[..], b"rest"].concat();
        assert_eq!(code(&damaged, false), "DAMAGED_COMPRESSION");
        assert_eq!(
            code(&frame[..frame.len() - 1], false),
            "DAMAGED_COMPRESSION"
        );

        let (_dir, path) = source(&damaged);
        let edit = || fs::write(&path, vec![0; damaged.len()]).unwrap();
        assert_eq!(
            read_source_with(&path, false, edit).unwrap_err().code,
            "SOURCE_CHANGED"
        );
    }

    #[test]
    fn empty_broken_and_partial_lines_have_their_own_codes() {
        assert_eq!(code(b"", true), "EMPTY_SOURCE");
        assert_eq!(
            code(b"{\"a\":1}\n{\"a\"\n{\"a\":2}\n", true),
            "INVALID_RECORD"
        );
        assert_eq!(code(b"{\"a\":1}\n\n{\"a\":2}\n", true), "INVALID_RECORD");
        assert_eq!(code(b"{\"a\":1}\n[1]\n", true), "INVALID_RECORD");
        assert_eq!(code(b"{\"a\":1}\n{\"a\"", false), "PARTIAL_LAST_LINE");

        let error = parse_lines(b"{\"a\":1}\n{\"secret text\n{}\n", false).unwrap_err();
        assert_eq!(error.message, "line 2 is not a valid record");

        let partial = parse_lines(b"{\"a\":1}\n{\"a\"", true).unwrap();
        assert_eq!(partial.rows.len(), 1);
        assert_eq!(partial.dropped, Some(DroppedLine { line: 2, bytes: 4 }));

        let unterminated = parse_lines(b"{\"a\":1}\n{\"a\":2}", false).unwrap();
        assert_eq!(unterminated.rows.len(), 2);
        assert_eq!(unterminated.dropped, None);
    }

    #[test]
    fn a_source_that_is_not_a_regular_file_fails() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_source(dir.path(), false).unwrap_err().code,
            "SOURCE_UNREADABLE"
        );
        let missing = dir.path().join("missing");
        assert_eq!(
            read_source(&missing, false).unwrap_err().code,
            "SOURCE_UNREADABLE"
        );
    }

    #[test]
    fn lines_nested_above_the_parser_limit_fail() {
        let nested = |levels: usize| {
            let arrays = levels - 1;
            format!("{{\"a\":{}{}}}\n", "[".repeat(arrays), "]".repeat(arrays)).into_bytes()
        };
        assert!(parse_lines(&nested(PARSER_DEPTH_LIMIT), false).is_ok());
        assert_eq!(
            code(&nested(PARSER_DEPTH_LIMIT + 1), false),
            "DEPTH_EXCEEDED"
        );
    }

    #[test]
    fn numbers_are_judged_by_their_text() {
        let kept = [
            "0",
            "-0",
            "-0.0",
            "1.0",
            "1e3",
            "0.1",
            "1.50",
            "1e20",
            "100000000000000000000",
            "9223372036854775807",
            "-9223372036854775808",
            "18446744073709551615",
            "0.30000000000000004",
            "1.7976931348623157e308",
            "5e-324",
        ];
        for token in kept {
            assert!(is_kept_exactly(token), "{token}");
        }
        let lost = [
            "18446744073709551616",
            "-9223372036854775809",
            "12345678901234567890123",
            "0.12345678901234567890",
            "9007199254740993.0",
            "1e400",
            "1e-400",
        ];
        for token in lost {
            assert!(!is_kept_exactly(token), "{token}");
        }
    }

    #[test]
    fn lossy_numbers_are_located_by_pointer() {
        let line = br#"{"a\/b":[1,{"k":12345678901234567890123}],"s":"99999999999999999999999","z":-12e400}"#;
        let snapshot = parse_lines(line, false).unwrap();
        let row = &snapshot.rows[0];
        assert!(row.loses_precision("/a~1b"));
        assert!(row.loses_precision("/a~1b/1/k"));
        assert!(row.loses_precision("/z"));
        assert!(!row.loses_precision("/a~1b/0"));
        assert!(!row.loses_precision("/s"));
        assert!(!row.loses_precision("/a"));
    }
}
