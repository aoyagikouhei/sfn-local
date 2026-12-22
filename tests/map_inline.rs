//! Map ステート（INLINE）と、古い書き方の `Iterator`・`Parameters`。期待値は、断りが無ければ 2026-12-22 の実測。

mod common;

use std::time::{Duration, Instant};

use common::{FakeLambda, Harness, LambdaReply, state_machine_arn};
use serde_json::{Value, json};

/// 子のステートは `states`（最初は `A`）。`fields` で Map のフィールドを足すか上書きする。
fn map_state(fields: Value, states: Value) -> Value {
    let mut state = json!({
        "Type": "Map",
        "ItemProcessor": {"StartAt": "A", "States": states},
        "End": true
    });
    state
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    state
}

/// `Done` は Catch の遷移先。受け取った値をそのまま出力にする。
fn map(fields: Value, states: Value) -> Value {
    json!({"StartAt": "M", "States": {
        "M": map_state(fields, states),
        "Done": {"Type": "Succeed"}
    }})
}

fn passing() -> Value {
    json!({"A": {"Type": "Pass", "End": true}})
}

/// 入力をそのまま `worker` に渡し、戻り値を出力にする。
fn calling() -> Value {
    json!({"A": {
        "Type": "Task",
        "Resource": "arn:aws:lambda:us-east-1:123456789012:function:worker",
        "End": true
    }})
}

/// 必ず `fields` の Fail で終わる子。
fn failing(fields: Value) -> Value {
    let mut state = json!({"Type": "Fail"});
    state
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    json!({"A": state})
}

/// 何でも拾って `Done` に渡し、何でもすぐにやり直す Map のフィールド。
fn catch_all() -> Value {
    json!({
        "Retry": [{"ErrorEquals": ["States.ALL"], "IntervalSeconds": 0, "MaxAttempts": 1}],
        "Catch": [{"ErrorEquals": ["States.ALL"], "Next": "Done"}]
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

#[tokio::test]
async fn 結果は終わった順でなく入力の順に並ぶ() {
    // 前の要素ほど遅く返す。
    let lambda = FakeLambda::start(|call, _| {
        let item: u64 = call.body.parse().unwrap();
        LambdaReply::raw(200, format!("{}", item * 10)).delay(Duration::from_millis(300 / item))
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let explicit = json!({
        "ProcessorConfig": {"Mode": "INLINE"}, "StartAt": "A", "States": calling()
    });
    for (name, fields) in [
        ("omitted", json!({})),
        ("explicit", json!({"ItemProcessor": explicit})),
    ] {
        let described = harness
            .run(name, map(fields, calling()), json!([1, 2, 3]))
            .await;
        assert_eq!(output(&described), json!([10, 20, 30]), "{name}");
    }
}

/// 上限の 40 は AWS の文書の値で、未実測。
#[tokio::test]
async fn 同時に動く子は_40_までで_max_concurrency_があればその数まで() {
    for (name, fields, expected) in [
        ("omitted", json!({}), 40),
        ("two", json!({"MaxConcurrency": 2}), 2),
    ] {
        // 最初の呼び出しが返る前に、上限までの呼び出しが届く。
        let lambda = FakeLambda::start(|call, _| {
            LambdaReply::raw(200, call.body.clone()).delay(Duration::from_millis(800))
        })
        .await;
        let harness = Harness::builder().lambda(&lambda).start().await;
        let arn = harness.create(name, map(fields, calling())).await;
        let items: Vec<usize> = (0..45).collect();
        harness.start_execution(&arn, json!(items)).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(lambda.calls().len(), expected, "{name}");
    }
}

#[tokio::test]
async fn items_path_の値ごとの結果() {
    let harness = Harness::start().await;
    // 要素を取り出せないエラーは、Map 自身の Catch でも拾えない。
    let mut fields = catch_all();
    fields["ItemsPath"] = json!("$.a");
    let arn = harness.create("path", map(fields, passing())).await;
    for (input, expected) in [
        (json!({"a": []}), json!([])),
        (json!({"a": [1, null]}), json!([1, null])),
    ] {
        let execution = harness.start_execution(&arn, input).await;
        assert_eq!(output(&harness.wait(&execution).await), expected);
    }

    let not_array = r#"Reference path "$.a" must point to array."#;
    for (input, error, cause) in [
        (
            json!({"x": 1}),
            "States.ReferencePathConflict",
            r#"Unable to apply step "a" to input {"x":1}"#,
        ),
        (json!({"a": {"k": 1}}), "States.Runtime", not_array),
        (json!({"a": null}), "States.Runtime", not_array),
        (json!({"a": "s"}), "States.Runtime", not_array),
        (json!({"a": 1}), "States.Runtime", not_array),
    ] {
        let execution = harness.start_execution(&arn, input).await;
        assert_failed(&harness.wait(&execution).await, error, cause);
    }

    let described = harness
        .run("omitted", map(json!({}), passing()), json!({"k": 1}))
        .await;
    assert_failed(
        &described,
        "States.Runtime",
        r#"Reference path "$" must point to array."#,
    );
}

#[tokio::test]
async fn 子のコンテキストは親の実行と子のステートを指す() {
    let harness = Harness::start().await;
    let definition = map(
        json!({"ItemSelector": {"item.$": "$$.Map.Item", "state.$": "$$.State.Name"}}),
        json!({"A": {
            "Type": "Pass", "Parameters": {"in.$": "$", "ctx.$": "$$"}, "End": true
        }}),
    );
    let arn = harness.create("example", definition).await;
    let execution = harness.start_execution(&arn, json!(["a", "b"])).await;
    let children = output(&harness.wait(&execution).await);

    assert_eq!(children.as_array().unwrap().len(), 2);
    for (index, value) in ["a", "b"].into_iter().enumerate() {
        // ItemSelector の中の `$$.Map.Item` に、DISTRIBUTED にある `Source` は無い。
        assert_eq!(
            children[index]["in"],
            json!({"item": {"Index": index, "Value": value}, "state": "M"})
        );
        let ctx = &children[index]["ctx"];
        assert_eq!(ctx["Execution"]["Id"], execution);
        assert_eq!(ctx["Execution"]["Input"], json!(["a", "b"]));
        assert_eq!(ctx["StateMachine"]["Id"], state_machine_arn("example"));
        assert_eq!(ctx["State"]["Name"], "A");
        assert!(ctx.get("Map").is_none(), "{ctx}");
    }
}

#[tokio::test]
async fn 子の_error_と_cause_がそのまま_map_の失敗になる() {
    let harness = Harness::start().await;
    let child = || failing(json!({"Error": "ChildError", "Cause": "child cause"}));
    let described = harness
        .run("fail", map(json!({}), child()), json!([1]))
        .await;
    assert_failed(&described, "ChildError", "child cause");

    let fields = json!({"Catch": [{"ErrorEquals": ["ChildError"], "Next": "Done"}]});
    let described = harness
        .run("caught", map(fields, child()), json!([1]))
        .await;
    assert_eq!(
        output(&described),
        json!({"Error": "ChildError", "Cause": "child cause"})
    );
}

/// 拾ったときの `null` は、Parallel の Catch で測った。`Error` だけの Fail は未実測。
#[tokio::test]
async fn error_や_cause_の無い_fail_は無いまま伝わる() {
    let harness = Harness::start().await;
    for (name, fail, expected) in [
        ("none", json!({}), json!({"Error": null, "Cause": null})),
        (
            "error",
            json!({"Error": "E"}),
            json!({"Error": "E", "Cause": null}),
        ),
    ] {
        let definition = map(json!({}), failing(fail.clone()));
        let described = harness.run(name, definition, json!([1])).await;
        assert_eq!(described["status"], "FAILED");
        assert_eq!(described.get("error"), fail.get("Error"), "{described}");
        assert!(described.get("cause").is_none(), "{described}");

        let definition = map(catch_all(), failing(fail));
        let described = harness
            .run(&format!("{name}-caught"), definition, json!([1]))
            .await;
        assert_eq!(output(&described), expected);
    }
}

/// Task 自身の Catch で測った値（`Cause` は空文字列）と同じにした。Map の Catch では未実測。
#[tokio::test]
async fn 子の_task_の時間切れを_map_の_catch_が拾う() {
    let lambda =
        FakeLambda::start(|_, _| LambdaReply::ok(json!(1)).delay(Duration::from_secs(5))).await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let mut states = calling();
    states["A"]["TimeoutSeconds"] = json!(1);
    let fields = json!({"Catch": [{"ErrorEquals": ["States.Timeout"], "Next": "Done"}]});
    let described = harness
        .run("example", map(fields, states), json!([1]))
        .await;
    assert_eq!(
        output(&described),
        json!({"Error": "States.Timeout", "Cause": ""})
    );
}

#[tokio::test]
async fn 子が失敗したら残りの子を待たず_次の子も始まらない() {
    let lambda = FakeLambda::echo().await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    // 失敗しない子は、1 秒待ってから Lambda を呼ぶ。
    let mut states = calling();
    states["Call"] = states["A"].take();
    states["A"] = json!({
        "Type": "Choice",
        "Choices": [{"Variable": "$", "StringEquals": "fail", "Next": "Bad"}],
        "Default": "Ok"
    });
    states["Ok"] = json!({"Type": "Wait", "Seconds": 1, "Next": "Call"});
    states["Bad"] = json!({"Type": "Fail", "Error": "ChildError", "Cause": "child cause"});

    for (name, fields) in [("all", json!({})), ("two", json!({"MaxConcurrency": 2}))] {
        let started = Instant::now();
        let described = harness
            .run(
                name,
                map(fields, states.clone()),
                json!(["ok", "fail", "ok"]),
            )
            .await;
        assert_failed(&described, "ChildError", "child cause");
        assert!(started.elapsed() < Duration::from_millis(900), "{name}");
    }
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(lambda.calls().len(), 0);
}

#[tokio::test]
async fn 子の中の_states_runtime_は実行ごと失敗し_map_でも拾えない() {
    let harness = Harness::start().await;
    let index =
        json!({"A": {"Type": "Pass", "Parameters": {"i.$": "$$.Map.Item.Index"}, "End": true}});
    // 名前を直に書いても拾えない。
    let mut fields = catch_all();
    fields["Catch"][0]["ErrorEquals"] = json!(["States.Runtime"]);
    for (name, fields) in [("all", catch_all()), ("name", fields)] {
        let described = harness
            .run(name, map(fields, index.clone()), json!([1]))
            .await;
        assert_eq!(described["status"], "FAILED");
        assert_eq!(described["error"], "States.Runtime");
        let cause = described["cause"].as_str().unwrap();
        assert!(cause.contains("'$$.Map.Item.Index'"), "{cause}");
    }
}

/// 外側が Parallel のときに拾えなかったことに合わせた。外側が Map のときは未実測。
#[tokio::test]
async fn 内側の_map_の_items_path_のエラーは外側の_map_でも拾えない() {
    let harness = Harness::start().await;
    let mut inner = map_state(json!({"ItemsPath": "$.a"}), json!({}));
    inner["ItemProcessor"] =
        json!({"StartAt": "B", "States": {"B": {"Type": "Pass", "End": true}}});
    let described = harness
        .run(
            "example",
            map(catch_all(), json!({"A": inner})),
            json!([{"x": 1}]),
        )
        .await;
    assert_failed(
        &described,
        "States.ReferencePathConflict",
        r#"Unable to apply step "a" to input {"x":1}"#,
    );
}

/// 失敗を拾った先に渡す値を ResultPath で入れられないときは、子のエラーではなくそのエラーになる。
#[tokio::test]
async fn catch_の_result_path_のエラーは子のエラーに隠れない() {
    let harness = Harness::start().await;
    let fields = json!({
        "Catch": [{"ErrorEquals": ["States.ALL"], "ResultPath": "$.caught", "Next": "Done"}]
    });
    let described = harness
        .run("example", map(fields, failing(json!({}))), json!([1]))
        .await;
    assert_eq!(described["status"], "FAILED");
    assert_eq!(described["error"], "States.Runtime");
}

/// 本物の Map の Retry は未実測。ASL の仕様どおり、最初の要素からやり直す。
#[tokio::test]
async fn map_の_retry_は子のエラー名に照らし_全部の子をやり直す() {
    let lambda = FakeLambda::start(|call, index| match index {
        1 => LambdaReply::ok(json!({"errorType": "Boom"}))
            .header("x-amz-function-error", "Unhandled"),
        _ => LambdaReply::raw(200, call.body.clone()),
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let definition = map(
        json!({
            "MaxConcurrency": 1,
            "ItemSelector": {"retry.$": "$$.State.RetryCount"},
            "Retry": [{"ErrorEquals": ["Boom"], "IntervalSeconds": 0, "MaxAttempts": 1}]
        }),
        calling(),
    );
    let described = harness.run("example", definition, json!([1, 2])).await;
    assert_eq!(output(&described), json!([{"retry": 1}, {"retry": 1}]));
    assert_eq!(lambda.calls().len(), 4);
}

#[tokio::test]
async fn 古い書き方の_iterator_と_parameters_も動く() {
    let harness = Harness::start().await;
    let definition = json!({"StartAt": "M", "States": {"M": {
        "Type": "Map",
        "ItemsPath": "$.items",
        "Parameters": {"value.$": "$$.Map.Item.Value", "shared.$": "$.shared"},
        "Iterator": {"StartAt": "A", "States": passing()},
        "ResultPath": "$.got",
        "End": true
    }}});
    let described = harness
        .run(
            "example",
            definition,
            json!({"items": [1, 2], "shared": "s"}),
        )
        .await;
    assert_eq!(
        output(&described)["got"],
        json!([{"value": 1, "shared": "s"}, {"value": 2, "shared": "s"}])
    );
}

#[tokio::test]
async fn distributed_の子の中の_inline_は_その子の実行を指す() {
    let harness = Harness::start().await;
    let mut inner = map_state(json!({}), json!({}));
    inner["ItemProcessor"] = json!({"StartAt": "B", "States": {
        "B": {"Type": "Pass", "Parameters": {"id.$": "$$.Execution.Id"}, "End": true}
    }});
    let mut definition = map(json!({}), json!({"A": inner}));
    definition["States"]["M"]["ItemProcessor"]["ProcessorConfig"] =
        json!({"Mode": "DISTRIBUTED", "ExecutionType": "STANDARD"});
    let described = harness
        .run("example", definition, json!([[1, 2], [3]]))
        .await;
    let got = output(&described);
    assert!(
        got[0][0]["id"]
            .as_str()
            .unwrap()
            .contains(":execution:example/"),
        "{got}"
    );
    assert_eq!(got[0][0]["id"], got[0][1]["id"]);
    assert_ne!(got[0][0]["id"], got[1][0]["id"]);
}
