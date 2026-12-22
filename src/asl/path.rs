//! JSONPath の部分集合。対応するのは参照パス（`$`、`$.a.b`、`$['a']`、`$.a[0]`）と、
//! コンテキストオブジェクトの `$$...` だけ。テンプレートの中では、ほかにフィルタ（`filter`）も使える。
//! ワイルドカード・`..`・組み込み関数は定義の読み込みで弾く。

use serde_json::{Map, Value};

use super::filter::Filter;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Field(String),
    Index(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    text: String,
    context: bool,
    segments: Vec<Segment>,
}

impl Path {
    pub fn parse(text: &str) -> Result<Self, String> {
        match Self::parse_prefix(text)? {
            (path, "") => Ok(path),
            _ => Err(unsupported_path(text)),
        }
    }

    /// 参照パスとして読める所まで読み、フィルタ（`[?`）から後ろを残りとして返す。
    fn parse_prefix(text: &str) -> Result<(Self, &str), String> {
        let (context, mut rest) = if let Some(rest) = text.strip_prefix("$$") {
            (true, rest)
        } else if let Some(rest) = text.strip_prefix('$') {
            (false, rest)
        } else {
            return Err(format!("path must start with '$': {text}"));
        };

        let mut segments = Vec::new();
        while !rest.is_empty() && !rest.starts_with("[?") {
            if let Some(after) = rest.strip_prefix("['") {
                let end = after
                    .find("']")
                    .ok_or_else(|| format!("unterminated bracket in path: {text}"))?;
                segments.push(Segment::Field(after[..end].to_string()));
                rest = &after[end + 2..];
            } else if let Some(after) = rest.strip_prefix('[') {
                let end = after
                    .find(']')
                    .ok_or_else(|| format!("unterminated bracket in path: {text}"))?;
                let index = after[..end].parse().map_err(|_| unsupported_path(text))?;
                segments.push(Segment::Index(index));
                rest = &after[end + 1..];
            } else if let Some(after) = rest.strip_prefix('.') {
                if after.is_empty() {
                    return Err(format!("invalid path: {text}"));
                }
                let end = after.find(['.', '[']).unwrap_or(after.len());
                let field = &after[..end];
                // `(` は `$.a.length()` のような関数。フィールド名として読むと、黙って「無い」になる。
                if field.is_empty() || field == "*" || field.contains('(') {
                    return Err(unsupported_path(text));
                }
                segments.push(Segment::Field(field.to_string()));
                rest = &after[end..];
            } else {
                return Err(format!("invalid path: {text}"));
            }
        }

        let path = Self {
            text: text.to_string(),
            context,
            segments,
        };
        Ok((path, rest))
    }

    pub fn is_context(&self) -> bool {
        self.context
    }

    /// 配列の添字を含まないか（ResultPath に使えるのはフィールド名だけ）。
    pub fn is_fields_only(&self) -> bool {
        self.segments
            .iter()
            .all(|segment| matches!(segment, Segment::Field(_)))
    }

    /// `input`（`$$` なら `context`）から値を探す。無ければ `None`（値が `null` なら「ある」）。
    pub fn find<'a>(&self, input: &'a Value, context: &'a Value) -> Option<&'a Value> {
        let root = if self.context { context } else { input };
        self.segments
            .iter()
            .try_fold(root, |current, segment| match segment {
                Segment::Field(name) => current.get(name.as_str()),
                Segment::Index(index) => current.get(*index),
            })
    }

    /// `find` と同じ値を取り出す。無ければ実行時エラーの文言。
    pub fn select(&self, input: &Value, context: &Value) -> Result<Value, String> {
        self.find(input, context)
            .cloned()
            .ok_or_else(|| format!("Invalid path '{}': No results", self.text))
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// ResultPath の書き込み。途中のフィールドが無ければ object を作る。
    pub fn assign(&self, root: Value, value: Value) -> Result<Value, String> {
        let fields: Vec<&str> = self
            .segments
            .iter()
            .map(|segment| match segment {
                Segment::Field(name) => name.as_str(),
                Segment::Index(_) => unreachable!("ResultPath は読み込みでフィールド名だけに絞る"),
            })
            .collect();
        assign(root, &fields, value).ok_or_else(|| {
            format!(
                "Unable to apply ResultPath '{}': the input is not a JSON object at that path",
                self.text
            )
        })
    }
}

fn assign(root: Value, fields: &[&str], value: Value) -> Option<Value> {
    let Some((first, rest)) = fields.split_first() else {
        return Some(value);
    };
    let Value::Object(mut map) = root else {
        return None;
    };
    let child = map
        .remove(*first)
        .unwrap_or_else(|| Value::Object(Map::new()));
    let child = if rest.is_empty() {
        value
    } else {
        assign(child, rest, value)?
    };
    map.insert((*first).to_string(), child);
    Some(Value::Object(map))
}

fn unsupported_path(text: &str) -> String {
    format!("unsupported path (sfn-local supports only field names and array indexes): {text}")
}

/// テンプレートの `.$` で終わるキーに書ける値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TemplateValue {
    Path(Path),
    Filter(Filter),
}

impl TemplateValue {
    /// エラーが `unsupported` か `intrinsic` で始まるものは、`definition::prefix` が未対応として扱う。
    pub(super) fn parse(text: &str) -> Result<Self, String> {
        if text.starts_with("States.") {
            return Err("intrinsic functions are not supported by sfn-local yet".into());
        }
        match Path::parse_prefix(text)? {
            (path, "") => Ok(Self::Path(path)),
            (base, filter) => Filter::parse(base, filter, text).map(Self::Filter),
        }
    }

    /// 値が見つからなければ `None`。
    pub(super) fn evaluate(&self, input: &Value, context: &Value) -> Result<Option<Value>, String> {
        match self {
            Self::Path(path) => Ok(path.find(input, context).cloned()),
            Self::Filter(filter) => filter.select(input, context),
        }
    }
}

/// Parameters・ResultSelector の中の `.$` で終わるキーを検証する。`pointer` はエラーの位置。
pub fn validate_template(template: &Value, pointer: &str) -> Result<(), String> {
    match template {
        Value::Object(map) => {
            for (key, value) in map {
                let here = format!("{pointer}/{key}");
                if key.ends_with(".$") {
                    let Value::String(text) = value else {
                        return Err(format!(
                            "the value of a field ending with '.$' must be a string at {here}"
                        ));
                    };
                    TemplateValue::parse(text).map_err(|e| format!("{e} at {here}"))?;
                } else {
                    validate_template(value, &here)?;
                }
            }
            Ok(())
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .try_for_each(|(i, item)| validate_template(item, &format!("{pointer}/{i}"))),
        _ => Ok(()),
    }
}

/// Parameters・ResultSelector を評価する。`.$` で終わるキーは式の値に置き換え、キーから `.$` を落とす。
pub fn render_template(template: &Value, input: &Value, context: &Value) -> Result<Value, String> {
    match template {
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                match (key.strip_suffix(".$"), value) {
                    (Some(name), Value::String(text)) => {
                        // 文言は 2026-12-22 実測。本物は入力を空白つき（`{"a": 1}`）で出す。
                        let value = TemplateValue::parse(text)?
                            .evaluate(input, context)?
                            .ok_or_else(|| {
                                format!(
                                    "The JSONPath '{text}' specified for the field '{key}' could not be found in the input '{input}'"
                                )
                            })?;
                        out.insert(name.to_string(), value);
                    }
                    _ => {
                        out.insert(key.clone(), render_template(value, input, context)?);
                    }
                }
            }
            Ok(Value::Object(out))
        }
        Value::Array(items) => items
            .iter()
            .map(|item| render_template(item, input, context))
            .collect::<Result<_, _>>()
            .map(Value::Array),
        other => Ok(other.clone()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn 参照パスで値を取り出す() {
        let input = json!({"a": {"b": [10, {"c": "x"}]}, "d e": 1});
        let ctx = json!({"Execution": {"Name": "run"}});
        let get = |text: &str| Path::parse(text).unwrap().select(&input, &ctx);
        assert_eq!(get("$").unwrap(), input);
        assert_eq!(get("$.a.b[0]").unwrap(), json!(10));
        assert_eq!(get("$.a.b[1].c").unwrap(), json!("x"));
        assert_eq!(get("$['d e']").unwrap(), json!(1));
        assert_eq!(get("$$.Execution.Name").unwrap(), json!("run"));
        assert!(get("$.missing").is_err());
    }

    #[test]
    fn null_は_ある_として見つかる() {
        let input = json!({"a": null, "b": []});
        let find = |text: &str| {
            Path::parse(text)
                .unwrap()
                .find(&input, &Value::Null)
                .cloned()
        };
        assert_eq!(find("$.a"), Some(Value::Null));
        for text in ["$.c", "$.b[0]", "$.a.x", "$.b.x"] {
            assert_eq!(find(text), None, "{text}");
        }
    }

    #[test]
    fn 対応しないパスは読み込みで弾く() {
        for text in [
            "a",
            "$..a",
            "$.a[*]",
            "$.a[?(@.b)]",
            "$.*",
            "$.",
            "$.a.length()",
        ] {
            assert!(Path::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn result_path_は途中の_object_を作って書き込む() {
        let path = Path::parse("$.a.b").unwrap();
        assert_eq!(
            path.assign(json!({"x": 1}), json!(2)).unwrap(),
            json!({"x": 1, "a": {"b": 2}})
        );
        assert_eq!(
            Path::parse("$")
                .unwrap()
                .assign(json!({"x": 1}), json!(2))
                .unwrap(),
            json!(2)
        );
        assert!(path.assign(json!([1]), json!(2)).is_err());
    }

    #[test]
    fn テンプレートは_ドル_で終わるキーをパスの値に置き換える() {
        let template = json!({"FunctionName": "f", "Payload.$": "$", "Nested": [{"Name.$": "$$.Execution.Name"}]});
        let input = json!({"k": 1});
        let ctx = json!({"Execution": {"Name": "run"}});
        assert_eq!(
            render_template(&template, &input, &ctx).unwrap(),
            json!({"FunctionName": "f", "Payload": {"k": 1}, "Nested": [{"Name": "run"}]})
        );
    }

    #[test]
    fn テンプレートで見つからないパスの文言() {
        let template = json!({"n": {"r.$": "$.a.b"}});
        assert_eq!(
            render_template(&template, &json!({"a": 1}), &json!({})).unwrap_err(),
            r#"The JSONPath '$.a.b' specified for the field 'r.$' could not be found in the input '{"a":1}'"#
        );
    }

    #[test]
    fn 組み込み関数はまだ弾く() {
        let template = json!({"a.$": "States.Format('{}', $.x)"});
        assert!(validate_template(&template, "/States/A/Parameters").is_err());
    }
}
