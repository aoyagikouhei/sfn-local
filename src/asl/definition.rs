//! ASL（Amazon States Language）の定義の読み込み。sfn-local が実行できない定義は、読み込みの時点で
//! `UNSUPPORTED_BY_SFN_LOCAL` として弾く（実行してから途中で止まるより、原因が近い）。

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use super::choice::{Choice, parse_choice};
use super::fail::{Fail, parse_fail};
use super::fields::{
    optional_str, optional_u64, path, required_str, result_path, schema, template, unsupported,
};
use super::map::{MapState, parse_map};
use super::path::Path;
use super::task::{Task, parse_task};
use super::wait::{Wait, parse_wait};

#[derive(Debug, Clone)]
pub struct Definition {
    pub flow: Flow,
    /// トップレベルの TimeoutSeconds。超えた実行は TIMED_OUT になる。
    pub timeout_seconds: Option<u64>,
}

/// `StartAt` と `States` の組。`Next` の先はこの中だけで探す。
#[derive(Debug, Clone)]
pub struct Flow {
    pub start_at: String,
    pub states: HashMap<String, State>,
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
    Map(Box<MapState>),
    Succeed,
    Fail(Fail),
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
    let definition = Definition {
        timeout_seconds: optional_u64(&root, "TimeoutSeconds", "")?,
        flow: parse_flow(&root, "")?,
    };
    check_unique_names(&definition.flow, &mut HashSet::new())?;
    Ok(definition)
}

/// ステート名は、入れ子の中も含めた定義の全体で一意（ASL の仕様。本物の文言は未実測）。
fn check_unique_names<'a>(flow: &'a Flow, seen: &mut HashSet<&'a str>) -> Result<(), String> {
    for (name, state) in &flow.states {
        if !seen.insert(name) {
            let message = format!("the state name '{name}' is used more than once");
            return Err(schema(&message, ""));
        }
        if let StateKind::Map(map) = &state.kind {
            check_unique_names(&map.processor, seen)?;
        }
    }
    Ok(())
}

/// `pointer` は `StartAt` と `States` を持つ object の位置（いちばん外なら空）。
pub(super) fn parse_flow(raw: &Map<String, Value>, pointer: &str) -> Result<Flow, String> {
    let start_at = required_str(raw, "StartAt", pointer)?;
    let Some(Value::Object(raw_states)) = raw.get("States") else {
        return Err(schema(
            "the field 'States' is required and must be an object",
            pointer,
        ));
    };
    if raw_states.is_empty() {
        return Err(schema(
            "the field 'States' must not be empty",
            &format!("{pointer}/States"),
        ));
    }

    let mut states = HashMap::new();
    for (name, raw) in raw_states {
        let pointer = format!("{pointer}/States/{name}");
        let Value::Object(raw) = raw else {
            return Err(schema("a state must be a JSON object", &pointer));
        };
        states.insert(name.clone(), parse_state(raw, &pointer)?);
    }

    if !states.contains_key(&start_at) {
        return Err(schema(
            &format!("missing 'Next' target: {start_at}"),
            &format!("{pointer}/StartAt"),
        ));
    }
    for (name, state) in &states {
        let mut targets: Vec<&String> = state.next.iter().collect();
        match &state.kind {
            StateKind::Task(task) => {
                targets.extend(task.catch.iter().map(|catcher| &catcher.next));
            }
            StateKind::Map(map) => {
                targets.extend(map.catch.iter().map(|catcher| &catcher.next));
            }
            StateKind::Choice(choice) => targets.extend(choice.targets()),
            StateKind::Pass { .. }
            | StateKind::Wait(_)
            | StateKind::Succeed
            | StateKind::Fail(_) => {}
        }
        for target in targets {
            if !states.contains_key(target) {
                return Err(schema(
                    &format!("missing 'Next' target: {target}"),
                    &format!("{pointer}/States/{name}"),
                ));
            }
        }
    }

    Ok(Flow { start_at, states })
}

fn parse_state(raw: &Map<String, Value>, pointer: &str) -> Result<State, String> {
    let is_map = raw.get("Type").and_then(Value::as_str) == Some("Map");
    for field in ["Assign", "Arguments", "Output", "Items", "ItemSelector"] {
        if raw.contains_key(field) && !(is_map && field == "ItemSelector") {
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
        "Fail" => StateKind::Fail(parse_fail(raw, pointer)?),
        "Choice" => StateKind::Choice(parse_choice(raw, pointer)?),
        "Wait" => StateKind::Wait(parse_wait(raw, pointer)?),
        "Map" => StateKind::Map(Box::new(parse_map(raw, pointer)?)),
        "Parallel" => {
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
        StateKind::Succeed | StateKind::Fail(_) | StateKind::Choice(_)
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

    let (input_path, output_path) = if matches!(kind, StateKind::Fail(_)) {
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
        let StateKind::Task(task) = &definition.flow.states["Invoke"].kind else {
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
