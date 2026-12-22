//! JSONPath の部分集合。対応するのは参照パス（`$`、`$.a.b`、`$['a']`、`$.a[0]`）と、
//! コンテキストオブジェクトの `$$...` だけ。テンプレートの中では、ほかにフィルタ（`filter`）と
//! 組み込み関数（`intrinsic`）も使える。ワイルドカードと `..` は定義の読み込みで弾く。

use serde_json::{Map, Value};

use super::filter::Filter;
use super::intrinsic::JsonToString;
use super::reason::Reason;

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
                let name = &after[..end];
                if is_name_list(name) {
                    return Err(unsupported_path(text));
                }
                segments.push(Segment::Field(name.to_string()));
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
        resolve(self.root(input, context), &self.segments)
    }

    /// `find` と同じ値を取り出す。無ければ実行時エラーの文言。
    pub fn select(&self, input: &Value, context: &Value) -> Result<Value, Reason> {
        self.find(input, context).cloned().ok_or_else(|| {
            let normalized = self.normalized();
            format!(
                "Invalid path '{}' : No results for path: {normalized}",
                self.text
            )
            .into()
        })
    }

    /// `$['a'][0]` の形に直したパス。実測（2026-12-22）は `$.a` の 1 段だけで、深いパス・添字・`$$` は未実測。
    fn normalized(&self) -> String {
        let mut text = String::from(if self.context { "$$" } else { "$" });
        for segment in &self.segments {
            text += &match segment {
                Segment::Field(name) => format!("['{name}']"),
                Segment::Index(index) => format!("[{index}]"),
            };
        }
        text
    }

    /// 最後の添字が配列の範囲の外を指しているか（配列でない値の添字は含まない）。
    fn is_past_end(&self, input: &Value, context: &Value) -> bool {
        let Some((Segment::Index(index), parents)) = self.segments.split_last() else {
            return false;
        };
        resolve(self.root(input, context), parents)
            .and_then(Value::as_array)
            .is_some_and(|items| *index >= items.len())
    }

    /// たどれない値（object でない値のフィールド、配列でない値の添字）で切れているか。
    /// フィールドが無い、添字が範囲の外、最後まで見つかるときは `false`。
    ///
    /// 実測（2026-12-22）はフィルタの手前の `$.a.b` で `a` が無い・`null`・文字列の 3 つだけ。
    /// 数値・真偽値・配列で切れるときと、添字を含むパスは未実測で、同じ扱いとみなした。
    pub(super) fn breaks_at_wrong_type(&self, input: &Value, context: &Value) -> bool {
        let mut current = self.root(input, context);
        for segment in &self.segments {
            if !matches!(
                (segment, current),
                (Segment::Field(_), Value::Object(_)) | (Segment::Index(_), Value::Array(_))
            ) {
                return true;
            }
            match resolve(current, std::slice::from_ref(segment)) {
                Some(next) => current = next,
                None => return false,
            }
        }
        false
    }

    pub(super) fn root<'a>(&self, input: &'a Value, context: &'a Value) -> &'a Value {
        if self.context { context } else { input }
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// ResultPath の書き込み。途中のフィールドが無ければ object を作る。
    pub fn assign(&self, root: Value, value: Value) -> Result<Value, Reason> {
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
            .into()
        })
    }
}

fn resolve<'a>(root: &'a Value, segments: &[Segment]) -> Option<&'a Value> {
    segments
        .iter()
        .try_fold(root, |current, segment| match segment {
            Segment::Field(name) => current.get(name.as_str()),
            Segment::Index(index) => current.get(*index),
        })
}

fn assign(root: Value, fields: &[&str], value: Value) -> Option<Value> {
    let Some((first, rest)) = fields.split_first() else {
        return Some(value);
    };
    let Value::Object(mut map) = root else {
        return None;
    };
    // 取り出して入れ直すとキーの順が崩れるので、その場で書き換える。上書きしたキーの位置は本物では未実測。
    let child = map
        .entry(*first)
        .or_insert_with(|| Value::Object(Map::new()));
    *child = assign(child.take(), rest, value)?;
    Some(Value::Object(map))
}

/// `['` と `']` の間で、引用符の直後（空白は飛ばす）にカンマがあるか。あれば 1 つ目の名前はそこで閉じていて、
/// 複数の名前の書き方（本物では有効な JSONPath）。`a,b` や `it's` は 1 つの名前として読む。
fn is_name_list(name: &str) -> bool {
    name.split('\'')
        .skip(1)
        .any(|rest| rest.trim_start().starts_with(','))
}

fn unsupported_path(text: &str) -> String {
    format!("unsupported path (sfn-local supports only field names and array indexes): {text}")
}

/// 値が見つからないパスの文言（2026-12-22 実測）。本物は入力を空白つき（`{"a": 1}`）で出す。
/// `$$` のパスなら、入力の代わりにコンテキストオブジェクトを出す（同じ日に実測）。
pub(super) fn not_found(path: &str, field: &str, input: &Value, context: &Value) -> Reason {
    let root = if path.starts_with("$$") {
        context
    } else {
        input
    };
    Reason::quoting(root, |root| {
        format!(
            "The JSONPath '{path}' specified for the field '{field}' could not be found in the input '{root}'"
        )
    })
}

/// テンプレートの `.$` で終わるキーに書ける値。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TemplateValue {
    Path(Path),
    Filter(Filter),
    JsonToString(JsonToString),
}

impl TemplateValue {
    /// エラーが `unsupported` か `intrinsic` で始まるものは、`definition::prefix` が未対応として扱う。
    pub(super) fn parse(text: &str) -> Result<Self, String> {
        if text.starts_with("States.") {
            return JsonToString::parse(text).map(Self::JsonToString);
        }
        match Path::parse_prefix(text)? {
            (path, "") => Ok(Self::Path(path)),
            (base, filter) => Filter::parse(base, filter, text).map(Self::Filter),
        }
    }

    /// 値が見つからなければ `None`。配列の範囲の外の添字は、エラーではなく `null`。
    ///
    /// 実測（2026-12-22）は `Parameters` で空の配列の `[0]` だけ。空でない配列と `ResultSelector` でも同じとみなした。
    /// 添字の後ろに続くパス（`$.a[0].b`）は未実測で、`None` のままにする。
    pub(super) fn evaluate(&self, input: &Value, context: &Value) -> Result<Option<Value>, Reason> {
        match self {
            Self::Path(path) => Ok(match path.find(input, context) {
                Some(value) => Some(value.clone()),
                None => path.is_past_end(input, context).then_some(Value::Null),
            }),
            Self::Filter(filter) => filter.select(input, context),
            Self::JsonToString(function) => function
                .evaluate(input, context)
                .map(|text| Some(text.into())),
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
pub fn render_template(template: &Value, input: &Value, context: &Value) -> Result<Value, Reason> {
    match template {
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                match (key.strip_suffix(".$"), value) {
                    (Some(name), Value::String(text)) => {
                        let value = TemplateValue::parse(text)?
                            .evaluate(input, context)?
                            .ok_or_else(|| not_found(text, key, input, context))?;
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
        for (path, normalized) in [
            // 2026-12-22 実測は 1 段のパスだけ。
            ("$.missing", "$['missing']"),
            ("$.a.x[0]", "$['a']['x'][0]"),
            ("$$.x", "$$['x']"),
        ] {
            assert_eq!(
                get(path).unwrap_err().text(),
                format!("Invalid path '{path}' : No results for path: {normalized}")
            );
        }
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
    fn 複数の名前を並べた書き方は未対応として弾く() {
        for text in [
            "$['a','b']",
            "$['a', 'b']",
            "$['a' ,'b','c']",
            "$['','']",
            "$['a',\"b\",'c']",
            "$['a',0,'c']",
            "$.x['a','b'].y",
            "$$['a','b']",
        ] {
            let error = Path::parse(text).unwrap_err();
            assert!(error.starts_with("unsupported path"), "{text}: {error}");
            let error = TemplateValue::parse(text).unwrap_err();
            assert!(error.starts_with("unsupported path"), "{text}: {error}");
        }
        // フィルタの手前も同じ。
        let error = TemplateValue::parse("$['a','b'][?(@.c=='d')]").unwrap_err();
        assert!(error.starts_with("unsupported path"), "{error}");
    }

    #[test]
    fn 引用符やカンマを含む_1_つの名前は読める() {
        for (text, name) in [
            ("$['a,b']", "a,b"),
            ("$['it's']", "it's"),
            ("$[',']", ","),
            ("$['a,'b']", "a,'b"),
            ("$['a'b'c']", "a'b'c"),
        ] {
            let mut input = Map::new();
            input.insert(name.to_string(), json!(1));
            let path = Path::parse(text).unwrap();
            assert_eq!(
                path.select(&input.into(), &Value::Null),
                Ok(json!(1)),
                "{text}"
            );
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
            render_template(&template, &json!({"a": 1}), &json!({}))
                .unwrap_err()
                .text(),
            r#"The JSONPath '$.a.b' specified for the field 'r.$' could not be found in the input '{"a":1}'"#
        );
    }

    #[test]
    fn テンプレートの添字は配列の範囲の外なら_null() {
        let get = |text: &str| {
            let input = json!({"a": [], "one": [1], "n": null, "nest": [[]]});
            let template = json!({"r.$": text});
            render_template(&template, &input, &json!({"Map": []})).map(|v| v["r"].clone())
        };
        // 実測（2026-12-22）は `$.a[0]` だけ。ほかの null は同じ扱いとみなした。
        for text in ["$.a[0]", "$.one[1]", "$.nest[0][0]", "$$.Map[0]"] {
            assert_eq!(get(text), Ok(Value::Null), "{text}");
        }
        assert_eq!(get("$.one[0]"), Ok(json!(1)));
        // 配列でない値の添字（実測は数値だけ）と、範囲の外の先に続くパス（未実測）はエラー。
        for text in [
            "$.missing[0]",
            "$.n[0]",
            "$.one[0][0]",
            "$.a[0].b",
            "$.a[0][0]",
            "$.a.b",
        ] {
            assert!(get(text).is_err(), "{text}");
        }
    }

    #[test]
    fn 見つからない_ドル2つ_のパスの文言にはコンテキストが入る() {
        assert_eq!(
            render_template(&json!({"r.$": "$$.x"}), &json!({"a": 1}), &json!({"c": 2}))
                .unwrap_err()
                .text(),
            r#"The JSONPath '$$.x' specified for the field 'r.$' could not be found in the input '{"c":2}'"#
        );
    }
}
