//! 実行の履歴のイベント。種類の名前と詳細の形は 2026-12-22 に実測したもの（docs/dev/measurements-2026-12-22-history.md）。

use serde_json::{Map, Value, json};

use crate::asl::task::Resource;
use crate::store::Status;

/// 履歴の 1 件。`id` は 1 からの連番で、並びの中の位置と同じ。
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub id: u64,
    pub previous_id: u64,
    pub at_ms: i64,
    pub body: Body,
}

/// イベントの種類と詳細。
#[derive(Debug, Clone, PartialEq)]
pub struct Body {
    pub kind: String,
    /// `None` は、詳細のキーごと無い種類。
    pub details: Option<Map<String, Value>>,
}

impl Body {
    fn new(kind: impl Into<String>, details: Value) -> Self {
        let details = match details {
            Value::Object(map) => Some(map),
            _ => None,
        };
        Self {
            kind: kind.into(),
            details,
        }
    }

    pub fn execution_started(input: &str, role_arn: &str) -> Self {
        Self::new(
            "ExecutionStarted",
            json!({ "input": input, "roleArn": role_arn }),
        )
    }

    /// 実行の終わり。RUNNING なら `None`。
    pub fn execution_ended(status: &Status) -> Option<Self> {
        Some(match status {
            Status::Running => return None,
            Status::Succeeded { output, .. } => {
                Self::new("ExecutionSucceeded", json!({ "output": output }))
            }
            Status::Failed { error, cause, .. } => Self::new(
                "ExecutionFailed",
                failure(error.as_deref(), cause.as_deref()),
            ),
            Status::Aborted { error, cause, .. } => Self::new(
                "ExecutionAborted",
                failure(error.as_deref(), cause.as_deref()),
            ),
            Status::TimedOut { .. } => {
                Self::new("ExecutionTimedOut", failure(Some("States.Timeout"), None))
            }
        })
    }

    /// `state_type` は定義の `Type`。
    pub fn state_entered(state_type: &str, name: &str, input: &Value) -> Self {
        Self::new(
            format!("{state_type}StateEntered"),
            json!({ "name": name, "input": input.to_string() }),
        )
    }

    pub fn state_exited(state_type: &str, name: &str, output: &Value) -> Self {
        Self::new(
            format!("{state_type}StateExited"),
            json!({ "name": name, "output": output.to_string() }),
        )
    }

    /// `parameters` は Parameters を解いた後の値。`timeout_seconds` は定義に書いてあるときだけ渡す。
    pub fn task_scheduled(
        resource: &Resource,
        region: &str,
        parameters: &Value,
        timeout_seconds: Option<u64>,
    ) -> Self {
        let parameters = parameters.to_string();
        let mut details = match resource {
            Resource::LambdaInvoke => json!({ "region": region, "parameters": parameters }),
            Resource::LambdaFunction(arn) => json!({ "resource": arn, "input": parameters }),
        };
        if let Some(seconds) = timeout_seconds {
            details["timeoutInSeconds"] = json!(seconds);
        }
        Self::task(resource, "Scheduled", details)
    }

    pub fn task_started(resource: &Resource) -> Self {
        let details = match resource {
            Resource::LambdaInvoke => json!({}),
            Resource::LambdaFunction(_) => Value::Null,
        };
        Self::task(resource, "Started", details)
    }

    pub fn task_succeeded(resource: &Resource, output: &Value) -> Self {
        Self::task(
            resource,
            "Succeeded",
            json!({ "output": output.to_string() }),
        )
    }

    pub fn task_failed(resource: &Resource, error: &str, cause: Option<&str>) -> Self {
        Self::task(resource, "Failed", failure(Some(error), cause))
    }

    pub fn task_timed_out(resource: &Resource, error: &str) -> Self {
        Self::task(resource, "TimedOut", failure(Some(error), None))
    }

    /// `lambda:invoke` は `Task…`、関数の ARN を直に書いた Task は `LambdaFunction…`。
    fn task(resource: &Resource, suffix: &str, mut details: Value) -> Self {
        match resource {
            Resource::LambdaInvoke => {
                details["resourceType"] = json!("lambda");
                details["resource"] = json!("invoke");
                Self::new(format!("Task{suffix}"), details)
            }
            Resource::LambdaFunction(_) => Self::new(format!("LambdaFunction{suffix}"), details),
        }
    }

    pub fn map_state_started(length: usize) -> Self {
        Self::new("MapStateStarted", json!({ "length": length }))
    }

    pub fn map_state_succeeded() -> Self {
        Self::new("MapStateSucceeded", Value::Null)
    }

    pub fn map_state_failed() -> Self {
        Self::new("MapStateFailed", Value::Null)
    }

    /// INLINE の子の始まりと終わり。`outcome` は `Started`・`Succeeded`・`Failed`、`name` は Map ステートの名前。
    pub fn map_iteration(outcome: &str, name: &str, index: usize) -> Self {
        Self::new(
            format!("MapIteration{outcome}"),
            json!({ "name": name, "index": index }),
        )
    }

    pub fn map_run_started(arn: &str) -> Self {
        Self::new("MapRunStarted", json!({ "mapRunArn": arn }))
    }

    pub fn map_run_succeeded() -> Self {
        Self::new("MapRunSucceeded", Value::Null)
    }

    pub fn map_run_failed(error: &str, cause: Option<&str>) -> Self {
        Self::new("MapRunFailed", failure(Some(error), cause))
    }

    /// 応答の中で詳細を置くキー。`…StateEntered` と `…StateExited` は、ステートの種類によらず同じ。
    pub fn details_key(&self) -> String {
        let name = ["StateEntered", "StateExited"]
            .into_iter()
            .find(|suffix| self.kind.ends_with(suffix))
            .unwrap_or(&self.kind);
        // 種類の名前は ASCII だけ。
        format!(
            "{}{}EventDetails",
            name[..1].to_ascii_lowercase(),
            &name[1..]
        )
    }
}

/// 無いものはキーごと無い。
fn failure(error: Option<&str>, cause: Option<&str>) -> Value {
    let mut details = Map::new();
    if let Some(error) = error {
        details.insert("error".into(), json!(error));
    }
    if let Some(cause) = cause {
        details.insert("cause".into(), json!(cause));
    }
    details.into()
}
