//! Map ステート。要素ごとに子を動かし、出力を要素の順に並べる。子は INLINE なら親の実行の一部、DISTRIBUTED なら別の実行。
//!
//! 子は別のタスクに切り離さず、Map の future の中で動かす。全体の時間切れやサーバの終了で親の future が
//! 捨てられると、子もその Lambda の呼び出しも一緒に止まる。

use std::pin::Pin;

use futures_util::stream::{FuturesUnordered, StreamExt};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::asl::definition::State;
use crate::asl::map::{ItemsError, MapState, Mode};
use crate::asl::path::render_template;
use crate::asl::reason::Reason;
use crate::history::Body;

use super::log::Log;
use super::retry::{Outcome, Retries, catch};
use super::trail::Trail;
use super::{Failure, Halt, RUNTIME, Run, RuntimeError, Terminal, finish, input_of, walk};

/// ItemsPath の先が無い。外側の Parallel でも Map 自身の Catch でも拾えない（2026-12-22 実測）。
const REFERENCE_PATH_CONFLICT: &str = "States.ReferencePathConflict";

/// 1 つの子の、要素の番号と、履歴の中でたどり着いた所と、結果。
type Child<'a> =
    Pin<Box<dyn Future<Output = (usize, Trail<'a>, Result<Value, Terminal>)> + Send + 'a>>;

pub(super) async fn run_map(
    run: &Run<'_>,
    trail: &mut Trail<'_>,
    map: &MapState,
    state: &State,
    name: &str,
    entered_ms: i64,
    input: &Value,
) -> Result<Outcome, Halt> {
    let effective = input_of(state, input, &run.context.object(name, entered_ms, 0))?;
    let mut retries = Retries::new(&map.retry);

    let (failure, error) = loop {
        let object = run.context.object(name, entered_ms, retries.count);
        // ここでの失敗は Map 自身の Catch でも拾えない（ItemsPath は 2026-12-22 実測。ItemSelector は未実測）。
        let inputs = child_inputs(map, &effective, &object)?;
        match run_children(run, trail, map, name, inputs).await {
            Ok(results) => {
                let (selector, path) = (&map.result_selector, &map.result_path);
                let output = finish(state, selector, path, input, results.into(), &object)?;
                return Ok(Outcome::Done(output));
            }
            Err(Terminal::Failed { error, cause }) => {
                // INLINE の子のこれらのエラーは、Retry・Catch を見ずに実行ごと失敗させる（States.Runtime は 2026-12-22 実測。
                // 入れ子の Map の ItemsPath を外側の Map で拾うかは未実測で、Parallel で拾えなかったことに合わせた）。
                if matches!(error.as_deref(), Some(RUNTIME | REFERENCE_PATH_CONFLICT)) {
                    return Err(Halt::Failed(Terminal::Failed { error, cause }));
                }
                let failure = Failure {
                    error: error.clone().unwrap_or_default(),
                    cause,
                };
                if !retries.wait(run, &trail.log, name, &failure).await {
                    break (failure, error);
                }
            }
        }
    };
    catch(&map.catch, failure, input, &trail.log, name).map_err(|halt| match halt {
        // `Error` の無い Fail は、拾われなければ無いまま返す。
        Halt::Failed(Terminal::Failed {
            error: Some(text),
            cause,
        }) if text.is_empty() => Halt::Failed(Terminal::Failed { error, cause }),
        other => other,
    })
}

/// 子の入力。`ItemSelector` があればその結果、無ければ要素そのもの。
fn child_inputs(map: &MapState, input: &Value, context: &Value) -> Result<Vec<Value>, Halt> {
    let items = map.items(input, context).map_err(|error| match error {
        ItemsError::Missing(cause) => Failure::with_cause(REFERENCE_PATH_CONFLICT, cause),
        // States.Runtime でも、これにだけは前置きが付かない（2026-12-22 実測）ので、RuntimeError にしない。
        ItemsError::NotItems(cause) => Failure::with_cause(RUNTIME, cause),
    })?;
    let Some(selector) = &map.item_selector else {
        return Ok(items);
    };
    let mut context = context.clone();
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            context["Map"] = json!({"Item": {"Index": index, "Value": item}});
            // INLINE には `Source` が無い（2026-12-22 実測）。
            if map.mode == Mode::Distributed {
                context["Map"]["Item"]["Source"] = json!("STATE_DATA");
            }
            render_template(selector, input, &context).map_err(|cause| RuntimeError(cause).into())
        })
        .collect()
}

/// 子を動かし、出力を要素の順に返す。1 つでも失敗したら、残りの子を捨ててすぐに失敗する。
///
/// 本物も、INLINE の子と STANDARD の子は残りを待たない。DISTRIBUTED で `MaxConcurrency` が 1 のときに、
/// 失敗の後でもう 1 つ子が始まったことがあるが（2026-12-22 実測、1 回だけ）、決まりが分からないのでまねない。
///
/// イベントの `previousEventId` は 2026-12-22 の実測に合わせる。測ったのは、INLINE が 1 つずつのときと全部同時のとき、
/// DISTRIBUTED が成功と失敗のとき。やり直した Map と、States.Runtime で失敗した INLINE の子の並びは未実測で、ふつうの失敗と同じにする。
async fn run_children(
    run: &Run<'_>,
    trail: &mut Trail<'_>,
    map: &MapState,
    name: &str,
    inputs: Vec<Value>,
) -> Result<Vec<Value>, Terminal> {
    // DISTRIBUTED の子の ARN に付く。本物は `Label` を書かなければ UUID。実行のたびに変わるかは未実測。
    let label = Uuid::new_v4().to_string();
    let limit = map.max_concurrency.unwrap_or(usize::MAX);
    trail.record(Body::map_state_started(inputs.len()));
    if map.mode == Mode::Distributed {
        let arn = run.context.map_run_arn(&label);
        trail.record(Body::map_run_started(&arn));
    }
    // 次に始める子が指すイベント。前の子が終わって空いた所に入る子は、その子の最後のステートを指す。
    let mut previous = trail.last;
    let mut results = vec![Value::Null; inputs.len()];
    let mut waiting = inputs.into_iter().enumerate();
    let mut running = FuturesUnordered::new();
    loop {
        while running.len() < limit
            && let Some((index, input)) = waiting.next()
        {
            let log = trail.log.child(name, index);
            let trail = match map.mode {
                Mode::Inline => {
                    let mut trail = trail.branch(previous);
                    trail.log = log;
                    trail.record(Body::map_iteration("Started", name, index));
                    trail
                }
                Mode::Distributed => Trail::silent(log),
            };
            running.push(child(run, trail, map, &label, index, input));
        }
        match running.next().await {
            Some((index, mut child, Ok(output))) => {
                results[index] = output;
                if map.mode == Mode::Inline {
                    previous = child.last;
                    child.record(Body::map_iteration("Succeeded", name, index));
                    trail.last = child.last;
                }
                // 待ちの無い子が続いても、TimeoutSeconds と StopExecution が効くように譲る。
                tokio::task::yield_now().await;
            }
            // INLINE の子の Error と Cause は、そのまま Map のものになる（2026-12-22 実測）。
            Some((index, mut child, Err(terminal))) if map.mode == Mode::Inline => {
                // MapStateFailed は、MapIterationFailed ではなく、その前を指す。
                log_child_failed(&child.log, &terminal);
                trail.last = child.last;
                child.record(Body::map_iteration("Failed", name, index));
                trail.record(Body::map_state_failed());
                return Err(terminal);
            }
            // 子のエラー名と cause は親に出ない（2026-12-22 実測）。本物なら子の実行を見れば分かるが、
            // sfn-local は子の実行を見せないので、原因が残るのはログだけ。
            Some((_, child, Err(terminal))) => {
                log_child_failed(&child.log, &terminal);
                let failure = Failure::new(
                    "States.ExceedToleratedFailureThreshold",
                    "The specified tolerated failure threshold was exceeded",
                );
                trail.record(Body::map_run_failed(
                    &failure.error,
                    failure.cause.as_ref().map(Reason::text),
                ));
                trail.record(Body::map_state_failed());
                return Err(failure.into());
            }
            None => {
                // 次の MapStateExited は、ここで足す 2 つではなく、その前を指す。
                let mut trail = trail.branch(trail.last);
                if map.mode == Mode::Distributed {
                    trail.record(Body::map_run_succeeded());
                }
                trail.record(Body::map_state_succeeded());
                return Ok(results);
            }
        }
    }
}

fn log_child_failed(log: &Log, Terminal::Failed { error, cause }: &Terminal) {
    log.write("MapChildFailed", |line| {
        line.error(error.as_deref(), cause.as_ref().map(Reason::logged));
    });
}

/// `walk` は Map を通して自分を呼ぶので、型の大きさが決まるようにここで箱に入れる。
fn child<'a>(
    run: &'a Run<'_>,
    mut trail: Trail<'a>,
    map: &'a MapState,
    label: &'a str,
    index: usize,
    input: Value,
) -> Child<'a> {
    Box::pin(async move {
        let result = match map.mode {
            Mode::Inline => walk(run, &mut trail, &map.processor, input).await,
            Mode::Distributed => {
                let run = Run {
                    lambda: run.lambda,
                    context: run.context.child(label, input.clone()),
                    wait_time_scale: run.wait_time_scale,
                };
                walk(&run, &mut trail, &map.processor, input).await
            }
        };
        (index, trail, result)
    })
}
