//! Wait ステート。秒数を決めて待つ。

use std::time::Duration;

use serde_json::Value;

use crate::asl::path::Path;
use crate::asl::wait::Wait;

use super::Failure;

/// Wait ステートが待つのはここだけ。
pub(super) async fn run_wait(wait: &Wait, input: &Value) -> Result<(), Failure> {
    let seconds = match wait {
        Wait::Seconds(seconds) => *seconds,
        Wait::SecondsPath { path, text } => {
            seconds_at(path, text, input).map_err(Failure::runtime)?
        }
    };
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    Ok(())
}

/// `SecondsPath` の先の秒数。i64 の整数か、そう読める文字列だけを通す（`1.0` は通らない）。上限は無い。
/// 2026-12-22 実測。本物の Cause はこの前にステート名とイベント ID の前置きが付く（sfn-local は付けない）。
fn seconds_at(path: &Path, text: &str, input: &Value) -> Result<u64, String> {
    // `$$` のパスは読み込みで弾いてある。
    let value = path.find(input, &Value::Null).ok_or_else(|| {
        format!("The SecondsPath parameter does not reference an input value: {text}")
    })?;
    let (seconds, shown) = match value {
        Value::String(string) => (string.parse::<i64>().ok(), string.clone()),
        other => (other.as_i64(), other.to_string()),
    };
    let seconds = seconds.ok_or_else(|| {
        format!("The SecondsPath parameter cannot be parsed as a long value: {text} == {shown}")
    })?;
    u64::try_from(seconds).map_err(|_| {
        format!("The SecondsPath parameter references a negative value: {text} == {shown}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 秒数の解決は実測のとおり() {
        let path = Path::parse("$.s").unwrap();
        let get = |input: &str| seconds_at(&path, "$.s", &serde_json::from_str(input).unwrap());

        for (input, expected) in [
            (r#"{"s": 0}"#, 0),
            (r#"{"s": 1}"#, 1),
            (r#"{"s": "1"}"#, 1),
            (r#"{"s": 100000000}"#, 100_000_000),
        ] {
            assert_eq!(get(input), Ok(expected), "{input}");
        }

        assert_eq!(
            get(r#"{"x": 1}"#).unwrap_err(),
            "The SecondsPath parameter does not reference an input value: $.s"
        );
        assert_eq!(
            get(r#"{"s": -1}"#).unwrap_err(),
            "The SecondsPath parameter references a negative value: $.s == -1"
        );
        for (value, shown) in [
            ("null", "null"),
            (r#""abc""#, "abc"),
            ("1.5", "1.5"),
            ("1.0", "1.0"),
            ("1e0", "1.0"),
            ("true", "true"),
            ("[1]", "[1]"),
            // 本物の表示は 100000000000000000000。serde_json が浮動小数として読むので違う。
            ("100000000000000000000", "1e+20"),
        ] {
            assert_eq!(
                get(&format!(r#"{{"s": {value}}}"#)).unwrap_err(),
                format!(
                    "The SecondsPath parameter cannot be parsed as a long value: $.s == {shown}"
                )
            );
        }
    }
}
