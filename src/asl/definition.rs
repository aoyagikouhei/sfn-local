//! ASL（Amazon States Language）の定義の読み込み。sfn-local が実行できない定義は、読み込みの時点で
//! `UNSUPPORTED_BY_SFN_LOCAL` として弾く（実行してから途中で止まるより、原因が近い）。

use std::collections::HashMap;

use serde_json::{Map, Value};

use super::choice::{Choice, parse_choice};
use super::path::{Path, validate_template};
use super::task::{Task, parse_task};
use super::wait::{Wait, parse_wait};

const SCHEMA: &str = "SCHEMA_VALIDATION_FAILED";
const UNSUPPORTED: &str = "UNSUPPORTED_BY_SFN_LOCAL";

#[derive(Debug, Clone)]
pub struct Definition {
    pub start_at: String,
    pub states: HashMap<String, State>,
    /// トップレベルの TimeoutSeconds。超えた実行は TIMED_OUT になる。
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct State {
    pub kind: StateKind,
    /// `None` は終端（`End: true`、Succeed、Fail）か Choice（遷移先は `Choice` が決める）。
    pub next: Option<String>,
    pub input_path: Option<Path>,
    pub output_path: Option<Path>,
}

#[derive(Debug, Clone)]
pub enum StateKind {
    Pass {
        result: Option<Value>,
        parameters: Option<Value>,
        result_path: Option<Path>,
    },
    Task(Box<Task>),
    Choice(Choice),
    Wait(Wait),
    Succeed,
    Fail {
        error: Option<String>,
        cause: Option<String>,
    },
}

/// 読み込みの失敗。文言は `Invalid State Machine Definition: '<ここ>'` の括弧の中に入る。
pub fn parse(text: &str) -> Result<Definition, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|e| format!("INVALID_JSON_DESCRIPTION: {e}"))?;
    let Value::Object(root) = value else {
        return Err(schema("the definition must be a JSON object", ""));
    };

    if root.get("QueryLanguage").and_then(Value::as_str) == Some("JSONata") {
        return Err(unsupported("JSONata", "/QueryLanguage"));
    }
    let start_at = required_str(&root, "StartAt", "")?;
    let timeout_seconds = optional_u64(&root, "TimeoutSeconds", "")?;
    let Some(Value::Object(raw_states)) = root.get("States") else {
        return Err(schema(
            "the field 'States' is required and must be an object",
            "",
        ));
    };
    if raw_states.is_empty() {
        return Err(schema("the field 'States' must not be empty", "/States"));
    }

    let mut states = HashMap::new();
    for (name, raw) in raw_states {
        let pointer = format!("/States/{name}");
        let Value::Object(raw) = raw else {
            return Err(schema("a state must be a JSON object", &pointer));
        };
        states.insert(name.clone(), parse_state(raw, &pointer)?);
    }

    if !states.contains_key(&start_at) {
        return Err(schema(
            &format!("missing 'Next' target: {start_at}"),
            "/StartAt",
        ));
    }
    for (name, state) in &states {
        let mut targets: Vec<&String> = state.next.iter().collect();
        match &state.kind {
            StateKind::Task(task) => {
                targets.extend(task.catch.iter().map(|catcher| &catcher.next));
            }
            StateKind::Choice(choice) => targets.extend(choice.targets()),
            StateKind::Pass { .. }
            | StateKind::Wait(_)
            | StateKind::Succeed
            | StateKind::Fail { .. } => {}
        }
        for target in targets {
            if !states.contains_key(target) {
                return Err(schema(
                    &format!("missing 'Next' target: {target}"),
                    &format!("/States/{name}"),
                ));
            }
        }
    }

    Ok(Definition {
        start_at,
        states,
        timeout_seconds,
    })
}

fn parse_state(raw: &Map<String, Value>, pointer: &str) -> Result<State, String> {
    for field in ["Assign", "Arguments", "Output", "Items", "ItemSelector"] {
        if raw.contains_key(field) {
            return Err(unsupported(&format!("the field '{field}'"), pointer));
        }
    }
    let kind_name = required_str(raw, "Type", pointer)?;
    let kind = match kind_name.as_str() {
        "Pass" => StateKind::Pass {
            result: raw.get("Result").cloned(),
            parameters: template(raw, "Parameters", pointer)?,
            result_path: result_path(raw, pointer)?,
        },
        "Task" => StateKind::Task(Box::new(parse_task(raw, pointer)?)),
        "Succeed" => StateKind::Succeed,
        "Fail" => {
            for field in ["ErrorPath", "CausePath"] {
                if raw.contains_key(field) {
                    return Err(unsupported(&format!("the field '{field}'"), pointer));
                }
            }
            StateKind::Fail {
                error: optional_str(raw, "Error", pointer)?,
                cause: optional_str(raw, "Cause", pointer)?,
            }
        }
        "Choice" => StateKind::Choice(parse_choice(raw, pointer)?),
        "Wait" => StateKind::Wait(parse_wait(raw, pointer)?),
        "Parallel" | "Map" => {
            return Err(unsupported(
                &format!("the state type '{kind_name}'"),
                pointer,
            ));
        }
        other => return Err(schema(&format!("unknown state type '{other}'"), pointer)),
    };

    // ステートの直下に Next も End も求めないもの。
    let no_next = matches!(
        kind,
        StateKind::Succeed | StateKind::Fail { .. } | StateKind::Choice(_)
    );
    let next = optional_str(raw, "Next", pointer)?;
    let end = raw.get("End").and_then(Value::as_bool) == Some(true);
    if !no_next {
        match (&next, end) {
            (Some(_), false) | (None, true) => {}
            (Some(_), true) => {
                return Err(schema(
                    "'Next' and 'End' must not be used together",
                    pointer,
                ));
            }
            (None, false) => return Err(schema("either 'Next' or 'End' is required", pointer)),
        }
    }

    let (input_path, output_path) = if matches!(kind, StateKind::Fail { .. }) {
        (None, None)
    } else {
        (
            path(raw, "InputPath", pointer)?,
            path(raw, "OutputPath", pointer)?,
        )
    };

    Ok(State {
        kind,
        next: if no_next { None } else { next },
        input_path,
        output_path,
    })
}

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
fn prefix(error: &str) -> &'static str {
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

#[cfg(test)]
mod tests {
    use super::super::task::{DEFAULT_TASK_TIMEOUT_SECONDS, Resource};
    use super::*;

    #[test]
    fn lambda_を呼ぶ_task_を読む() {
        let definition = parse(
            r#"{
              "StartAt": "Invoke",
              "TimeoutSeconds": 840,
              "States": {
                "Invoke": {
                  "Type": "Task",
                  "Resource": "arn:aws:states:::lambda:invoke",
                  "Parameters": {"FunctionName": "arn:aws:lambda:us-east-1:123456789012:function:example", "Payload.$": "$"},
                  "OutputPath": "$.Payload",
                  "Retry": [{"ErrorEquals": ["Lambda.ServiceException"], "IntervalSeconds": 2, "MaxAttempts": 6, "BackoffRate": 2}],
                  "End": true
                }
              }
            }"#,
        )
        .unwrap();
        assert_eq!(definition.timeout_seconds, Some(840));
        let StateKind::Task(task) = &definition.states["Invoke"].kind else {
            panic!("Task のはず");
        };
        assert_eq!(task.resource, Resource::LambdaInvoke);
        assert_eq!(task.retry[0].max_attempts, 6);
        assert_eq!(task.timeout_seconds, DEFAULT_TASK_TIMEOUT_SECONDS);
    }

    #[test]
    fn 実行できない定義は読み込みで弾く() {
        let cases = [
            ("{", "INVALID_JSON_DESCRIPTION"),
            (
                r#"{"States": {"A": {"Type": "Succeed"}}}"#,
                "'StartAt' is required",
            ),
            (
                r#"{"StartAt": "B", "States": {"A": {"Type": "Succeed"}}}"#,
                "missing 'Next' target: B",
            ),
            (
                r#"{"StartAt": "A", "States": {"A": {"Type": "Pass"}}}"#,
                "either 'Next' or 'End'",
            ),
            (
                r#"{"StartAt": "A", "States": {"A": {"Type": "Pass", "Next": "Z"}}}"#,
                "missing 'Next' target: Z",
            ),
            (
                r#"{"StartAt": "A", "States": {"A": {"Type": "Parallel", "Branches": [], "End": true}}}"#,
                "UNSUPPORTED_BY_SFN_LOCAL: the state type 'Parallel'",
            ),
            (
                r#"{"StartAt": "A", "States": {"A": {"Type": "Choice", "Choices": [{"Variable": "$.a", "IsPresent": true, "Next": "Z"}]}}}"#,
                "missing 'Next' target: Z at /States/A",
            ),
            (
                r#"{"StartAt": "A", "States": {"A": {"Type": "Choice", "Choices": [{"Variable": "$.a", "IsPresent": true, "Next": "A"}], "Default": "Y"}}}"#,
                "missing 'Next' target: Y at /States/A",
            ),
            // Choice の知らないフィールドの検査より先に、未対応として弾く。
            (
                r#"{"StartAt": "A", "States": {"A": {"Type": "Choice", "Choices": [{"Variable": "$.a", "IsPresent": true, "Next": "A"}], "Assign": {}}}}"#,
                "UNSUPPORTED_BY_SFN_LOCAL: the field 'Assign'",
            ),
            (
                r#"{"StartAt": "A", "States": {"A": {"Type": "Task", "Resource": "arn:aws:states:::sqs:sendMessage", "End": true}}}"#,
                "UNSUPPORTED_BY_SFN_LOCAL: the resource",
            ),
            (
                r#"{"StartAt": "A", "States": {"A": {"Type": "Task", "Resource": "arn:aws:states:::lambda:invoke", "End": true}}}"#,
                "'FunctionName' is required",
            ),
            (
                r#"{"StartAt": "A", "QueryLanguage": "JSONata", "States": {"A": {"Type": "Succeed"}}}"#,
                "UNSUPPORTED_BY_SFN_LOCAL: JSONata",
            ),
            (
                r#"{"StartAt": "A", "States": {"A": {"Type": "Pass", "ResultPath": "$.a[0]", "End": true}}}"#,
                "'ResultPath' must be",
            ),
        ];
        for (text, expected) in cases {
            let error = parse(text).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
    }
}
