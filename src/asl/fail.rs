//! Fail ステート。`Error`・`Cause` は直書きか、入力から読む `ErrorPath`・`CausePath`（参照パスか組み込み関数）。

use serde_json::{Map, Value};

use super::fields::{optional_str, prefix, schema};
use super::intrinsic::JsonToString;
use super::path::{Path, not_found};
use super::reason::Reason;

#[derive(Debug, Clone)]
pub struct Fail {
    error: Option<Text>,
    cause: Option<Text>,
}

#[derive(Debug, Clone)]
enum Text {
    Literal(String),
    /// 2 つ目は定義のフィールド名。実行時エラーの文言に出す。
    Path(Path, &'static str),
    JsonToString(JsonToString),
}

pub(super) fn parse_fail(raw: &Map<String, Value>, pointer: &str) -> Result<Fail, String> {
    Ok(Fail {
        error: text(raw, "Error", "ErrorPath", pointer)?,
        cause: text(raw, "Cause", "CausePath", pointer)?,
    })
}

fn text(
    raw: &Map<String, Value>,
    literal: &str,
    path: &'static str,
    pointer: &str,
) -> Result<Option<Text>, String> {
    match (
        optional_str(raw, literal, pointer)?,
        optional_str(raw, path, pointer)?,
    ) {
        // 同時に書けないのは ASL の仕様。文言は未実測。
        (Some(_), Some(_)) => Err(schema(
            &format!("'{literal}' and '{path}' must not be used together"),
            pointer,
        )),
        (Some(text), None) => Ok(Some(Text::Literal(text))),
        (None, Some(text)) => {
            let parsed = if text.starts_with("States.") {
                JsonToString::parse(&text).map(Text::JsonToString)
            } else {
                Path::parse(&text).map(|parsed| Text::Path(parsed, path))
            };
            parsed
                .map(Some)
                .map_err(|e| format!("{}: {e} at {pointer}/{path}", prefix(&e)))
        }
        (None, None) => Ok(None),
    }
}

impl Fail {
    /// `Error` と `Cause` の値。どちらも読めなければ `ErrorPath` の方のエラーになる（2026-12-22 実測）。
    pub fn evaluate(
        &self,
        input: &Value,
        context: &Value,
    ) -> Result<(Option<String>, Option<String>), Reason> {
        let evaluate = |text: &Option<Text>| {
            text.as_ref()
                .map(|text| text.evaluate(input, context))
                .transpose()
        };
        let mut error = evaluate(&self.error)?;
        // `ErrorPath` の先が空文字列なら DescribeExecution に error が出ない（2026-12-22 実測）。`Error: ""` の直書きは未実測。
        if matches!(self.error, Some(Text::Path(..))) {
            error = error.filter(|error| !error.is_empty());
        }
        Ok((error, evaluate(&self.cause)?))
    }
}

impl Text {
    /// 文言は 2026-12-22 実測。配列の範囲の外の添字は未実測で、「無い」とみなした。
    fn evaluate(&self, input: &Value, context: &Value) -> Result<String, Reason> {
        match self {
            Self::Literal(text) => Ok(text.clone()),
            Self::JsonToString(function) => function.evaluate(input, context),
            Self::Path(path, field) => match path.find(input, context) {
                Some(Value::String(text)) => Ok(text.clone()),
                Some(other) => Err(Reason::quoting(other, |other| {
                    format!(
                        "The value referenced by {field} must be a string, but the value was: {other}"
                    )
                })),
                None => Err(not_found(path.text(), field, input, context)),
            },
        }
    }
}
