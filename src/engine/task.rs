//! Task ステート。Lambda を呼び、ResultSelector・ResultPath・OutputPath を掛け、失敗は Retry・Catch で扱う。

use std::time::Duration;

use serde_json::{Value, json};

use crate::asl::definition::State;
use crate::asl::path::render_template;
use crate::asl::task::{Catcher, Resource, Retrier, Task};

use super::lambda::Lambda;
use super::{Context, Failure, RUNTIME, Terminal, apply_result_path, input_of, output_of};

const TIMEOUT: &str = "States.Timeout";

pub(super) enum TaskOutcome {
    Done(Value),
    Caught(Value, String),
}

pub(super) async fn run_task(
    lambda: &Lambda,
    task: &Task,
    state: &State,
    name: &str,
    context: &Context<'_>,
    entered_ms: i64,
    input: &Value,
) -> Result<TaskOutcome, Terminal> {
    let effective = input_of(state, input, &context.object(name, entered_ms, 0))?;
    let mut attempts = vec![0u64; task.retry.len()];
    let mut retry_count = 0;

    let failure = loop {
        let object = context.object(name, entered_ms, retry_count);
        let parameters = match &task.parameters {
            Some(template) => {
                render_template(template, &effective, &object).map_err(Failure::runtime)?
            }
            None => effective.clone(),
        };
        let attempt = tokio::time::timeout(
            Duration::from_secs(task.timeout_seconds),
            invoke(lambda, &task.resource, &parameters),
        )
        .await
        .unwrap_or_else(|_| Err(Failure::new(TIMEOUT, "Task timed out.")));

        let failure = match attempt {
            Ok(result) => {
                let selected = match &task.result_selector {
                    Some(template) => {
                        render_template(template, &result, &object).map_err(Failure::runtime)?
                    }
                    None => result,
                };
                let merged = apply_result_path(&task.result_path, input.clone(), selected)?;
                return Ok(TaskOutcome::Done(output_of(state, merged, &object)?));
            }
            Err(failure) if failure.error == RUNTIME => return Err(failure.into()),
            Err(failure) => failure,
        };

        match retry_delay(&task.retry, &mut attempts, &failure.error) {
            Some(delay) => {
                tokio::time::sleep(delay).await;
                retry_count += 1;
            }
            None => break failure,
        }
    };

    match find_catcher(&task.catch, &failure.error) {
        Some(catcher) => {
            let merged =
                apply_result_path(&catcher.result_path, input.clone(), failure.to_output())?;
            Ok(TaskOutcome::Caught(merged, catcher.next.clone()))
        }
        None => Err(failure.into()),
    }
}

async fn invoke(
    lambda: &Lambda,
    resource: &Resource,
    parameters: &Value,
) -> Result<Value, Failure> {
    match resource {
        Resource::LambdaInvoke => {
            let function = parameters
                .get("FunctionName")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    Failure::runtime("'FunctionName' in 'Parameters' must be a string".into())
                })?;
            let invocation_type = parameters.get("InvocationType").and_then(Value::as_str);
            let invocation = lambda
                .invoke(function, parameters.get("Payload"), invocation_type)
                .await?;
            // 本物はほかに SdkHttpMetadata と SdkResponseMetadata を付ける（sfn-local は付けない）。
            Ok(json!({
                "ExecutedVersion": invocation.executed_version,
                "Payload": invocation.payload,
                "StatusCode": invocation.status,
            }))
        }
        Resource::LambdaFunction(function) => Ok(lambda
            .invoke(function, Some(parameters), None)
            .await?
            .payload),
    }
}

/// 次の再試行までの待ち時間。再試行しないなら `None`。最初に一致した Retrier だけを見る（ASL の仕様）。
fn retry_delay(retriers: &[Retrier], attempts: &mut [u64], error: &str) -> Option<Duration> {
    let index = retriers
        .iter()
        .position(|retrier| matches_any(&retrier.error_equals, error))?;
    let retrier = &retriers[index];
    let count = attempts[index];
    if count >= retrier.max_attempts {
        return None;
    }
    attempts[index] += 1;
    let mut seconds = retrier.interval_seconds as f64 * retrier.backoff_rate.powi(count as i32);
    if let Some(max) = retrier.max_delay_seconds {
        seconds = seconds.min(max as f64);
    }
    Some(Duration::from_secs_f64(seconds))
}

fn find_catcher<'a>(catchers: &'a [Catcher], error: &str) -> Option<&'a Catcher> {
    catchers
        .iter()
        .find(|catcher| matches_any(&catcher.error_equals, error))
}

/// `States.ALL` は States.Runtime 以外のすべて、`States.TaskFailed` は States.Timeout 以外のすべてに一致する。
fn matches_any(names: &[String], error: &str) -> bool {
    names.iter().any(|name| match name.as_str() {
        "States.ALL" => error != RUNTIME,
        "States.TaskFailed" => error != RUNTIME && error != TIMEOUT,
        other => other == error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retrier(
        errors: &[&str],
        interval: u64,
        max: u64,
        rate: f64,
        max_delay: Option<u64>,
    ) -> Retrier {
        Retrier {
            error_equals: errors.iter().map(|e| e.to_string()).collect(),
            interval_seconds: interval,
            max_attempts: max,
            backoff_rate: rate,
            max_delay_seconds: max_delay,
        }
    }

    #[test]
    fn 再試行の間隔は倍率で伸び_上限で止まる() {
        let retriers = [retrier(&["Lambda.ServiceException"], 2, 3, 2.0, Some(5))];
        let mut attempts = [0];
        let delays: Vec<_> =
            std::iter::from_fn(|| retry_delay(&retriers, &mut attempts, "Lambda.ServiceException"))
                .collect();
        assert_eq!(
            delays,
            [
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(5)
            ]
        );
    }

    #[test]
    fn 最初に一致した_retrier_だけを数える() {
        let retriers = [
            retrier(&["A"], 1, 0, 2.0, None),
            retrier(&["States.ALL"], 1, 5, 2.0, None),
        ];
        let mut attempts = [0, 0];
        assert_eq!(retry_delay(&retriers, &mut attempts, "A"), None);
        assert!(retry_delay(&retriers, &mut attempts, "B").is_some());
    }

    #[test]
    fn states_all_と_task_failed_の一致の範囲() {
        let all = ["States.ALL".to_string()];
        let task_failed = ["States.TaskFailed".to_string()];
        assert!(matches_any(&all, "Lambda.ServiceException"));
        assert!(matches_any(&all, TIMEOUT));
        assert!(!matches_any(&all, RUNTIME));
        assert!(matches_any(&task_failed, "Boom"));
        assert!(!matches_any(&task_failed, TIMEOUT));
    }
}
