//! Task ステート。Lambda を呼び、ResultSelector・ResultPath・OutputPath を掛け、失敗は Retry・Catch で扱う。

use std::time::Duration;

use serde_json::{Value, json};

use crate::asl::definition::State;
use crate::asl::path::render_template;
use crate::asl::task::{Resource, Task};

use super::lambda::{CauseText, Lambda};
use super::retry::{Outcome, Retries, TIMEOUT, catch};
use super::{Failure, RUNTIME, Run, Terminal, finish, input_of};

pub(super) async fn run_task(
    run: &Run<'_>,
    task: &Task,
    state: &State,
    name: &str,
    entered_ms: i64,
    input: &Value,
) -> Result<Outcome, Terminal> {
    let effective = input_of(state, input, &run.context.object(name, entered_ms, 0))?;
    let mut retries = Retries::new(&task.retry);

    let failure = loop {
        let object = run.context.object(name, entered_ms, retries.count);
        let parameters = match &task.parameters {
            Some(template) => {
                render_template(template, &effective, &object).map_err(Failure::runtime)?
            }
            None => effective.clone(),
        };
        let attempt = tokio::time::timeout(
            Duration::from_secs(task.timeout_seconds),
            invoke(run.lambda, &task.resource, &parameters),
        )
        .await
        // 時間切れに cause は無い（2026-12-22 実測）。
        .unwrap_or_else(|_| {
            Err(Failure {
                error: TIMEOUT.into(),
                cause: None,
            })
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

        if !retries.wait(run, &failure).await {
            break failure;
        }
    };
    catch(&task.catch, failure, input)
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
        Resource::LambdaFunction(function) => Ok(lambda
            .invoke(function, Some(parameters), None, CauseText::AsReturned)
            .await?
            .payload),
    }
}
