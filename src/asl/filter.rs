//! JSONPath のフィルタ。対応するのは、パスの最後に置いた `[?(@.field=='value')]` だけ。
//! 使えるのは Parameters・ResultSelector のテンプレートの中だけ。`Path` とは別の型にし、ほかの場所には渡せないようにする。
//! 本物は InputPath・OutputPath でも通し、参照パスが要る Variable では断る（2026-12-22 実測）。

use serde_json::Value;

use super::path::Path;
use super::reason::Reason;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    /// フィルタを掛ける値。`text` はフィルタも含むパスの全体。
    base: Path,
    /// `@` から順にたどるフィールド名（1 個以上）。
    fields: Vec<String>,
    expected: String,
}

impl Filter {
    /// `filter` は、`base` に続く `[?` から後ろ。`text` はエラーに出すパスの全体。
    pub(super) fn parse(base: Path, filter: &str, text: &str) -> Result<Self, String> {
        let Some((fields, expected)) = condition(filter) else {
            return Err(if is_closed(filter) {
                format!(
                    "unsupported filter (sfn-local supports only [?(@.field=='value')] at the end of the path): {text}"
                )
            } else {
                format!("unterminated filter in path: {text}")
            });
        };
        Ok(Self {
            base,
            fields,
            expected,
        })
    }

    /// 一致した要素を元の順の配列で返す。以下は 2026-12-22 実測。
    /// - 1 件でも配列、一致が無ければ空の配列。掛ける値が無いときも空の配列。
    /// - object は、それ自身を 1 個の要素として調べる。
    /// - 配列でも object でもない値と、手前のパスがたどれない値で切れたときは `None`
    ///   （呼び出し側が「見つからない」の実行時エラーにする）。後者の実測は `null` と文字列だけ
    ///   （`Path::breaks_at_wrong_type`）。
    pub(super) fn select(&self, input: &Value, context: &Value) -> Result<Option<Value>, Reason> {
        let items = match self.base.find(input, context) {
            None if self.base.breaks_at_wrong_type(input, context) => return Ok(None),
            None => &[],
            Some(Value::Array(items)) => items.as_slice(),
            Some(object @ Value::Object(_)) => std::slice::from_ref(object),
            Some(_) => return Ok(None),
        };
        let mut found = Vec::new();
        for item in items {
            if self.matches(item)? {
                found.push(item.clone());
            }
        }
        Ok(Some(Value::Array(found)))
    }

    /// 数値との比較だけが、ほかに一致する要素があっても全体のエラーになる。フィールドの無い要素と、
    /// 値が `null`・真偽値・object・配列の要素は一致しないだけ（2026-12-22 実測）。
    fn matches(&self, item: &Value) -> Result<bool, Reason> {
        let value = self
            .fields
            .iter()
            .try_fold(item, |current, name| current.get(name));
        match value {
            Some(Value::String(value)) => Ok(*value == self.expected),
            Some(Value::Number(_)) => Err(format!(
                "Invalid comparison between different data types: {}",
                self.base.text()
            )
            .into()),
            _ => Ok(false),
        }
    }
}

/// `[?(@.a.b=='value')]` の形だけを読む。ほかの形は `None`（後ろに何か続くものも）。
fn condition(filter: &str) -> Option<(Vec<String>, String)> {
    let mut rest = filter.strip_prefix("[?(")?.trim_start().strip_prefix('@')?;
    let mut fields = Vec::new();
    loop {
        let (name, after) = if let Some(after) = rest.strip_prefix("['") {
            after.split_once("']")?
        } else if let Some(after) = rest.strip_prefix('.') {
            let end = after
                .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-')))
                .unwrap_or(after.len());
            after.split_at(end)
        } else {
            break;
        };
        // `'` を含むのは `['a','b']` のような別の書き方。1 つの名前と読むと、黙って 0 件になる。
        if name.is_empty() || name.contains(['\'', '\\']) {
            return None;
        }
        fields.push(name.to_string());
        rest = after;
    }
    if fields.is_empty() {
        return None;
    }
    let literal = rest
        .trim_start()
        .strip_prefix("==")?
        .trim_start()
        .strip_prefix('\'')?;
    let (expected, rest) = literal.split_once('\'')?;
    // エスケープの扱いは本物では未実測なので、`\` を含む文字列は読まない。
    if expected.contains('\\') || rest.trim_start() != ")]" {
        return None;
    }
    Some((fields, expected.to_string()))
}

/// 引用符の外で、最初の `[` が閉じているか（未対応の書き方と、壊れた書き方を分ける）。
fn is_closed(filter: &str) -> bool {
    let mut depth = 0;
    let mut quote = None;
    let mut chars = filter.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(_), '\\') => {
                chars.next();
            }
            (Some(open), _) if c == open => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '[') => depth += 1,
            (None, ']') => {
                depth -= 1;
                if depth == 0 {
                    return true;
                }
            }
            (None, _) => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::path::TemplateValue;
    use super::*;

    fn select(text: &str, input: &Value) -> Result<Option<Value>, Reason> {
        TemplateValue::parse(text)?.evaluate(input, &json!({"Execution": {"Input": input}}))
    }

    #[test]
    fn 文字列が等しいフィールドを持つ要素だけを選ぶ() {
        let input = json!({"r": [
            {"s": "x", "n": 1},
            {"s": "X"},
            {"t": "x"},
            "x",
            1,
            null,
            ["x"],
            {"s": "x", "n": 2}
        ]});
        assert_eq!(
            select("$.r[?(@.s=='x')]", &input).unwrap(),
            Some(json!([{"s": "x", "n": 1}, {"s": "x", "n": 2}]))
        );
    }

    #[test]
    fn 数値との比較は_一致する要素が前後にあってもエラーにする() {
        for results in [
            json!([{"s": 1}]),
            json!([{"s": 1}, {"s": "x"}]),
            json!([{"s": "x"}, {"s": 1.5}]),
            json!({"s": 1}),
        ] {
            assert_eq!(
                select("$.r[?(@.s=='x')]", &json!({"r": results}))
                    .unwrap_err()
                    .text(),
                "Invalid comparison between different data types: $.r[?(@.s=='x')]"
            );
        }
    }

    #[test]
    fn 数値でも文字列でもない値は一致しないだけ() {
        for value in [
            json!(null),
            json!(true),
            json!(["x"]),
            json!({"k": 1}),
            json!({"s": "x"}),
        ] {
            let input = json!({"r": [{"s": value}, {"s": "x"}]});
            assert_eq!(
                select("$.r[?(@.s=='x')]", &input).unwrap(),
                Some(json!([{"s": "x"}])),
                "{input}"
            );
        }
    }

    #[test]
    fn 読める書き方() {
        let input = json!([[{"a b": {"c-d_1": "v"}, "状態": "失敗", "e": "", "p": ")]=='&&||.*"}]]);
        for text in [
            "$[0][?(@['a b'].c-d_1=='v')]",
            "$[0][?( @['a b']['c-d_1']  ==  'v' )]",
            "$[0][?(@.状態=='失敗')]",
            "$[0][?(@.e=='')]",
            "$$.Execution.Input[0][?(@.e=='')]",
        ] {
            assert_eq!(
                select(text, &input).unwrap().as_ref(),
                Some(&input[0]),
                "{text}"
            );
        }
        // 値の中の記号は、フィルタの区切りと読まない。
        let input = json!({"[?(": [{"p": ")]==&&||.*\"["}]});
        assert_eq!(
            select("$['[?('][?(@.p==')]==&&||.*\"[')]", &input)
                .unwrap()
                .as_ref(),
            Some(&input["[?("])
        );
    }

    #[test]
    fn 未対応の書き方と壊れた書き方を断る() {
        for text in [
            "$.a[?(@.s!='x')]",
            "$.a[?(@.s>'x')]",
            "$.a[?(@.s==='x')]",
            "$.a[?(@.s=~'x')]",
            "$.a[?(@.s==1)]",
            "$.a[?(@.s==true)]",
            "$.a[?(@.s==\"it's\")]",
            "$.a[?(@.s=='it\\'s')]",
            "$.a[?(@.s==@.t)]",
            "$.a[?('x'==@.s)]",
            "$.a[?(@.s=='x' && @.t=='y')]",
            "$.a[?(@.s=='x'||@.t=='y')]",
            "$.a[?(!(@.s=='x'))]",
            "$.a[?(@.s)]",
            "$.a[?(@=='x')]",
            "$.a[?($.s=='x')]",
            "$.a[?(@..s=='x')]",
            "$.a[?(@.*=='x')]",
            "$.a[?(@.s[0]=='x')]",
            "$.a[?(@['s','t']=='x')]",
            "$.a[?(@.s.length()=='x')]",
            "$.a[?@.s=='x']",
            "$.a[?(@.s=='x')].b",
            "$.a[?(@.s=='x')][0]",
            "$.a[?(@.s=='x')][?(@.t=='y')]",
        ] {
            let error = TemplateValue::parse(text).unwrap_err();
            assert!(error.starts_with("unsupported filter"), "{text}: {error}");
        }
        for text in ["$.a[?", "$.a[?(@.s=='x')", "$.a[?(@.s=='x)]"] {
            let error = TemplateValue::parse(text).unwrap_err();
            assert!(error.starts_with("unterminated filter"), "{text}: {error}");
        }
    }

    #[test]
    fn 配列でない値は種類で扱いが違う() {
        let text = "$.r[?(@.s=='x')]";
        assert_eq!(select(text, &json!({})).unwrap(), Some(json!([])));
        assert_eq!(
            select(text, &json!({"r": {"s": "x"}})).unwrap(),
            Some(json!([{"s": "x"}]))
        );
        for value in [json!(null), json!("x"), json!(1), json!(true)] {
            assert_eq!(select(text, &json!({"r": value})).unwrap(), None);
        }
    }

    #[test]
    fn 手前のパスは_無ければ空の配列_たどれない値で切れたら見つからない() {
        let empty = Some(json!([]));
        for (text, input, expected) in [
            // 2026-12-22 実測。
            ("$.a.b[?(@.s=='x')]", json!({}), &empty),
            ("$.a.b[?(@.s=='x')]", json!({"a": null}), &None),
            ("$.a.b[?(@.s=='x')]", json!({"a": "s"}), &None),
            // ここから下は未実測。
            ("$.a.b[?(@.s=='x')]", json!({"a": {}}), &empty),
            ("$.a.b[?(@.s=='x')]", json!({"a": 1}), &None),
            ("$.a.b[?(@.s=='x')]", json!({"a": true}), &None),
            ("$.a.b[?(@.s=='x')]", json!({"a": [{"b": []}]}), &None),
            ("$.a.b.c[?(@.s=='x')]", json!({"a": {"b": null}}), &None),
            ("$.a[0][?(@.s=='x')]", json!({}), &empty),
            ("$.a[0][?(@.s=='x')]", json!({"a": []}), &empty),
            ("$.a[0][?(@.s=='x')]", json!({"a": {}}), &None),
            ("$.a[0].b[?(@.s=='x')]", json!({"a": [null]}), &None),
            (
                "$$.Execution.Input.a.b[?(@.s=='x')]",
                json!({"a": null}),
                &None,
            ),
        ] {
            assert_eq!(&select(text, &input).unwrap(), expected, "{text} {input}");
        }
    }
}
