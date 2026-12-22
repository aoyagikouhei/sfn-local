//! 組み込み関数。対応するのは、参照パスを 1 つ取る `States.JsonToString` だけ。ほかの関数と引数は読み込みで弾く。

use std::io;

use serde::Serialize;
use serde_json::Value;
use serde_json::ser::{CharEscape, Formatter, Serializer};

use super::path::Path;
use super::reason::Reason;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct JsonToString {
    /// 定義に書かれた式の全体。実行時エラーの文言に出す。
    text: String,
    path: Path,
}

impl JsonToString {
    /// `text` は `States.` で始まる式。
    pub(super) fn parse(text: &str) -> Result<Self, String> {
        let Some(rest) = text.strip_prefix("States.JsonToString(") else {
            return Err(format!(
                "intrinsic functions other than States.JsonToString are not supported by sfn-local yet: {text}"
            ));
        };
        let argument = rest
            .strip_suffix(')')
            .ok_or_else(|| format!("unterminated intrinsic function: {text}"))?
            // 本物が引数の前後の空白を許すかは未実測。
            .trim();
        // `['…']` の外の記号は、2 つ目の引数や余分な括弧。フィールド名の一部と読むと、黙って「無い」になる。
        let is_one_path = argument.starts_with('$')
            && !argument
                .split('\'')
                .step_by(2)
                .any(|part| part.contains([',', ')', ' ']));
        if !is_one_path {
            return Err(format!(
                "unsupported argument (sfn-local supports only one reference path in States.JsonToString): {text}"
            ));
        }
        Ok(Self {
            text: text.to_string(),
            path: Path::parse(argument)?,
        })
    }

    /// パスが無いときの文言は 2026-12-22 実測。配列の範囲の外の添字は未実測で、「無い」とみなした。
    pub(super) fn evaluate(&self, input: &Value, context: &Value) -> Result<String, Reason> {
        match self.path.find(input, context) {
            Some(value) => Ok(json_to_string(value)),
            None => {
                let (text, path) = (&self.text, self.path.text());
                Err(Reason::quoting(self.path.root(input, context), |root| {
                    format!(
                        "The function '{text}' had the following error: The JsonPath argument for the field '{path}' could not be found in the input '{root}'"
                    )
                }))
            }
        }
    }
}

/// 空白は入れず、キーは入力の順のまま（2026-12-22 実測）。数の書き方は本物と違うものがある（docs/caveats.md）。
fn json_to_string(value: &Value) -> String {
    let mut out = Vec::new();
    value
        .serialize(&mut Serializer::with_formatter(&mut out, UpperHex))
        .expect("Value は必ず書ける");
    String::from_utf8(out).expect("serde_json は UTF-8 で書く")
}

/// 制御文字を、本物と同じ大文字の 16 進（`\u001B`）で書く（2026-12-22 実測）。`serde_json` の既定は小文字。
struct UpperHex;

impl Formatter for UpperHex {
    fn write_char_escape<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        char_escape: CharEscape,
    ) -> io::Result<()> {
        match char_escape {
            CharEscape::AsciiControl(byte) => write!(writer, "\\u{byte:04X}"),
            other => serde_json::ser::CompactFormatter.write_char_escape(writer, other),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn evaluate(text: &str, input: &str) -> Result<String, String> {
        let input = serde_json::from_str(input).unwrap();
        JsonToString::parse(text)?
            .evaluate(&input, &json!({"c": 1}))
            .map_err(Reason::into_text)
    }

    /// 2026-12-22 実測。
    #[test]
    fn json_の書き方は本物に合わせる() {
        for json in [
            r#"{"b":1,"a":2,"10":3,"9":4,"B":5,"あ":6}"#,
            r#"{"z":[1,{"y":[],"x":{}},null,true,false],"a":{"d":1,"c":2}}"#,
            r#"[1,1.0,1.1,-0.0,12345678901,9007199254740993]"#,
            "\"あé😀\u{2028}\u{2029}\u{a0}\u{7f}\u{80}\u{feff}\"",
            r#""q\" bs\\ sl/ nl\n cr\r tab\t bs\b ff\f nul\u0000 one\u0001 esc\u001B""#,
            r#""<a href='x'>&amp;</a>""#,
            r#"{"a\"b":1,"é\n":2}"#,
            r#""s""#,
            "null",
            "{}",
            "[]",
            r#""""#,
        ] {
            assert_eq!(evaluate("States.JsonToString($)", json).unwrap(), json);
        }
    }

    #[test]
    fn 引数のパスを読む() {
        let input = r#"{"a": {"b, (c) ": [7]}}"#;
        for (text, expected) in [
            ("States.JsonToString($.a['b, (c) '][0])", "7"),
            ("States.JsonToString( $.a['b, (c) '] )", "[7]"),
            ("States.JsonToString($$.c)", "1"),
        ] {
            assert_eq!(evaluate(text, input).unwrap(), expected, "{text}");
        }
    }

    #[test]
    fn 無いパスの文言() {
        // 範囲の外の添字も「無い」とみなす（未実測）。
        for (path, root) in [
            ("$.v", r#"{"a":[]}"#),
            ("$.a[0]", r#"{"a":[]}"#),
            ("$$.v", r#"{"c":1}"#),
        ] {
            let text = format!("States.JsonToString({path})");
            assert_eq!(
                evaluate(&text, r#"{"a": []}"#).unwrap_err(),
                format!(
                    "The function '{text}' had the following error: The JsonPath argument for the field '{path}' could not be found in the input '{root}'"
                )
            );
        }
    }

    #[test]
    fn 対応しない関数と引数を断る() {
        for (text, expected) in [
            ("States.Format('{}', $.x)", "intrinsic functions other than"),
            ("States.JsonToString", "intrinsic functions other than"),
            (
                "States.JsonToString ($.a)",
                "intrinsic functions other than",
            ),
            ("States.JsonToString()", "unsupported argument"),
            ("States.JsonToString('a')", "unsupported argument"),
            ("States.JsonToString(1)", "unsupported argument"),
            ("States.JsonToString(null)", "unsupported argument"),
            ("States.JsonToString(States.UUID())", "unsupported argument"),
            ("States.JsonToString($.a, $.b)", "unsupported argument"),
            ("States.JsonToString($.a,$['b'])", "unsupported argument"),
            ("States.JsonToString($.a))", "unsupported argument"),
            ("States.JsonToString($.r[?(@.s=='x')])", "unsupported"),
            ("States.JsonToString($.a[*])", "unsupported path"),
            ("States.JsonToString($.a", "unterminated intrinsic function"),
            (
                "States.JsonToString($.a) ",
                "unterminated intrinsic function",
            ),
        ] {
            let error = JsonToString::parse(text).unwrap_err();
            assert!(error.starts_with(expected), "{text}: {error}");
        }
    }
}
