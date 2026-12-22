//! Map ステート（DISTRIBUTED、STANDARD の子）。期待値は、断りが無ければ 2026-12-22 の実測。

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{FakeLambda, Harness, LambdaReply, state_machine_arn};
use serde_json::{Value, json};

const EXCEEDED: &str = "States.ExceedToleratedFailureThreshold";
const EXCEEDED_CAUSE: &str = "The specified tolerated failure threshold was exceeded";

/// 子のステートは `states`（最初は `A`）。`fields` で Map のフィールドを足すか上書きする。
fn map_state(fields: Value, states: Value) -> Value {
    let mut state = json!({
        "Type": "Map",
        "ItemProcessor": {
            "ProcessorConfig": {"Mode": "DISTRIBUTED", "ExecutionType": "STANDARD"},
            "StartAt": "A",
            "States": states
        },
        "End": true
    });
    state
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    state
}

fn map(fields: Value, states: Value) -> Value {
    json!({"StartAt": "M", "States": {"M": map_state(fields, states)}})
}

fn passing() -> Value {
    json!({"A": {"Type": "Pass", "End": true}})
}

/// 入力をそのまま `worker` に渡し、戻り値を出力にする。
fn calling() -> Value {
    json!({"A": worker(json!({"End": true}))})
}

fn worker(fields: Value) -> Value {
    let mut state = json!({
        "Type": "Task",
        "Resource": "arn:aws:lambda:us-east-1:123456789012:function:worker"
    });
    state
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    state
}

/// `$.k` が `fail` なら失敗し、ほかはそのまま返す。
fn choosing() -> Value {
    json!({
        "A": {
            "Type": "Choice",
            "Choices": [{"Variable": "$.k", "StringEquals": "fail", "Next": "Bad"}],
            "Default": "Ok"
        },
        "Ok": {"Type": "Pass", "End": true},
        "Bad": {"Type": "Fail", "Error": "ChildError", "Cause": "child cause"}
    })
}

fn output(described: &Value) -> Value {
    assert_eq!(described["status"], "SUCCEEDED", "{described}");
    serde_json::from_str(described["output"].as_str().expect("output がある")).unwrap()
}

fn assert_failed(described: &Value, error: &str, cause: &str) {
    assert_eq!(described["status"], "FAILED", "{described}");
    assert_eq!(described["error"], error, "{described}");
    assert_eq!(described["cause"], cause, "{described}");
}

/// 呼び出しが始まった時刻を記録し、`delay` だけ待って入力をそのまま返す Lambda。
async fn recording(delay: Duration) -> (FakeLambda, Arc<Mutex<Vec<Instant>>>) {
    let starts = Arc::new(Mutex::new(Vec::new()));
    let recorded = starts.clone();
    let lambda = FakeLambda::start(move |call, _| {
        recorded.lock().unwrap().push(Instant::now());
        LambdaReply::raw(200, call.body.clone()).delay(delay)
    })
    .await;
    (lambda, starts)
}

#[tokio::test]
async fn 結果は終わった順でなく入力の順に並ぶ() {
    // 前の要素ほど遅く返す。
    let lambda = FakeLambda::start(|call, _| {
        let item: u64 = call.body.parse().unwrap();
        LambdaReply::raw(200, format!("{}", item * 10)).delay(Duration::from_millis(300 / item))
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;

    let described = harness
        .run("example", map(json!({}), calling()), json!([1, 2, 3]))
        .await;
    assert_eq!(output(&described), json!([10, 20, 30]));
}

#[tokio::test]
async fn 同時に動く子は_max_concurrency_までで_0_と省略は上限なし() {
    const DELAY: Duration = Duration::from_millis(400);
    // (フィールド, 1 つの呼び出しが動いている間に始まる呼び出しの最大の数)
    for (name, fields, expected) in [
        ("two", json!({"MaxConcurrency": 2}), 2),
        ("zero", json!({"MaxConcurrency": 0}), 5),
        ("omitted", json!({}), 5),
    ] {
        let (lambda, starts) = recording(DELAY).await;
        let harness = Harness::builder().lambda(&lambda).start().await;

        let described = harness
            .run(name, map(fields, calling()), json!([1, 2, 3, 4, 5]))
            .await;
        assert_eq!(output(&described), json!([1, 2, 3, 4, 5]), "{name}");

        let starts = starts.lock().unwrap();
        let most = starts
            .iter()
            .map(|from| {
                let running = |at: &&Instant| *at >= from && at.duration_since(*from) < DELAY;
                starts.iter().filter(running).count()
            })
            .max();
        assert_eq!(most, Some(expected), "{name}");
    }
}

#[tokio::test]
async fn items_path_の値ごとの結果() {
    let harness = Harness::start().await;
    let arn = harness
        .create("path", map(json!({"ItemsPath": "$.a"}), passing()))
        .await;
    for (input, expected) in [
        (json!({"a": []}), json!([])),
        (json!({"a": [1, null]}), json!([1, null])),
        (
            json!({"a": {"k": 1, "b": [2]}}),
            json!([{"Key": "k", "Value": 1}, {"Key": "b", "Value": [2]}]),
        ),
    ] {
        let execution = harness.start_execution(&arn, input).await;
        assert_eq!(output(&harness.wait(&execution).await), expected);
    }

    let not_items = r#"Reference path "$.a" must point to array or object."#;
    for (input, error, cause) in [
        (
            json!({"x": 1}),
            "States.ReferencePathConflict",
            r#"Unable to apply step "a" to input {"x":1}"#,
        ),
        (json!({"a": null}), "States.Runtime", not_items),
        (json!({"a": "s"}), "States.Runtime", not_items),
        (json!({"a": 1}), "States.Runtime", not_items),
    ] {
        let execution = harness.start_execution(&arn, input).await;
        assert_failed(&harness.wait(&execution).await, error, cause);
    }

    // 書かなければ `$`。
    let described = harness
        .run("omitted", map(json!({}), passing()), json!({"k": 1}))
        .await;
    assert_eq!(output(&described), json!([{"Key": "k", "Value": 1}]));
    let described = harness
        .run("omitted-string", map(json!({}), passing()), json!("s"))
        .await;
    assert_failed(
        &described,
        "States.Runtime",
        r#"Reference path "$" must point to array or object."#,
    );
}

#[tokio::test]
async fn item_selector_は要素と親の実行を参照できる() {
    let harness = Harness::start().await;
    let definition = map(
        json!({
            "InputPath": "$.in",
            "ItemsPath": "$.items",
            "ItemSelector": {
                "item.$": "$$.Map.Item",
                "value.$": "$$.Map.Item.Value.v",
                "shared.$": "$.shared",
                "execution.$": "$$.Execution.Name",
                "machine.$": "$$.StateMachine.Id",
                "state.$": "$$.State.Name",
                "fixed": 1
            }
        }),
        passing(),
    );
    let arn = harness.create("example", definition).await;
    let input = json!({"in": {"items": [{"v": "a"}, {"v": "b"}], "shared": "s"}});
    let started = harness
        .ok(
            "StartExecution",
            json!({"stateMachineArn": arn, "name": "run-1", "input": input.to_string()}),
        )
        .await;
    let described = harness
        .wait(started["executionArn"].as_str().unwrap())
        .await;

    let expected = |index: usize, value: &str| {
        json!({
            "item": {"Index": index, "Value": {"v": value}, "Source": "STATE_DATA"},
            "value": value, "shared": "s", "execution": "run-1", "machine": arn, "state": "M", "fixed": 1
        })
    };
    assert_eq!(
        output(&described),
        json!([expected(0, "a"), expected(1, "b")])
    );
}

#[tokio::test]
async fn 子のコンテキストは子の実行を指す() {
    let harness = Harness::start().await;
    let definition = map(
        json!({"ItemSelector": {"v.$": "$$.Map.Item.Value"}}),
        json!({"A": {"Type": "Pass", "Parameters": {"ctx.$": "$$"}, "End": true}}),
    );
    let described = harness.run("example", definition, json!(["a", "b"])).await;
    let children = output(&described);

    let machine = children[0]["ctx"]["StateMachine"]["Id"].as_str().unwrap();
    let label = machine
        .strip_prefix(&format!("{}/", state_machine_arn("example")))
        .expect("ステートマシンの ARN に /<Label> が付く");
    for (child, value) in children.as_array().unwrap().iter().zip(["a", "b"]) {
        let ctx = &child["ctx"];
        let name = ctx["Execution"]["Name"].as_str().unwrap();
        assert_eq!(name.len(), 36, "UUID: {name}");
        assert_eq!(
            ctx["Execution"]["Id"],
            format!("arn:aws:states:us-east-1:123456789012:execution:example/{label}:{name}")
        );
        assert_eq!(ctx["Execution"]["Input"], json!({"v": value}));
        assert_eq!(ctx["StateMachine"]["Id"], machine);
        assert_eq!(ctx["StateMachine"]["Name"], "example");
        assert_eq!(ctx["State"]["Name"], "A");
        assert!(ctx.get("Map").is_none(), "{ctx}");
    }
    assert_ne!(
        children[0]["ctx"]["Execution"]["Name"],
        children[1]["ctx"]["Execution"]["Name"]
    );
    // 子の実行は API からは見えない（本物では見える）。
    let id = &children[0]["ctx"]["Execution"]["Id"];
    let reply = harness
        .call("DescribeExecution", json!({"executionArn": id}))
        .await;
    assert_eq!(reply.status, 400);
}

#[tokio::test]
async fn 子が失敗すると子のエラーは見えず_しきい値のエラーになる() {
    let harness = Harness::start().await;
    let described = harness
        .run(
            "fail",
            map(json!({}), choosing()),
            json!([{"k": "ok"}, {"k": "fail"}]),
        )
        .await;
    assert_failed(&described, EXCEEDED, EXCEEDED_CAUSE);

    // 子の中の States.Runtime も、その子の失敗になる。
    let index =
        json!({"A": {"Type": "Pass", "Parameters": {"i.$": "$$.Map.Item.Index"}, "End": true}});
    let described = harness
        .run("runtime", map(json!({}), index), json!([1]))
        .await;
    assert_failed(&described, EXCEEDED, EXCEEDED_CAUSE);
}

#[tokio::test]
async fn 子が失敗したらほかの子は止まり_次の子も始まらない() {
    let lambda = FakeLambda::echo().await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    // 失敗しない子は、1 秒待ってから Lambda を呼ぶ。
    let mut states = choosing();
    states["Ok"] = json!({"Type": "Wait", "Seconds": 1, "Next": "Call"});
    states["Call"] = worker(json!({"End": true}));
    let input = json!([{"k": "ok"}, {"k": "fail"}, {"k": "ok"}]);

    for (name, fields) in [
        ("all", json!({})),
        // 失敗した子の枠が空いても、3 つ目を始めない。
        ("two", json!({"MaxConcurrency": 2})),
    ] {
        let started = Instant::now();
        let described = harness
            .run(name, map(fields, states.clone()), input.clone())
            .await;
        assert_failed(&described, EXCEEDED, EXCEEDED_CAUSE);
        assert!(started.elapsed() < Duration::from_millis(900), "{name}");
    }
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(lambda.calls().len(), 0);
}

#[tokio::test]
async fn 時間切れになると子の_lambda_の呼び出しも止まる() {
    let (lambda, starts) = recording(Duration::from_millis(150)).await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    // 終わらない子。
    let mut definition = map(json!({}), json!({"A": worker(json!({"Next": "A"}))}));
    definition["TimeoutSeconds"] = json!(1);

    let described = harness.run("example", definition, json!([1, 2])).await;
    assert_eq!(described["status"], "TIMED_OUT");
    let calls = starts.lock().unwrap().len();
    assert!(calls >= 4, "{calls}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(starts.lock().unwrap().len(), calls);
}

#[tokio::test]
async fn result_selector_と_result_path_と_output_path() {
    let harness = Harness::start().await;
    let definition = map(
        json!({
            "ItemsPath": "$.items",
            "ResultSelector": {"all.$": "$", "first.$": "$[0]", "run.$": "$$.State.Name"},
            "ResultPath": "$.got",
            "OutputPath": "$.got"
        }),
        passing(),
    );
    let described = harness
        .run("example", definition, json!({"items": [1, 2]}))
        .await;
    assert_eq!(
        output(&described),
        json!({"all": [1, 2], "first": 1, "run": "M"})
    );

    // ResultPath の書き込み先は、InputPath を掛ける前の入力。
    let definition = map(
        json!({"InputPath": "$.items", "ResultPath": "$.got"}),
        passing(),
    );
    let described = harness.run("raw", definition, json!({"items": [1]})).await;
    assert_eq!(output(&described), json!({"items": [1], "got": [1]}));
}

#[tokio::test]
async fn map_の_catch_は子の失敗を拾い_items_path_のエラーは拾わない() {
    let harness = Harness::start().await;
    let mut definition = map(
        json!({
            "ItemsPath": "$.items",
            "Catch": [{"ErrorEquals": ["States.ALL"], "ResultPath": "$.caught", "Next": "Done"}]
        }),
        choosing(),
    );
    definition["States"]["Done"] = json!({"Type": "Pass", "OutputPath": "$.caught", "End": true});
    let arn = harness.create("example", definition).await;

    let execution = harness
        .start_execution(&arn, json!({"items": [{"k": "fail"}]}))
        .await;
    assert_eq!(
        output(&harness.wait(&execution).await),
        json!({"Error": EXCEEDED, "Cause": EXCEEDED_CAUSE})
    );

    let execution = harness.start_execution(&arn, json!({"x": 1})).await;
    let described = harness.wait(&execution).await;
    assert_eq!(described["error"], "States.ReferencePathConflict");
}

/// 本物の Map の Retry は未実測。ASL の仕様どおり、最初の要素からやり直す。
#[tokio::test]
async fn map_の_retry_は全部の子をやり直す() {
    let lambda = FakeLambda::start(|call, index| match index {
        0 => LambdaReply::raw(502, String::new()),
        _ => LambdaReply::raw(200, call.body.clone()),
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let definition = map(
        json!({
            "MaxConcurrency": 1,
            "ItemSelector": {"retry.$": "$$.State.RetryCount"},
            "Retry": [{"ErrorEquals": [EXCEEDED], "IntervalSeconds": 0, "MaxAttempts": 1}]
        }),
        calling(),
    );
    let described = harness.run("example", definition, json!([1, 2])).await;
    assert_eq!(output(&described), json!([{"retry": 1}, {"retry": 1}]));
    assert_eq!(lambda.calls().len(), 3);
}

#[tokio::test]
async fn map_の中の_map_も動く() {
    let harness = Harness::start().await;
    // ステート名は全体で一意なので、内側は B にする。
    let mut inner = map_state(json!({}), json!({"B": {"Type": "Pass", "End": true}}));
    inner["ItemProcessor"]["StartAt"] = json!("B");
    let described = harness
        .run(
            "example",
            map(json!({}), json!({"A": inner})),
            json!([[1, 2], [], [3]]),
        )
        .await;
    assert_eq!(output(&described), json!([[1, 2], [], [3]]));
}
