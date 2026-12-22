//! 実行エンジン。ステートを順にたどり、Task で Lambda を呼ぶ。実行ごとに 1 つの tokio タスクで動く。Task ステートの実行は `task`、Wait ステートは `wait`。

pub mod executions;
pub mod lambda;
mod task;
mod wait;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::asl::definition::{Definition, State, StateKind};
use crate::asl::path::{Path, render_template};
use crate::store::{Execution, StateMachine, Status, Store};
use crate::time::{iso8601, now_millis};

use self::executions::Executions;
use self::lambda::Lambda;
use self::task::{TaskOutcome, run_task};
use self::wait::run_wait;

/// ステートの失敗（`Error` と `Cause`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub error: String,
    pub cause: Option<String>,
}

impl Failure {
    pub fn new(error: &str, cause: &str) -> Self {
        Self::with_cause(error, cause.to_string())
    }

    pub fn with_cause(error: &str, cause: String) -> Self {
        Self {
            error: error.to_string(),
            cause: Some(cause),
        }
    }

    /// Retry・Catch では拾えず、実行ごと失敗させるエラー（ASL の仕様）。
    fn runtime(cause: String) -> Self {
        Self::with_cause(RUNTIME, cause)
    }

    /// Catch が ResultPath に渡すエラーの object。
    fn to_output(&self) -> Value {
        let mut output = json!({ "Error": self.error });
        if let Some(cause) = &self.cause {
            output["Cause"] = Value::String(cause.clone());
        }
        output
    }
}

const RUNTIME: &str = "States.Runtime";
const NO_CHOICE_MATCHED: &str = "States.NoChoiceMatched";

/// 実行を始める。StartExecution の応答は待たずに返す。
pub fn spawn(
    executions: &Executions,
    store: Arc<Store>,
    lambda: Arc<Lambda>,
    state_machine: StateMachine,
    execution: Execution,
) {
    executions.spawn(async move {
        let status = run(&lambda, &state_machine, &execution).await;
        store.finish(&execution.arn, status);
    });
}

async fn run(lambda: &Lambda, state_machine: &StateMachine, execution: &Execution) -> Status {
    let definition = &state_machine.definition;
    let input: Value = serde_json::from_str(&execution.input).unwrap_or(Value::Null);
    let context = Context {
        state_machine,
        execution,
    };
    let walk = walk(lambda, definition, &context, input);

    let result = match definition.timeout_seconds {
        Some(seconds) => match tokio::time::timeout(Duration::from_secs(seconds), walk).await {
            Ok(result) => result,
            // 本物の stopDate は startDate + TimeoutSeconds ちょうど。error / cause は返らない（2026-09-08 実測）。
            Err(_) => {
                return Status::TimedOut {
                    stop_ms: execution.start_ms + seconds as i64 * 1000,
                };
            }
        },
        None => walk.await,
    };

    let stop_ms = now_millis();
    match result {
        Ok(output) => Status::Succeeded {
            stop_ms,
            output: output.to_string(),
        },
        Err(Terminal::Failed { error, cause }) => Status::Failed {
            stop_ms,
            error,
            cause,
        },
    }
}

/// 実行が失敗で終わる理由。Fail ステートは Error / Cause を省略できる。
enum Terminal {
    Failed {
        error: Option<String>,
        cause: Option<String>,
    },
}

impl From<Failure> for Terminal {
    fn from(failure: Failure) -> Self {
        Terminal::Failed {
            error: Some(failure.error),
            cause: failure.cause,
        }
    }
}

struct Context<'a> {
    state_machine: &'a StateMachine,
    execution: &'a Execution,
}

impl Context<'_> {
    /// コンテキストオブジェクト（`$$`）。
    fn object(&self, state_name: &str, entered_ms: i64, retry_count: u64) -> Value {
        json!({
            "Execution": {
                "Id": self.execution.arn,
                "Input": serde_json::from_str::<Value>(&self.execution.input).unwrap_or(Value::Null),
                "Name": self.execution.name,
                "RoleArn": self.state_machine.role_arn,
                "StartTime": iso8601(self.execution.start_ms),
            },
            "StateMachine": {
                "Id": self.state_machine.arn,
                "Name": self.state_machine.name,
            },
            "State": {
                "Name": state_name,
                "EnteredTime": iso8601(entered_ms),
                "RetryCount": retry_count,
            },
        })
    }
}

async fn walk(
    lambda: &Lambda,
    definition: &Definition,
    context: &Context<'_>,
    mut input: Value,
) -> Result<Value, Terminal> {
    let mut name = definition.start_at.clone();
    loop {
        // Pass と Choice だけのループには待ちが無い。ここで譲らないと、TimeoutSeconds も、ほかの実行も動かない。
        tokio::task::yield_now().await;
        let state = &definition.states[&name];
        let entered_ms = now_millis();
        let object = context.object(&name, entered_ms, 0);
        let (output, next) = match &state.kind {
            StateKind::Fail { error, cause } => {
                return Err(Terminal::Failed {
                    error: error.clone(),
                    cause: cause.clone(),
                });
            }
            StateKind::Succeed => {
                let effective = input_of(state, &input, &object)?;
                (output_of(state, effective, &object)?, None)
            }
            StateKind::Wait(wait) => {
                let effective = input_of(state, &input, &object)?;
                run_wait(wait, &effective).await?;
                (output_of(state, effective, &object)?, state.next.clone())
            }
            StateKind::Choice(choice) => {
                let effective = input_of(state, &input, &object)?;
                let next = choice
                    .select(&effective, &object)
                    .map_err(Failure::runtime)?
                    .ok_or_else(|| no_choice_matched(&name))?
                    .to_string();
                (output_of(state, effective, &object)?, Some(next))
            }
            StateKind::Pass {
                result,
                parameters,
                result_path,
            } => {
                let effective = input_of(state, &input, &object)?;
                let result = match (result, parameters) {
                    (Some(result), _) => result.clone(),
                    (None, Some(parameters)) => render_template(parameters, &effective, &object)
                        .map_err(Failure::runtime)?,
                    (None, None) => effective,
                };
                let merged = apply_result_path(result_path, input.clone(), result)?;
                (output_of(state, merged, &object)?, state.next.clone())
            }
            StateKind::Task(task) => {
                match run_task(lambda, task, state, &name, context, entered_ms, &input).await? {
                    TaskOutcome::Done(output) => (output, state.next.clone()),
                    // Catch の遷移先には OutputPath を掛けない（ASL の仕様の読み。本物では未実測）。
                    TaskOutcome::Caught(merged, next) => (merged, Some(next)),
                }
            }
        };
        match next {
            Some(next) => {
                name = next;
                input = output;
            }
            None => return Ok(output),
        }
    }
}

/// どの規則にも合わず `Default` も無い。Cause の文言は本物では未実測。
fn no_choice_matched(name: &str) -> Failure {
    Failure::with_cause(
        NO_CHOICE_MATCHED,
        format!("No choice rule matched and the state '{name}' has no 'Default'."),
    )
}

/// InputPath。`null` なら `{}`。
fn input_of(state: &State, input: &Value, context: &Value) -> Result<Value, Failure> {
    select(&state.input_path, input, context)
}

/// OutputPath。`null` なら `{}`。
fn output_of(state: &State, output: Value, context: &Value) -> Result<Value, Failure> {
    select(&state.output_path, &output, context)
}

fn select(path: &Option<Path>, value: &Value, context: &Value) -> Result<Value, Failure> {
    match path {
        Some(path) => path.select(value, context).map_err(Failure::runtime),
        None => Ok(json!({})),
    }
}

/// ResultPath。`null` なら結果を捨てて入力をそのまま渡す。
fn apply_result_path(path: &Option<Path>, input: Value, result: Value) -> Result<Value, Failure> {
    match path {
        Some(path) => path.assign(input, result).map_err(Failure::runtime),
        None => Ok(input),
    }
}
