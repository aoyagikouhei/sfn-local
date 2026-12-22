//! Task ステート（Resource・Retry・Catch）の定義の読み込み。

use serde_json::{Map, Value};

use super::fields::{optional_u64, required_str, result_path, schema, template, unsupported};
use super::path::Path;

/// Task の既定のタイムアウト（ASL の仕様の既定値）。
pub const DEFAULT_TASK_TIMEOUT_SECONDS: u64 = 99_999_999;

#[derive(Debug, Clone)]
pub struct Task {
    pub resource: Resource,
    pub parameters: Option<Value>,
    pub result_selector: Option<Value>,
    /// `None` は `ResultPath: null`（結果を捨てて入力をそのまま渡す）。
    pub result_path: Option<Path>,
    /// `None` は `TimeoutSeconds` を書いていない（[`DEFAULT_TASK_TIMEOUT_SECONDS`] で動かす）。
    pub timeout_seconds: Option<u64>,
    pub retry: Vec<Retrier>,
    pub catch: Vec<Catcher>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resource {
    /// `arn:aws:states:::lambda:invoke`（最適化された統合）。結果は `Payload` などで包まれる。
    LambdaInvoke,
    /// Lambda の関数の ARN を直に書いたもの。結果は関数の戻り値そのもの。
    LambdaFunction(String),
}

#[derive(Debug, Clone)]
pub struct Retrier {
    pub error_equals: Vec<String>,
    pub interval_seconds: u64,
    pub max_attempts: u64,
    pub backoff_rate: f64,
    pub max_delay_seconds: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Catcher {
    pub error_equals: Vec<String>,
    pub next: String,
    pub result_path: Option<Path>,
}

pub(super) fn parse_task(raw: &Map<String, Value>, pointer: &str) -> Result<Task, String> {
    let resource_text = required_str(raw, "Resource", pointer)?;
    let resource = resource(&resource_text)
        .ok_or_else(|| unsupported(&format!("the resource '{resource_text}'"), pointer))?;
    let parameters = template(raw, "Parameters", pointer)?;
    if resource == Resource::LambdaInvoke {
        let has_function = parameters
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|map| {
                map.contains_key("FunctionName") || map.contains_key("FunctionName.$")
            });
        if !has_function {
            return Err(schema(
                "the field 'FunctionName' is required in 'Parameters'",
                pointer,
            ));
        }
    }

    Ok(Task {
        resource,
        parameters,
        result_selector: template(raw, "ResultSelector", pointer)?,
        result_path: result_path(raw, pointer)?,
        timeout_seconds: optional_u64(raw, "TimeoutSeconds", pointer)?,
        retry: retriers(raw, pointer)?,
        catch: catchers(raw, pointer)?,
    })
}

/// `Retry`。Map も使う。
pub(super) fn retriers(raw: &Map<String, Value>, pointer: &str) -> Result<Vec<Retrier>, String> {
    match raw.get("Retry") {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, item)| parse_retrier(item, &format!("{pointer}/Retry/{i}")))
            .collect(),
        Some(_) => Err(schema("'Retry' must be an array", pointer)),
    }
}

/// `Catch`。Map も使う。
pub(super) fn catchers(raw: &Map<String, Value>, pointer: &str) -> Result<Vec<Catcher>, String> {
    match raw.get("Catch") {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, item)| parse_catcher(item, &format!("{pointer}/Catch/{i}")))
            .collect(),
        Some(_) => Err(schema("'Catch' must be an array", pointer)),
    }
}

/// 対応する Task の Resource。コールバック（`.waitForTaskToken`）や `.sync` は未対応。
fn resource(text: &str) -> Option<Resource> {
    let parts: Vec<&str> = text.split(':').collect();
    match parts.as_slice() {
        ["arn", _, "states", "", "", "lambda", "invoke"] => Some(Resource::LambdaInvoke),
        ["arn", _, "lambda", _, _, "function", _, ..] if parts.len() <= 8 => {
            Some(Resource::LambdaFunction(text.to_string()))
        }
        _ => None,
    }
}

fn parse_retrier(raw: &Value, pointer: &str) -> Result<Retrier, String> {
    let Value::Object(raw) = raw else {
        return Err(schema("a retrier must be a JSON object", pointer));
    };
    Ok(Retrier {
        error_equals: error_equals(raw, pointer)?,
        interval_seconds: optional_u64(raw, "IntervalSeconds", pointer)?.unwrap_or(1),
        max_attempts: optional_u64(raw, "MaxAttempts", pointer)?.unwrap_or(3),
        backoff_rate: match raw.get("BackoffRate") {
            None => 2.0,
            Some(value) => value
                .as_f64()
                .filter(|rate| *rate >= 1.0)
                .ok_or_else(|| schema("'BackoffRate' must be a number >= 1.0", pointer))?,
        },
        max_delay_seconds: optional_u64(raw, "MaxDelaySeconds", pointer)?,
    })
}

fn parse_catcher(raw: &Value, pointer: &str) -> Result<Catcher, String> {
    let Value::Object(raw) = raw else {
        return Err(schema("a catcher must be a JSON object", pointer));
    };
    Ok(Catcher {
        error_equals: error_equals(raw, pointer)?,
        next: required_str(raw, "Next", pointer)?,
        result_path: result_path(raw, pointer)?,
    })
}

fn error_equals(raw: &Map<String, Value>, pointer: &str) -> Result<Vec<String>, String> {
    let names: Option<Vec<String>> =
        raw.get("ErrorEquals")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            });
    match names {
        Some(names) if !names.is_empty() => Ok(names),
        _ => Err(schema(
            "'ErrorEquals' must be a non-empty array of strings",
            pointer,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lambda_の関数の_arn_を直に書いた_resource_を読む() {
        assert_eq!(
            resource("arn:aws:lambda:us-east-1:123456789012:function:example:live"),
            Some(Resource::LambdaFunction(
                "arn:aws:lambda:us-east-1:123456789012:function:example:live".into()
            ))
        );
        assert_eq!(
            resource("arn:aws:states:::lambda:invoke.waitForTaskToken"),
            None
        );
    }
}
