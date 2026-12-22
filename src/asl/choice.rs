//! Choice ステートの定義の読み込みと評価。対応する比較は `StringEquals` と `IsPresent` だけで、ほかは読み込みで弾く。

use serde_json::{Map, Value};

use super::fields::{optional_str, required_str, schema, unsupported};
use super::path::Path;
use super::reason::Reason;

#[derive(Debug, Clone)]
pub struct Choice {
    rules: Vec<Rule>,
    default: Option<String>,
}

#[derive(Debug, Clone)]
struct Rule {
    variable: Path,
    comparison: Comparison,
    next: String,
}

#[derive(Debug, Clone)]
enum Comparison {
    StringEquals(String),
    IsPresent(bool),
}

impl Choice {
    /// 遷移先のすべて（`Choices` の `Next` と `Default`）。
    pub(super) fn targets(&self) -> impl Iterator<Item = &String> {
        self.rules
            .iter()
            .map(|rule| &rule.next)
            .chain(&self.default)
    }

    /// 上から順に評価し、最初に合った規則の `Next` を返す。どれにも合わなければ `Default`（無ければ `None`）。
    /// `IsPresent` 以外で `Variable` が解決できなければ、`Default` があってもエラーにする。
    /// 値の型の違い・null の扱いも含めて 2026-12-22 実測。
    pub fn select(&self, input: &Value, context: &Value) -> Result<Option<&str>, Reason> {
        for rule in &self.rules {
            let matched = match &rule.comparison {
                // 文字列でない値は合わない。
                Comparison::StringEquals(expected) => {
                    let value = rule.variable.find(input, context).ok_or_else(|| {
                        format!(
                            "Invalid path '{}': The choice state's condition path references an invalid value.",
                            rule.variable.text()
                        )
                    })?;
                    value.as_str() == Some(expected.as_str())
                }
                // 値が null でも「ある」。
                Comparison::IsPresent(expected) => {
                    rule.variable.find(input, context).is_some() == *expected
                }
            };
            if matched {
                return Ok(Some(&rule.next));
            }
        }
        Ok(self.default.as_deref())
    }
}

/// 知らないフィールドの文言は 2026-12-22 実測。ほかの文言は本物と違う。
pub(super) fn parse_choice(raw: &Map<String, Value>, pointer: &str) -> Result<Choice, String> {
    // 本物で使えるが未対応の `Assign` などは、`parse_state` が先に弾く。
    if let Some(field) = raw.keys().find(|field| {
        !matches!(
            field.as_str(),
            "Type"
                | "Comment"
                | "QueryLanguage"
                | "InputPath"
                | "OutputPath"
                | "Choices"
                | "Default"
        )
    }) {
        return Err(schema(
            &format!("Field '{field}' is not supported"),
            pointer,
        ));
    }
    let rules = match raw.get("Choices") {
        Some(Value::Array(items)) if !items.is_empty() => items
            .iter()
            .enumerate()
            .map(|(i, item)| parse_rule(item, &format!("{pointer}/Choices/{i}")))
            .collect::<Result<_, _>>()?,
        _ => {
            return Err(schema(
                "the field 'Choices' is required and must be a non-empty array",
                pointer,
            ));
        }
    };
    Ok(Choice {
        rules,
        default: optional_str(raw, "Default", pointer)?,
    })
}

fn parse_rule(raw: &Value, pointer: &str) -> Result<Rule, String> {
    let Value::Object(raw) = raw else {
        return Err(schema("a choice rule must be a JSON object", pointer));
    };
    // 読めるフィールドだけを通す。ほかの比較・And / Or / Not・Assign・Condition はここで弾く。
    if let Some(field) = raw.keys().find(|field| {
        !matches!(
            field.as_str(),
            "Variable" | "Next" | "Comment" | "StringEquals" | "IsPresent"
        )
    }) {
        return Err(unsupported(
            &format!("the choice rule field '{field}'"),
            pointer,
        ));
    }
    let comparison = match (raw.get("StringEquals"), raw.get("IsPresent")) {
        (Some(Value::String(expected)), None) => Comparison::StringEquals(expected.clone()),
        (None, Some(Value::Bool(expected))) => Comparison::IsPresent(*expected),
        (Some(_), None) => return Err(schema("'StringEquals' must be a string", pointer)),
        (None, Some(_)) => return Err(schema("'IsPresent' must be a boolean", pointer)),
        _ => {
            return Err(schema(
                "a choice rule must have exactly one comparison operator",
                pointer,
            ));
        }
    };
    Ok(Rule {
        variable: Path::parse(&required_str(raw, "Variable", pointer)?)
            .map_err(|e| schema(&e, &format!("{pointer}/Variable")))?,
        comparison,
        next: required_str(raw, "Next", pointer)?,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(raw: Value) -> Result<Choice, String> {
        parse_choice(raw.as_object().unwrap(), "/States/C")
    }

    #[test]
    fn 対応しない規則は読み込みで弾く() {
        for field in [
            "And",
            "Or",
            "Not",
            "StringEqualsPath",
            "StringMatches",
            "NumericEquals",
            "BooleanEquals",
            "IsNull",
            "Assign",
            "Condition",
        ] {
            let mut rule = json!({"Variable": "$.a", "StringEquals": "x", "Next": "A"});
            rule[field] = json!([]);
            let error = parse(json!({"Choices": [rule]})).unwrap_err();
            assert_eq!(
                error,
                format!(
                    "UNSUPPORTED_BY_SFN_LOCAL: the choice rule field '{field}' is not supported by sfn-local yet at /States/C/Choices/0"
                )
            );
        }
    }

    #[test]
    fn 形の違う規則は読み込みで弾く() {
        let one = "exactly one comparison operator";
        let cases = [
            (json!({"Variable": "$.a", "Next": "A"}), one),
            (
                json!({"Variable": "$.a", "StringEquals": "x", "IsPresent": true, "Next": "A"}),
                one,
            ),
            (
                json!({"Variable": "$.a", "StringEquals": 1, "Next": "A"}),
                "'StringEquals' must be a string",
            ),
            (
                json!({"Variable": "$.a", "IsPresent": "true", "Next": "A"}),
                "'IsPresent' must be a boolean",
            ),
            (
                json!({"IsPresent": true, "Next": "A"}),
                "'Variable' is required",
            ),
            (
                json!({"Variable": "$.a", "IsPresent": true}),
                "'Next' is required",
            ),
            (
                json!({"Variable": "$.a[*]", "IsPresent": true, "Next": "A"}),
                "/States/C/Choices/0/Variable",
            ),
            (json!("x"), "must be a JSON object"),
        ];
        for (rule, expected) in cases {
            let error = parse(json!({"Choices": [rule]})).unwrap_err();
            assert!(error.starts_with("SCHEMA_VALIDATION_FAILED"), "{error}");
            assert!(error.contains(expected), "{rule}: {error}");
        }
    }

    #[test]
    fn choices_が無いか空なら弾く() {
        for raw in [
            json!({}),
            json!({"Choices": []}),
            json!({"Choices": {}, "Default": "A"}),
        ] {
            assert!(parse(raw).unwrap_err().contains("non-empty array"));
        }
    }

    /// 文言は 2026-12-22 実測。
    #[test]
    fn choice_に書けないフィールドは弾く() {
        let raw = json!({
            "Type": "Choice",
            "Comment": "c",
            "QueryLanguage": "JSONPath",
            "InputPath": "$",
            "OutputPath": "$",
            "Choices": [{"Variable": "$.a", "IsPresent": true, "Next": "A", "Comment": "c"}],
            "Default": "A"
        });
        assert!(parse(raw.clone()).is_ok());
        for field in [
            "Next",
            "End",
            "Retry",
            "Catch",
            "Parameters",
            "ResultSelector",
            "ResultPath",
            "Unknown",
        ] {
            let mut raw = raw.clone();
            raw[field] = json!("A");
            assert_eq!(
                parse(raw).unwrap_err(),
                format!("SCHEMA_VALIDATION_FAILED: Field '{field}' is not supported at /States/C")
            );
        }
    }
}
