//! Choice ステートの実行（比較、順番、Default、パス、ループ、失敗）。

mod common;

use common::{FakeLambda, Harness, LambdaReply, located};
use serde_json::{Value, json};

/// Choice の `C` から、`A`・`B`・`Z` のどれかへ進んで終わる定義。どこへ進んだかは出力の `went` に入る。
fn branching(choice: Value) -> Value {
    let went =
        |name: &str| json!({"Type": "Pass", "Result": name, "ResultPath": "$.went", "End": true});
    let mut choice = choice;
    choice["Type"] = json!("Choice");
    json!({"StartAt": "C", "States": {"C": choice, "A": went("A"), "B": went("B"), "Z": went("Z")}})
}

fn output(described: &Value) -> Value {
    assert_eq!(described["status"], "SUCCEEDED", "{described}");
    serde_json::from_str(described["output"].as_str().expect("output がある")).unwrap()
}

/// 同じ定義に入力を順に流し、進んだ先を確かめる。
async fn assert_went(choice: Value, cases: &[(Value, &str)]) {
    let harness = Harness::start().await;
    let arn = harness.create("example", branching(choice)).await;
    for (input, expected) in cases {
        let execution = harness.start_execution(&arn, input.clone()).await;
        let described = harness.wait(&execution).await;
        assert_eq!(output(&described)["went"], *expected, "{input}");
    }
}

#[tokio::test]
async fn string_equals_は上から順に見て最初に合った先へ進む() {
    assert_went(
        json!({
            "Choices": [
                {"Variable": "$.status", "StringEquals": "DONE", "Next": "A"},
                {"Variable": "$.kind", "StringEquals": "x", "Next": "B"}
            ],
            "Default": "Z"
        }),
        &[
            (json!({"status": "DONE", "kind": "x"}), "A"),
            (json!({"status": "RUNNING", "kind": "x"}), "B"),
            (json!({"status": "done", "kind": "y"}), "Z"),
            // 文字列でない値は、エラーにせず合わないとする。
            (json!({"status": 1, "kind": null}), "Z"),
        ],
    )
    .await;
}

#[tokio::test]
async fn is_present_は値の有無だけを見る() {
    assert_went(
        json!({
            "Choices": [{"Variable": "$.failed[0]", "IsPresent": true, "Next": "A"}],
            "Default": "Z"
        }),
        &[
            (json!({"failed": [{"id": 1}]}), "A"),
            (json!({"failed": [null]}), "A"),
            (json!({"failed": []}), "Z"),
            (json!({}), "Z"),
        ],
    )
    .await;
    assert_went(
        json!({
            "Choices": [{"Variable": "$.token", "IsPresent": false, "Next": "A"}],
            "Default": "Z"
        }),
        &[
            (json!({}), "A"),
            (json!({"token": null}), "Z"),
            (json!({"token": "t"}), "Z"),
        ],
    )
    .await;
}

#[tokio::test]
async fn variable_は_input_path_の後の値を見て_output_path_は次のステートの入力になる() {
    let harness = Harness::start().await;
    let definition = branching(json!({
        "InputPath": "$.job",
        "OutputPath": "$.detail",
        "Choices": [{"Variable": "$.status", "StringEquals": "DONE", "Next": "A"}]
    }));
    let input = json!({"status": "x", "job": {"status": "DONE", "detail": {"n": 1}}});

    let described = harness.run("example", definition, input).await;
    assert_eq!(output(&described), json!({"n": 1, "went": "A"}));
}

#[tokio::test]
async fn variable_でコンテキストオブジェクトを使える() {
    assert_went(
        json!({
            "Choices": [
                {"Variable": "$$.StateMachine.Name", "StringEquals": "other", "Next": "B"},
                {"Variable": "$$.StateMachine.Name", "StringEquals": "example", "Next": "A"}
            ]
        }),
        &[(json!({}), "A")],
    )
    .await;
}

#[tokio::test]
async fn input_path_と_output_path_でコンテキストオブジェクトを使える() {
    let lambda = FakeLambda::echo().await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let last = json!({"Type": "Succeed"});
    let cases = [
        (
            "choice",
            json!({"Type": "Choice", "Choices": [{"Variable": "$.n", "IsPresent": true, "Next": "Last"}]}),
        ),
        ("pass", json!({"Type": "Pass", "Next": "Last"})),
        (
            "task",
            json!({"Type": "Task", "Resource": "arn:aws:lambda:us-east-1:123456789012:function:worker", "Next": "Last"}),
        ),
        ("succeed", json!({"Type": "Succeed"})),
    ];
    for (name, state) in cases {
        let mut state = state;
        state["InputPath"] = json!("$$.Execution.Input");
        state["OutputPath"] = json!("$$.State.Name");
        let definition = json!({"StartAt": "S", "States": {"S": state, "Last": last}});
        let described = harness.run(name, definition, json!({"n": 1})).await;
        assert_eq!(output(&described), json!("S"), "{name}");
    }
    assert_eq!(lambda.calls()[0].body, r#"{"n":1}"#);
}

#[tokio::test]
async fn どれにも合わず_default_も無ければ_states_runtime_で失敗する() {
    let harness = Harness::start().await;
    let definition = branching(json!({
        "Choices": [{"Variable": "$.status", "StringEquals": "DONE", "Next": "A"}]
    }));

    let described = harness
        .run("example", definition, json!({"status": "RUNNING"}))
        .await;
    assert_eq!(described["status"], "FAILED");
    // 2026-12-22 実測。`States.NoChoiceMatched` ではない。
    assert_eq!(described["error"], "States.Runtime");
    assert_eq!(
        described["cause"],
        located(
            "C",
            2,
            "Failed to transition out of the state. The state does not point to a next state."
        )
    );
}

#[tokio::test]
async fn string_equals_の_variable_が解決できなければ_default_があっても_states_runtime_で失敗する()
{
    let harness = Harness::start().await;
    let definition = branching(json!({
        "Choices": [{"Variable": "$.status[0]", "StringEquals": "DONE", "Next": "A"}],
        "Default": "Z"
    }));

    // 文言は 2026-12-22 実測。空の配列の添字は、テンプレートと違って `null` にしない（本物では未実測）。
    for (name, input) in [("missing", json!({})), ("empty", json!({"status": []}))] {
        let described = harness.run(name, definition.clone(), input).await;
        assert_eq!(described["status"], "FAILED");
        assert_eq!(described["error"], "States.Runtime");
        assert_eq!(
            described["cause"],
            located(
                "C",
                2,
                "Invalid path '$.status[0]': The choice state's condition path references an invalid value."
            )
        );
    }
}

#[tokio::test]
async fn 前のステートへ戻るループで終わるまで確認を繰り返す() {
    let lambda = FakeLambda::start(|_, index| {
        LambdaReply::ok(json!({"status": if index < 2 { "RUNNING" } else { "DONE" }}))
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let definition = json!({
        "StartAt": "Check",
        "States": {
            "Check": {
                "Type": "Task",
                "Resource": "arn:aws:states:::lambda:invoke",
                "Parameters": {"FunctionName": "check"},
                "OutputPath": "$.Payload",
                "Next": "Finished?"
            },
            "Finished?": {
                "Type": "Choice",
                "Choices": [{"Variable": "$.status", "StringEquals": "RUNNING", "Next": "Check"}],
                "Default": "Done"
            },
            "Done": {"Type": "Succeed"}
        }
    });

    let described = harness.run("example", definition, json!({})).await;
    assert_eq!(output(&described), json!({"status": "DONE"}));
    assert_eq!(lambda.calls().len(), 3);
}

/// 待ちの無いループが実行のスレッドを占有すると、`TimeoutSeconds` も、ほかのリクエストも動かない。
#[tokio::test]
async fn 待ちの無いループでも_timeout_seconds_で止まる() {
    let harness = Harness::start().await;
    let mut definition = json!({
        "StartAt": "C",
        "States": {
            "C": {
                "Type": "Choice",
                "Choices": [{"Variable": "$.done", "IsPresent": true, "Next": "End"}],
                "Default": "Back"
            },
            "Back": {"Type": "Pass", "Next": "C"},
            "End": {"Type": "Succeed"}
        }
    });
    definition["TimeoutSeconds"] = json!(1);

    let described = harness.run("example", definition, json!({})).await;
    assert_eq!(described["status"], "TIMED_OUT");
}
