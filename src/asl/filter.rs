//! JSONPath のフィルタ。対応するのは、パスの最後に置いた `[?(@.field=='value')]` だけ。
//! 使えるのは Parameters・ResultSelector のテンプレートの中だけ。`Path` とは別の型にし、ほかの場所には渡せないようにする
//! （ASL の仕様で参照パスが要るのは `ResultPath`。`InputPath`・`OutputPath`・`Variable` のフィルタは sfn-local の未対応）。

use serde_json::Value;

use super::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    /// フィルタを掛ける配列。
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

    /// 一致した要素を元の順の配列で返す。1 件でも配列、一致が無ければ空の配列（本物では未実測）。
    /// 文字列でない値は一致しない（数値の 1 と `'1'` も。本物では未実測）。
    /// 掛ける値が配列でなければエラー（本物では未実測）。
    pub fn select(&self, input: &Value, context: &Value) -> Result<Value, String> {
        let Value::Array(items) = self.base.lookup(input, context)? else {
            return Err(self
                .base
                .error("the filter can only be applied to an array"));
        };
        Ok(items
            .iter()
            .filter(|item| self.matches(item))
            .cloned()
            .collect())
    }

    fn matches(&self, item: &Value) -> bool {
        self.fields
            .iter()
            .try_fold(item, |current, name| current.get(name))
            .and_then(Value::as_str)
            == Some(self.expected.as_str())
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

    fn select(text: &str, input: &Value) -> Result<Value, String> {
        TemplateValue::parse(text)?.evaluate(input, &json!({"Execution": {"Input": input}}))
    }

    #[test]
    fn 文字列が等しいフィールドを持つ要素だけを選ぶ() {
        let input = json!({"r": [
            {"s": "x", "n": 1},
            {"s": "X"},
            {"s": null},
            {"s": 1},
            {"s": ["x"]},
            {"t": "x"},
            "x",
            null,
            ["x"],
            {"s": "x", "n": 2}
        ]});
        assert_eq!(
            select("$.r[?(@.s=='x')]", &input).unwrap(),
            json!([{"s": "x", "n": 1}, {"s": "x", "n": 2}])
        );
        assert_eq!(select("$.r[?(@.s=='1')]", &input).unwrap(), json!([]));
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
            assert_eq!(select(text, &input).unwrap(), input[0], "{text}");
        }
        // 値の中の記号は、フィルタの区切りと読まない。
        let input = json!({"[?(": [{"p": ")]==&&||.*\"["}]});
        assert_eq!(
            select("$['[?('][?(@.p==')]==&&||.*\"[')]", &input).unwrap(),
            input["[?("]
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
    fn 配列でない値と無いパスはエラーにする() {
        for input in [
            json!({"r": null}),
            json!({"r": "x"}),
            json!({"r": {"s": "x"}}),
        ] {
            assert_eq!(
                select("$.r[?(@.s=='x')]", &input).unwrap_err(),
                "Invalid path '$.r[?(@.s=='x')]': the filter can only be applied to an array"
            );
        }
        assert_eq!(
            select("$.r[?(@.s=='x')]", &json!({})).unwrap_err(),
            "Invalid path '$.r[?(@.s=='x')]': No results"
        );
    }
}
