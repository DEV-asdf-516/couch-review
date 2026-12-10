use std::fs;
use std::path::PathBuf;

use couch_handover::encode::{Format, encode_document};
use couch_handover::tokens::Tokenizer;
use serde::Deserialize;
use serde_json::{Value, json};
use toon_format::{DecodeOptions, Delimiter, EncodeOptions, Indent};

#[derive(Deserialize)]
struct Fixture {
    tests: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Case {
    name: String,
    input: Value,
    expected: Value,
    #[serde(default)]
    options: CaseOptions,
    #[serde(default)]
    should_error: bool,
    #[serde(rename = "minSpecVersion")]
    _min_spec_version: Option<String>,
    #[serde(rename = "specSection")]
    _spec_section: Option<String>,
    #[serde(rename = "note")]
    _note: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CaseOptions {
    strict: Option<bool>,
    delimiter: Option<String>,
    indent_size: Option<usize>,
}

impl CaseOptions {
    fn indent(&self) -> Indent {
        Indent::Spaces(self.indent_size.unwrap_or(2))
    }
}

fn cases(direction: &str, expected_files: usize) -> Vec<(String, Case)> {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/toon-spec")
        .join(direction);
    let mut files: Vec<PathBuf> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    assert_eq!(files.len(), expected_files);

    let mut cases = Vec::new();
    for file in files {
        let fixture: Fixture = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert!(!fixture.tests.is_empty());
        let stem = file.file_stem().unwrap().to_string_lossy().into_owned();
        for case in fixture.tests {
            cases.push((format!("{direction}/{stem}: {}", case.name), case));
        }
    }
    cases
}

#[test]
fn official_encode_fixtures_pass() {
    for (label, case) in cases("encode", 9) {
        let delimiter = match case.options.delimiter.as_deref() {
            None | Some(",") => Delimiter::Comma,
            Some("\t") => Delimiter::Tab,
            Some("|") => Delimiter::Pipe,
            Some(_) => panic!("{label}: unknown delimiter"),
        };
        let options = EncodeOptions::new()
            .with_delimiter(delimiter)
            .with_indent(case.options.indent());
        let encoded = toon_format::encode(&case.input, &options);
        if case.should_error {
            assert!(encoded.is_err(), "{label}");
        } else {
            assert_eq!(json!(encoded.unwrap()), case.expected, "{label}");
        }
    }
}

#[test]
fn official_decode_fixtures_pass() {
    for (label, case) in cases("decode", 14) {
        let options = DecodeOptions::new()
            .with_strict(case.options.strict.unwrap_or(true))
            .with_indent(case.options.indent());
        let decoded = toon_format::decode::<Value>(case.input.as_str().unwrap(), &options);
        if case.should_error {
            assert!(decoded.is_err(), "{label}");
        } else {
            let decoded = decoded.unwrap_or_else(|_| panic!("{label}: not decoded"));
            assert_eq!(decoded.to_string(), case.expected.to_string(), "{label}");
        }
    }
}

fn round_trip(document: &Value) -> Value {
    let bytes = encode_document(document.clone(), Format::Toon, Tokenizer::default())
        .unwrap()
        .bytes;
    assert!(bytes.ends_with(b"\n") && !bytes.ends_with(b"\n\n"));
    toon_format::decode_strict(std::str::from_utf8(&bytes).unwrap()).unwrap()
}

#[test]
fn documents_round_trip_exactly() {
    let control: String = (0u8..0x20).map(char::from).collect();
    let document = json!({
        "empty": {"object": {}, "array": [], "string": "", "nested": [[], {}, [{}]]},
        "": "empty key",
        "control": control,
        "text": ["\u{7f}\u{85}\u{2028}\u{feff}", " a ", "a\r\nb\n", "- x", "null", "1.0", "#c", "a: b, \"c\" | \\"],
        "unicode": "한국어 日本語 👩‍👩‍👧 e\u{301}",
        "key: with, \"marks\"\n": [1, "1", true, "true", null],
        "rows": [{"b": 1, "a": ""}, {"b": 2, "a": "x,y"}],
        "numbers": [i64::MIN, i64::MAX, u64::MAX, 0.1, 0.30000000000000004, 5e-324, f64::MAX, 1e20],
    });
    assert_eq!(round_trip(&document).to_string(), document.to_string());
}

#[test]
fn numbers_are_normalized_by_value() {
    let document = json!({
        "n": [1.0, -0.0, 1e3, 9223372036854775808.0, 1e19, -9223372036854775808.0, 1e20, 1.5]
    });
    let expected = json!({
        "n": [1, 0, 1000, 9223372036854775808u64, 10000000000000000000u64, i64::MIN, 1e20, 1.5]
    });
    assert_eq!(round_trip(&document), expected);
}

#[test]
fn json_output_is_the_same_document() {
    let document = json!({"b": [1.0, {"x": "a\r\n"}], "a": {}});
    let json_bytes = encode_document(document.clone(), Format::Json, Tokenizer::default())
        .unwrap()
        .bytes;
    assert!(json_bytes.ends_with(b"}\n"));
    let json: Value = serde_json::from_slice(&json_bytes).unwrap();
    assert_eq!(json.to_string(), round_trip(&document).to_string());
}

#[test]
fn nesting_above_the_library_limit_fails() {
    let nested = |levels: usize| (0..levels).fold(json!(1), |inner, _| json!({"a": inner}));
    let deepest = nested(LIMIT);
    assert_eq!(round_trip(&deepest), deepest);
    for format in [Format::Toon, Format::Json, Format::Auto] {
        let error = encode_document(nested(LIMIT + 1), format, Tokenizer::default()).unwrap_err();
        assert_eq!((error.code, error.exit_code), ("DEPTH_EXCEEDED", 6));
    }
}

const LIMIT: usize = 257;
