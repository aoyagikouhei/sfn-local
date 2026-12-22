//! Wait ステートの定義の読み込み。対応するのは `Seconds` と `SecondsPath` だけで、`Timestamp`・`TimestampPath` は弾く。

use serde_json::{Map, Value};

use super::fields::{required_str, schema, unsupported};
use super::path::Path;

/// `Seconds` の直書きの上限。`SecondsPath` の値には掛からない（2026-12-22 実測）。
const MAX_SECONDS: u64 = 99_999_999;

#[derive(Debug, Clone)]
pub enum Wait {
    Seconds(u64),
    /// `text` は定義に書かれたパス。実行時エラーの文言に出す。
    SecondsPath {
        path: Path,
        text: String,
    },
}

pub(super) fn parse_wait(raw: &Map<String, Value>, pointer: &str) -> Result<Wait, String> {
    // 文言は 2026-12-22 実測（Wait で測ったのは `Retry` と `Parameters`）。
    for field in [
        "Parameters",
        "ResultSelector",
        "Result",
        "ResultPath",
        "Retry",
        "Catch",
    ] {
        if raw.contains_key(field) {
            return Err(schema(
                &format!("Field '{field}' is not supported"),
                pointer,
            ));
        }
    }

    let mut given = ["Seconds", "SecondsPath", "Timestamp", "TimestampPath"]
        .into_iter()
        .filter(|field| raw.contains_key(*field));
    // 文言は 2026-12-22 実測（「2 つ以上」で測ったのは 2 つ）。
    let field = match (given.next(), given.next()) {
        (Some(field), None) => field,
        (first, _) => {
            let count = match first {
                Some(_) => "There should only be one of",
                None => "This object should have only one of",
            };
            let fields = "[SecondsPath, Seconds, TimestampPath, Timestamp]";
            let message = format!("{count} the following fields: {fields}");
            return Err(schema(&message, pointer));
        }
    };
    match field {
        "Seconds" => seconds(&raw[field], &format!("{pointer}/{field}")).map(Wait::Seconds),
        "SecondsPath" => {
            let text = required_str(raw, field, pointer)?;
            let pointer = format!("{pointer}/{field}");
            if let Some(reason) = not_reference_path(&text) {
                return Err(schema(reason, &pointer));
            }
            let path = Path::parse(&text).map_err(|e| schema(&e, &pointer))?;
            Ok(Wait::SecondsPath { path, text })
        }
        // `TimestampPath` で測ったのは `$$` だけ。ほかの誤りは、正しいパスと同じく未対応として弾く。
        "TimestampPath" if raw[field].as_str().is_some_and(|t| t.starts_with("$$")) => {
            Err(schema(CONTEXT_PATH, &format!("{pointer}/{field}")))
        }
        _ => Err(unsupported(&format!("the field '{field}'"), pointer)),
    }
}

const CONTEXT_PATH: &str =
    "Value is not a Reference Path: Initial '$' must be followed by '.' or '['";

/// 参照パスでない理由のうち、文言を実測した形（2026-12-22。`$$...`・`s`・`$.a[*]`）。ほかの形は未実測で `None`。
fn not_reference_path(text: &str) -> Option<&'static str> {
    if text.starts_with("$$") {
        Some(CONTEXT_PATH)
    } else if !text.starts_with('$') {
        Some("Value is not a Reference Path: Reference path didn't start with '$'")
    } else if text
        .split_once("[*]")
        .is_some_and(|(head, _)| Path::parse(head).is_ok())
    {
        Some("Value is not a Reference Path: '[' must be followed by ' or '['")
    } else {
        None
    }
}

/// 文言は 2026-12-22 実測。
fn seconds(value: &Value, pointer: &str) -> Result<u64, String> {
    match (value.as_u64(), value.as_i64()) {
        (Some(seconds), _) if seconds <= MAX_SECONDS => Ok(seconds),
        (Some(_), _) => Err(schema(&format!("Maximum value is {MAX_SECONDS}"), pointer)),
        (None, Some(_)) => Err(schema("Minimum value is 0", pointer)),
        (None, None) => Err(schema("Expected value of type Integer", pointer)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(raw: Value) -> Result<Wait, String> {
        parse_wait(raw.as_object().unwrap(), "/States/A")
    }

    #[test]
    fn 直書きの秒数は上限まで読む() {
        for expected in [0, MAX_SECONDS] {
            let wait = parse(json!({"Seconds": expected})).unwrap();
            assert!(matches!(wait, Wait::Seconds(seconds) if seconds == expected));
        }
    }

    #[test]
    fn 読めない指定は読み込みで弾く() {
        // 待ちの指定の数と、参照パスでないときの文言は 2026-12-22 実測。
        let several = "SCHEMA_VALIDATION_FAILED: There should only be one of the following fields: [SecondsPath, Seconds, TimestampPath, Timestamp] at /States/A";
        let cases = [
            (
                json!({"Seconds": -1}),
                "SCHEMA_VALIDATION_FAILED: Minimum value is 0 at /States/A/Seconds",
            ),
            (
                json!({"Seconds": 100_000_000}),
                "SCHEMA_VALIDATION_FAILED: Maximum value is 99999999 at /States/A/Seconds",
            ),
            (
                json!({"Seconds": 1.5}),
                "SCHEMA_VALIDATION_FAILED: Expected value of type Integer at /States/A/Seconds",
            ),
            (
                json!({"Seconds": "1"}),
                "SCHEMA_VALIDATION_FAILED: Expected value of type Integer at /States/A/Seconds",
            ),
            (
                json!({}),
                "SCHEMA_VALIDATION_FAILED: This object should have only one of the following fields: [SecondsPath, Seconds, TimestampPath, Timestamp] at /States/A",
            ),
            (json!({"Seconds": 1, "SecondsPath": "$.s"}), several),
            (json!({"Seconds": 1, "TimestampPath": "$.t"}), several),
            (
                json!({"Timestamp": "2026-12-22T00:00:00Z"}),
                "UNSUPPORTED_BY_SFN_LOCAL: the field 'Timestamp'",
            ),
            (
                json!({"TimestampPath": "$.t"}),
                "UNSUPPORTED_BY_SFN_LOCAL: the field 'TimestampPath'",
            ),
            (
                json!({"SecondsPath": 1}),
                "SCHEMA_VALIDATION_FAILED: 'SecondsPath' must be a string",
            ),
            (
                json!({"SecondsPath": "s"}),
                "SCHEMA_VALIDATION_FAILED: Value is not a Reference Path: Reference path didn't start with '$' at /States/A/SecondsPath",
            ),
            (
                json!({"SecondsPath": "$$.State.RetryCount"}),
                "SCHEMA_VALIDATION_FAILED: Value is not a Reference Path: Initial '$' must be followed by '.' or '[' at /States/A/SecondsPath",
            ),
            (
                json!({"TimestampPath": "$$.Execution.StartTime"}),
                "SCHEMA_VALIDATION_FAILED: Value is not a Reference Path: Initial '$' must be followed by '.' or '[' at /States/A/TimestampPath",
            ),
            (
                json!({"SecondsPath": "$.a[*]"}),
                "SCHEMA_VALIDATION_FAILED: Value is not a Reference Path: '[' must be followed by ' or '[' at /States/A/SecondsPath",
            ),
            // ほかの読めないパスの文言は未実測で、sfn-local の文言のまま。
            (
                json!({"SecondsPath": "$..a[*]"}),
                "SCHEMA_VALIDATION_FAILED: unsupported path",
            ),
        ];
        for (raw, expected) in cases {
            let error = parse(raw.clone()).unwrap_err();
            assert!(error.starts_with(expected), "{raw}: {error}");
        }
        for field in [
            "Parameters",
            "ResultSelector",
            "Result",
            "ResultPath",
            "Retry",
            "Catch",
        ] {
            let error = parse(json!({"Seconds": 1, field: null})).unwrap_err();
            assert_eq!(
                error,
                format!("SCHEMA_VALIDATION_FAILED: Field '{field}' is not supported at /States/A")
            );
        }
    }
}
