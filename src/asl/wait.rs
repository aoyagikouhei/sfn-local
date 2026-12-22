//! Wait ステートの定義の読み込み。対応するのは `Seconds` と `SecondsPath` だけで、`Timestamp`・`TimestampPath` は弾く。

use serde_json::{Map, Value};

use super::definition::{required_str, schema, unsupported};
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
    // 文言は Choice での実測（2026-12-22）と同じ形。Wait では未実測。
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
    let (Some(field), None) = (given.next(), given.next()) else {
        // この文言は未実測。
        return Err(schema(
            "a Wait state must have exactly one of 'Seconds', 'SecondsPath', 'Timestamp' and 'TimestampPath'",
            pointer,
        ));
    };
    match field {
        "Seconds" => seconds(&raw[field], &format!("{pointer}/{field}")).map(Wait::Seconds),
        "SecondsPath" => {
            let text = required_str(raw, field, pointer)?;
            let path = Path::parse(&text).map_err(|e| schema(&e, &format!("{pointer}/{field}")))?;
            // 本物が受け付けるかは未実測。
            if path.is_context() {
                return Err(unsupported(
                    "the context object in 'SecondsPath'",
                    &format!("{pointer}/{field}"),
                ));
            }
            Ok(Wait::SecondsPath { path, text })
        }
        _ => Err(unsupported(&format!("the field '{field}'"), pointer)),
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
        let exactly_one = "SCHEMA_VALIDATION_FAILED: a Wait state must have exactly one of";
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
            (json!({}), exactly_one),
            (json!({"Seconds": 1, "SecondsPath": "$.s"}), exactly_one),
            (json!({"Seconds": 1, "TimestampPath": "$.t"}), exactly_one),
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
                "SCHEMA_VALIDATION_FAILED: path must start with '$': s at /States/A/SecondsPath",
            ),
            (
                json!({"SecondsPath": "$$.State.RetryCount"}),
                "UNSUPPORTED_BY_SFN_LOCAL: the context object in 'SecondsPath'",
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
