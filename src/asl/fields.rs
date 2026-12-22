//! 定義のフィールドの読み方と、読み込みのエラーの文言。どのステートの読み込みも使う。

use serde_json::{Map, Value};

use super::path::{Path, validate_template};

const SCHEMA: &str = "SCHEMA_VALIDATION_FAILED";
const UNSUPPORTED: &str = "UNSUPPORTED_BY_SFN_LOCAL";

/// InputPath・OutputPath。無ければ `$`、`null` なら `None`（`{}` を渡す）。
pub(super) fn path(
    raw: &Map<String, Value>,
    field: &str,
    pointer: &str,
) -> Result<Option<Path>, String> {
    match raw.get(field) {
        None => Ok(Some(Path::parse("$").expect("$ は読める"))),
        Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Path::parse(text).map(Some).map_err(|e| {
            // 参照パスが要る ResultPath では、フィルタなどは未対応ではなく定義の誤り（ASL の仕様）。
            let prefix = if field == "ResultPath" {
                SCHEMA
            } else {
                prefix(&e)
            };
            format!("{prefix}: {e} at {pointer}/{field}")
        }),
        Some(_) => Err(schema(
            &format!("'{field}' must be a string or null"),
            pointer,
        )),
    }
}

pub(super) fn result_path(raw: &Map<String, Value>, pointer: &str) -> Result<Option<Path>, String> {
    let path = path(raw, "ResultPath", pointer)?;
    if let Some(path) = &path
        && (path.is_context() || !path.is_fields_only())
    {
        return Err(schema(
            "'ResultPath' must be a path of field names under '$'",
            pointer,
        ));
    }
    Ok(path)
}

pub(super) fn template(
    raw: &Map<String, Value>,
    field: &str,
    pointer: &str,
) -> Result<Option<Value>, String> {
    let Some(value) = raw.get(field) else {
        return Ok(None);
    };
    validate_template(value, &format!("{pointer}/{field}"))
        .map_err(|e| format!("{}: {e}", prefix(&e)))?;
    Ok(Some(value.clone()))
}

/// 本物では有効だが sfn-local が未対応の書き方と、壊れた書き方を分ける。
pub(super) fn prefix(error: &str) -> &'static str {
    if error.starts_with("intrinsic") || error.starts_with("unsupported") {
        UNSUPPORTED
    } else {
        SCHEMA
    }
}

pub(super) fn required_str(
    raw: &Map<String, Value>,
    field: &str,
    pointer: &str,
) -> Result<String, String> {
    optional_str(raw, field, pointer)?
        .ok_or_else(|| schema(&format!("the field '{field}' is required"), pointer))
}

pub(super) fn optional_str(
    raw: &Map<String, Value>,
    field: &str,
    pointer: &str,
) -> Result<Option<String>, String> {
    match raw.get(field) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(schema(&format!("'{field}' must be a string"), pointer)),
    }
}

pub(super) fn optional_u64(
    raw: &Map<String, Value>,
    field: &str,
    pointer: &str,
) -> Result<Option<u64>, String> {
    match raw.get(field) {
        None => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or_else(|| {
            schema(
                &format!("'{field}' must be a non-negative integer"),
                pointer,
            )
        }),
    }
}

pub(super) fn schema(message: &str, pointer: &str) -> String {
    let at = if pointer.is_empty() { "/" } else { pointer };
    format!("{SCHEMA}: {message} at {at}")
}

/// 本物は受け付けるが sfn-local がまだ実行できないもの。本物には無い前置き。
pub(super) fn unsupported(what: &str, pointer: &str) -> String {
    let at = if pointer.is_empty() { "/" } else { pointer };
    format!("{UNSUPPORTED}: {what} is not supported by sfn-local yet at {at}")
}
