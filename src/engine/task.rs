//! Task ステート。Lambda を呼び、ResultSelector・ResultPath・OutputPath を掛け、失敗は Retry・Catch で扱う。

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::asl::definition::State;
use crate::asl::path::render_template;
use crate::asl::reason::Reason;
use crate::asl::task::{DEFAULT_TASK_TIMEOUT_SECONDS, Resource, Task};
use crate::history::Body;

use super::lambda::{CauseText, Lambda};
use super::retry::{Outcome, Retries, TIMEOUT, catch};
use super::trail::Trail;
use super::{Failure, Halt, RUNTIME, Run, RuntimeError, finish, input_of};

pub(super) async fn run_task(
    run: &Run<'_>,
    trail: &mut Trail<'_>,
    task: &Task,
    state: &State,
    name: &str,
    entered_ms: i64,
    input: &Value,
) -> Result<Outcome, Halt> {
    let effective = input_of(state, input, &run.context.object(name, entered_ms, 0))?;
    let mut retries = Retries::new(&task.retry);

    let failure = loop {
        let object = run.context.object(name, entered_ms, retries.count);
        let parameters = match &task.parameters {
            Some(template) => {
                render_template(template, &effective, &object).map_err(RuntimeError)?
            }
            None => effective.clone(),
        };
        let resource = &task.resource;
        let function = function(resource, &parameters)?;
        trail.record(Body::task_scheduled(
            resource,
            run.context.region(),
            &parameters,
            task.timeout_seconds,
        ));
        trail.record(Body::task_started(resource));
        let limit = task.timeout_seconds.unwrap_or(DEFAULT_TASK_TIMEOUT_SECONDS);
        let started = Instant::now();
        let attempt = tokio::time::timeout(
            Duration::from_secs(limit),
            invoke(run.lambda, resource, function, &parameters),
        )
        .await;
        let ms = started.elapsed().as_millis();
        let attempt = match attempt {
            Ok(Ok(result)) => {
                trail.record(Body::task_succeeded(resource, &result));
                Ok(result)
            }
            Ok(Err(failure)) => {
                let cause = failure.cause.as_ref().map(Reason::text);
                trail.record(Body::task_failed(resource, &failure.error, cause));
                Err(failure)
            }
            // 時間切れに cause は無い（2026-12-22 実測）。
            Err(_) => {
                trail.record(Body::task_timed_out(resource, TIMEOUT));
                Err(Failure {
                    error: TIMEOUT.into(),
                    cause: None,
                })
            }
        };
        let event = match &attempt {
            Ok(_) => "LambdaSucceeded",
            Err(_) => "LambdaFailed",
        };
        trail.log.write(event, |line| {
            line.text("state", name);
            line.text("function", function);
            line.plain("ms", ms);
            if let Err(failure) = &attempt {
                line.failure(failure);
            }
        });

        let failure = match attempt {
            Ok(result) => {
                let (selector, path) = (&task.result_selector, &task.result_path);
                let output = finish(state, selector, path, input, result, &object)?;
                return Ok(Outcome::Done(output));
            }
            Err(failure) if failure.error == RUNTIME => return Err(failure.into()),
            Err(failure) => failure,
        };

        if !retries.wait(run, &trail.log, name, &failure).await {
            break failure;
        }
    };
    catch(&task.catch, failure, input, &trail.log, name)
}

/// 呼ぶ関数。`FunctionName` が文字列でなければ、呼び出しを始める前に失敗する。
fn function<'a>(resource: &'a Resource, parameters: &'a Value) -> Result<&'a str, RuntimeError> {
    match resource {
        Resource::LambdaInvoke => parameters
            .get("FunctionName")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                RuntimeError(
                    "'FunctionName' in 'Parameters' must be a string"
                        .to_string()
                        .into(),
                )
            }),
        Resource::LambdaFunction(function) => Ok(function),
    }
}

async fn invoke(
    lambda: &Lambda,
    resource: &Resource,
    function: &str,
    parameters: &Value,
) -> Result<Value, Failure> {
    match resource {
        Resource::LambdaInvoke => {
            let invocation_type = parameters.get("InvocationType").and_then(Value::as_str);
            let invocation = lambda
                .invoke(
                    function,
                    parameters.get("Payload"),
                    invocation_type,
                    CauseText::Compact,
                )
                .await?;
            // 本物はほかに SdkHttpMetadata と SdkResponseMetadata を付ける（sfn-local は付けない）。
            Ok(json!({
                "ExecutedVersion": invocation.executed_version,
                "Payload": invocation.payload,
                "StatusCode": invocation.status,
            }))
        }
        Resource::LambdaFunction(_) => Ok(lambda
            .invoke(function, Some(parameters), None, CauseText::AsReturned)
            .await?
            .payload),
    }
}
