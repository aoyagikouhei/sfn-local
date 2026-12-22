//! Map ステート（DISTRIBUTED）。要素ごとに子の実行を動かし、出力を要素の順に並べる。
//!
//! 子は別のタスクに切り離さず、Map の future の中で動かす。全体の時間切れやサーバの終了で親の future が
//! 捨てられると、子もその Lambda の呼び出しも一緒に止まる。

use std::pin::Pin;

use futures_util::stream::{FuturesUnordered, StreamExt};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::asl::definition::{Flow, State};
use crate::asl::map::{ItemsError, MapState};
use crate::asl::path::render_template;

use super::retry::{Outcome, Retries, catch};
use super::{Failure, Run, Terminal, finish, input_of, walk};

/// 1 つの子の、要素の番号と結果。
type Child<'a> = Pin<Box<dyn Future<Output = (usize, Result<Value, Terminal>)> + Send + 'a>>;

pub(super) async fn run_map(
    run: &Run<'_>,
    map: &MapState,
    state: &State,
    name: &str,
    entered_ms: i64,
    input: &Value,
) -> Result<Outcome, Terminal> {
    let effective = input_of(state, input, &run.context.object(name, entered_ms, 0))?;
    let mut retries = Retries::new(&map.retry);

    let failure = loop {
        let object = run.context.object(name, entered_ms, retries.count);
        // ここでの失敗は Map 自身の Catch でも拾えない（ItemsPath は 2026-12-22 実測。ItemSelector は未実測）。
        let inputs = child_inputs(map, &effective, &object)?;
        match run_children(run, map, name, inputs).await {
            Ok(results) => {
                let (selector, path) = (&map.result_selector, &map.result_path);
                let output = finish(state, selector, path, input, results.into(), &object)?;
                return Ok(Outcome::Done(output));
            }
            Err(failure) => {
                if !retries.wait(run, &failure).await {
                    break failure;
                }
            }
        }
    };
    catch(&map.catch, failure, input)
}

/// 子の入力。`ItemSelector` があればその結果、無ければ要素そのもの。
fn child_inputs(map: &MapState, input: &Value, context: &Value) -> Result<Vec<Value>, Failure> {
    let items = map.items(input, context).map_err(|error| match error {
        ItemsError::Missing(cause) => Failure::with_cause("States.ReferencePathConflict", cause),
        ItemsError::NotItems(cause) => Failure::runtime(cause),
    })?;
    let Some(selector) = &map.item_selector else {
        return Ok(items);
    };
    let mut context = context.clone();
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            context["Map"] =
                json!({"Item": {"Index": index, "Value": item, "Source": "STATE_DATA"}});
            render_template(selector, input, &context).map_err(Failure::runtime)
        })
        .collect()
}

/// 子を動かし、出力を要素の順に返す。1 つでも失敗したら、残りの子を捨ててすぐに失敗する。
///
/// 本物も STANDARD のほかの子を止める。`MaxConcurrency` が 1 のときに、失敗の後でもう 1 つ子が始まったことが
/// あるが（2026-12-22 実測、1 回だけ）、決まりが分からないのでまねない。
async fn run_children(
    run: &Run<'_>,
    map: &MapState,
    name: &str,
    inputs: Vec<Value>,
) -> Result<Vec<Value>, Failure> {
    // 本物は `Label` を書かなければ UUID。実行のたびに変わるかは未実測。
    let label = Uuid::new_v4().to_string();
    let limit = map.max_concurrency.unwrap_or(usize::MAX);
    let mut results = vec![Value::Null; inputs.len()];
    let mut waiting = inputs.into_iter().enumerate();
    let mut running = FuturesUnordered::new();
    loop {
        while running.len() < limit
            && let Some((index, input)) = waiting.next()
        {
            running.push(child(run, &map.processor, &label, index, input));
        }
        match running.next().await {
            Some((index, Ok(output))) => results[index] = output,
            // 子のエラー名と cause は親に出ない（2026-12-22 実測）。本物なら子の実行を見れば分かるが、
            // sfn-local は子の実行を見せないので、ここで出さないと原因がどこにも残らない。
            Some((index, Err(Terminal::Failed { error, cause }))) => {
                let (error, cause) = (error.unwrap_or_default(), cause.unwrap_or_default());
                eprintln!(
                    "sfn-local: child {index} of the Map state '{name}' failed: {error}: {cause}"
                );
                return Err(Failure::new(
                    "States.ExceedToleratedFailureThreshold",
                    "The specified tolerated failure threshold was exceeded",
                ));
            }
            None => return Ok(results),
        }
    }
}

/// `walk` は Map を通して自分を呼ぶので、型の大きさが決まるようにここで箱に入れる。
fn child<'a>(
    run: &'a Run<'_>,
    processor: &'a Flow,
    label: &'a str,
    index: usize,
    input: Value,
) -> Child<'a> {
    Box::pin(async move {
        let run = Run {
            lambda: run.lambda,
            context: run.context.child(label, input.clone()),
            wait_time_scale: run.wait_time_scale,
        };
        (index, walk(&run, processor, input).await)
    })
}
