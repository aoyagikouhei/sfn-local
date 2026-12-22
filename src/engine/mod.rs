//! 実行エンジン。ステートを順にたどり、Task で Lambda を呼ぶ。実行ごとに 1 つの tokio タスクで動く。Task ステートの実行は `task`、Wait ステートは `wait`、Map ステートは `map`、
//! Retry・Catch は `retry`、失敗の型は `failure`、経過のログは `log`、コンテキストオブジェクトは `context`、履歴の中での現在地は `trail`。

mod context;
pub mod executions;
mod failure;
pub mod lambda;
pub mod log;
mod map;
mod retry;
mod task;
mod trail;
mod wait;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::asl::definition::{Flow, State, StateKind};
use crate::asl::path::{Path, render_template};
use crate::asl::reason::Reason;
use crate::history::Body;
use crate::store::{Ended, Execution, StateMachine, Status, Store};
use crate::time::now_millis;

use self::context::Context;
use self::executions::Executions;
use self::failure::{Failure, Halt, RUNTIME, RuntimeError, Terminal};
use self::lambda::Lambda;
use self::log::Log;
use self::map::run_map;
use self::task::run_task;
use self::trail::Trail;
use self::wait::run_wait;

/// 実行を始める。StartExecution の応答は待たずに返す。
pub fn spawn(
    executions: &Executions,
    store: Arc<Store>,
    lambda: Arc<Lambda>,
    state_machine: StateMachine,
    execution: Execution,
    wait_time_scale: f64,
    log: Log,
) {
    let arn = execution.arn.clone();
    executions.spawn(arn, async move {
        // StartExecution が実行を Store に入れてからここまでの間に止められていたら、何も動かさない。
        if !store.is_running(&execution.arn) {
            return;
        }
        log.write("ExecutionStarted", |_| {});
        let run = run(
            &store,
            &lambda,
            &state_machine,
            &execution,
            wait_time_scale,
            &log,
        );
        let (status, cause) = run.await;
        let line = log.ended(&status, cause.as_ref().map(Reason::logged));
        let ended = store.finish(&execution.arn, status);
        // 先に StopExecution が終わらせていたら、その行がもう出ている。
        if let (Some(line), Some(Ended { now: true, .. })) = (line, ended) {
            line.write();
        }
    });
}

/// 終わり方と、失敗ならその `Cause`（ログに出す形も持つ）。
async fn run(
    store: &Store,
    lambda: &Lambda,
    state_machine: &StateMachine,
    execution: &Execution,
    wait_time_scale: f64,
    log: &Log,
) -> (Status, Option<Reason>) {
    let definition = &state_machine.definition;
    let input: Value = serde_json::from_str(&execution.input).unwrap_or(Value::Null);
    let run = Run {
        lambda,
        context: Context::new(state_machine, execution, input.clone()),
        wait_time_scale,
    };
    let mut trail = Trail::new(store, &execution.arn, log.clone());
    let walk = walk(&run, &mut trail, &definition.flow, input);

    let result = match definition.timeout_seconds {
        Some(seconds) => match tokio::time::timeout(Duration::from_secs(seconds), walk).await {
            Ok(result) => result,
            // 本物の stopDate は startDate + TimeoutSeconds ちょうど。error / cause は返らない（2026-09-08 実測）。
            Err(_) => {
                let stop_ms = execution.start_ms + seconds as i64 * 1000;
                return (Status::TimedOut { stop_ms }, None);
            }
        },
        None => walk.await,
    };

    let stop_ms = now_millis();
    match result {
        Ok(output) => {
            let output = output.to_string();
            (Status::Succeeded { stop_ms, output }, None)
        }
        Err(Terminal::Failed { error, cause }) => {
            let status = Status::Failed {
                stop_ms,
                error,
                cause: cause.as_ref().map(|cause| cause.text().to_string()),
            };
            (status, cause)
        }
    }
}

/// 1 つの実行の中で変わらないもの。ステートをたどる関数はこれを受け取る。
struct Run<'a> {
    lambda: &'a Lambda,
    context: Context<'a>,
    wait_time_scale: f64,
}

impl Run<'_> {
    /// Wait の秒数と Retry の間隔だけ待つ。倍率を掛けるのはここだけで、`TimeoutSeconds` は通さない。
    async fn sleep(&self, seconds: f64) {
        tokio::time::sleep(scaled(seconds, self.wait_time_scale)).await;
    }
}

/// 倍率を掛けた長さ。`Duration` に収まらなければ、終わらない待ちとして扱う。
fn scaled(seconds: f64, scale: f64) -> Duration {
    Duration::try_from_secs_f64(seconds * scale).unwrap_or(Duration::MAX)
}

/// ステートを順にたどり、入った・出たイベントを `trail` に残す。
async fn walk(
    run: &Run<'_>,
    trail: &mut Trail<'_>,
    flow: &Flow,
    mut input: Value,
) -> Result<Value, Terminal> {
    let mut name = flow.start_at.clone();
    loop {
        let state = &flow.states[&name];
        let entered_ms = now_millis();
        let state_type = state_type(&state.kind);
        let entered = trail.record_at(entered_ms, Body::state_entered(state_type, &name, &input));
        trail.log.write("StateEntered", |line| {
            line.text("state", &name);
            line.plain("type", state_type);
        });
        // 失敗したステートからは出ない（`…StateExited` が無い）。
        let (output, next) = step(run, trail, state, &name, entered_ms, &input)
            .await
            .map_err(|halt| halt.locate(&name, entered))?;
        trail.record(Body::state_exited(state_type, &name, &output));
        match next {
            Some(next) => {
                name = next;
                input = output;
            }
            None => return Ok(output),
        }
        // Pass と Choice だけのループには待ちが無い。ここで譲らないと、TimeoutSeconds も、ほかの実行も動かない。
        // 最初のステートの前では譲らない（並んで始まる Map の子が、要素の順に動き出さなくなる）。
        tokio::task::yield_now().await;
    }
}

/// 定義の `Type`。
fn state_type(kind: &StateKind) -> &'static str {
    match kind {
        StateKind::Pass { .. } => "Pass",
        StateKind::Task(_) => "Task",
        StateKind::Choice(_) => "Choice",
        StateKind::Wait(_) => "Wait",
        StateKind::Map(_) => "Map",
        StateKind::Succeed => "Succeed",
        StateKind::Fail(_) => "Fail",
    }
}

/// 1 つのステートを動かし、出力と次のステートを返す。
async fn step(
    run: &Run<'_>,
    trail: &mut Trail<'_>,
    state: &State,
    name: &str,
    entered_ms: i64,
    input: &Value,
) -> Result<(Value, Option<String>), Halt> {
    let object = run.context.object(name, entered_ms, 0);
    Ok(match &state.kind {
        StateKind::Fail(fail) => {
            let (error, cause) = fail.evaluate(input, &object).map_err(RuntimeError)?;
            let cause = cause.map(Reason::from);
            return Err(Halt::Failed(Terminal::Failed { error, cause }));
        }
        StateKind::Succeed => {
            let effective = input_of(state, input, &object)?;
            (output_of(state, effective, &object)?, None)
        }
        StateKind::Wait(wait) => {
            let effective = input_of(state, input, &object)?;
            run_wait(run, wait, &effective).await?;
            (output_of(state, effective, &object)?, state.next.clone())
        }
        StateKind::Choice(choice) => {
            let effective = input_of(state, input, &object)?;
            let next = choice
                .select(&effective, &object)
                .map_err(RuntimeError)?
                .ok_or_else(no_choice_matched)?
                .to_string();
            (output_of(state, effective, &object)?, Some(next))
        }
        StateKind::Pass {
            result,
            parameters,
            result_path,
        } => {
            let effective = input_of(state, input, &object)?;
            let result = match (result, parameters) {
                (Some(result), _) => result.clone(),
                (None, Some(parameters)) => {
                    render_template(parameters, &effective, &object).map_err(RuntimeError)?
                }
                (None, None) => effective,
            };
            let merged = apply_result_path(result_path, input.clone(), result)?;
            (output_of(state, merged, &object)?, state.next.clone())
        }
        StateKind::Task(task) => {
            let outcome = run_task(run, trail, task, state, name, entered_ms, input).await?;
            outcome.transition(state)
        }
        StateKind::Map(map) => {
            let outcome = run_map(run, trail, map, state, name, entered_ms, input).await?;
            outcome.transition(state)
        }
    })
}

/// どの規則にも合わず `Default` も無い。`States.NoChoiceMatched` ではなく、Catch でも拾えない（2026-12-22 実測）。
fn no_choice_matched() -> RuntimeError {
    RuntimeError(
        "Failed to transition out of the state. The state does not point to a next state."
            .to_string()
            .into(),
    )
}

/// InputPath。`null` なら `{}`。
fn input_of(state: &State, input: &Value, context: &Value) -> Result<Value, RuntimeError> {
    select(&state.input_path, input, context)
}

/// OutputPath。`null` なら `{}`。
fn output_of(state: &State, output: Value, context: &Value) -> Result<Value, RuntimeError> {
    select(&state.output_path, &output, context)
}

fn select(path: &Option<Path>, value: &Value, context: &Value) -> Result<Value, RuntimeError> {
    match path {
        Some(path) => path.select(value, context).map_err(RuntimeError),
        None => Ok(json!({})),
    }
}

/// 結果に ResultSelector・ResultPath・OutputPath を順に掛けて、ステートの出力にする。
fn finish(
    state: &State,
    result_selector: &Option<Value>,
    result_path: &Option<Path>,
    input: &Value,
    result: Value,
    context: &Value,
) -> Result<Value, RuntimeError> {
    let selected = match result_selector {
        Some(template) => render_template(template, &result, context).map_err(RuntimeError)?,
        None => result,
    };
    let merged = apply_result_path(result_path, input.clone(), selected)?;
    output_of(state, merged, context)
}

/// ResultPath。`null` なら結果を捨てて入力をそのまま渡す。
fn apply_result_path(
    path: &Option<Path>,
    input: Value,
    result: Value,
) -> Result<Value, RuntimeError> {
    match path {
        Some(path) => path.assign(input, result).map_err(RuntimeError),
        None => Ok(input),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// StartExecution が実行を Store に入れてからタスクを起こすまでの間に、StopExecution が来たとき。
    #[tokio::test]
    async fn 起こす前に止められた実行は何も動かさない() {
        let store = Arc::new(Store::default());
        let definition =
            r#"{"StartAt": "W", "States": {"W": {"Type": "Wait", "Seconds": 600, "End": true}}}"#;
        let state_machine = StateMachine {
            arn: "machine".into(),
            name: "machine".into(),
            definition_text: definition.into(),
            definition: Arc::new(crate::asl::parse(definition).unwrap()),
            role_arn: "role".into(),
            kind: "STANDARD".into(),
            creation_ms: 0,
        };
        let execution = Execution {
            arn: "a".into(),
            state_machine_arn: "machine".into(),
            name: "a".into(),
            input: "{}".into(),
            start_ms: 0,
            status: Status::Running,
        };
        store.start_execution(execution.clone(), "role");
        store.finish(
            "a",
            Status::Aborted {
                stop_ms: 1,
                error: None,
                cause: None,
            },
        );

        let executions = Executions::default();
        let lambda = Arc::new(Lambda::new(None, BTreeMap::new()));
        spawn(
            &executions,
            store.clone(),
            lambda,
            state_machine,
            execution,
            1.0,
            Log::new(false, "a"),
        );

        // タスクが終わると、持っていた Store を手放す。
        tokio::time::timeout(Duration::from_secs(5), async {
            while Arc::strong_count(&store) > 1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("Wait に入らずに終わる");
    }

    /// DISTRIBUTED の Map の子の `Cause`（ログに出る）。履歴が無いので、番号は出さない。
    #[test]
    fn 履歴の無い子の_cause_には番号が無い() {
        let mut trail = Trail::silent(Log::new(false, "a"));
        let entered = trail.record_at(0, Body::state_entered("Pass", "A", &Value::Null));
        let Terminal::Failed { error, cause } =
            Halt::Runtime(RuntimeError("why".to_string().into())).locate("A", entered);
        assert_eq!(error.as_deref(), Some(RUNTIME));
        assert_eq!(
            cause.as_ref().map(Reason::text),
            Some("An error occurred while executing the state 'A'. why")
        );
    }
}
