//! JSONPath のフィルタ。対応するのは、パスの最後に置いた `[?(@.field=='value')]` だけ。
//! 使えるのは Parameters・ResultSelector のテンプレートの中だけ。`Path` とは別の型にし、ほかの場所には渡せないようにする。
//! 本物は InputPath・OutputPath でも通し、参照パスが要る Variable では断る（2026-12-22 実測）。

use serde_json::Value;

use super::path::Path;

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
    /// - 1 件でも配列、一致が無ければ空の配列。掛ける値が無いとき（実測は最後のフィールドが無い形だけ）も空の配列。
    /// - object は、それ自身を 1 個の要素として調べる。
    /// - 配列でも object でもなければ `None`（呼び出し側が「見つからない」の実行時エラーにする）。
    ///   実測は `null` と文字列だけで、数値と真偽値は同じとみなした。
    pub(super) fn select(&self, input: &Value, context: &Value) -> Result<Option<Value>, String> {
        let items = match self.base.find(input, context) {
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

    /// フィールドの無い要素は一致しない（2026-12-22 実測）。
    ///
    /// 型の違う比較は全体のエラーになる。実測は `[1, "failed", null, {"status": 1}, {"status": "failed"}]` の 1 件だけで、
    /// どの要素が原因かは分からない。`{"status": 1}` と推測し、object でない要素は一致しないだけ、フィールドの値が
    /// 文字列でなければ（`null` も）エラーとした。
    fn matches(&self, item: &Value) -> Result<bool, String> {
        let value = self
            .fields
            .iter()
            .try_fold(item, |current, name| current.get(name));
        match value {
            None => Ok(false),
            Some(Value::String(value)) => Ok(*value == self.expected),
            Some(_) => Err(format!(
                "Invalid comparison between different data types: {}",
                self.base.text()
            )),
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

    fn select(text: &str, input: &Value) -> Result<Option<Value>, String> {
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
    fn 文字列でない値との比較は_一致する要素があってもエラーにする() {
        for value in [json!(1), json!(true), json!(null), json!(["x"]), json!({})] {
            let input = json!({"r": [{"s": "x"}, {"s": value}]});
            assert_eq!(
                select("$.r[?(@.s=='x')]", &input).unwrap_err(),
                "Invalid comparison between different data types: $.r[?(@.s=='x')]"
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
}
