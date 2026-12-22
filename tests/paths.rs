//! テンプレートの配列の添字と、object のキーの順。

mod common;

use common::{FakeLambda, Harness, located};
use serde_json::{Value, json};

fn single(state: Value) -> String {
    json!({"StartAt": "S", "States": {"S": state}}).to_string()
}

/// 定義と入力を文字列のまま渡して実行する（キーの順を、テストの側の JSON の扱いに左右させない）。
async fn run(harness: &Harness, name: &str, definition: &str, input: &str) -> Value {
    let created = harness
        .ok(
            "CreateStateMachine",
            json!({
                "name": name,
                "definition": definition,
                "roleArn": "arn:aws:iam::123456789012:role/example",
            }),
        )
        .await;
    let started = harness
        .ok(
            "StartExecution",
            json!({"stateMachineArn": created["stateMachineArn"], "input": input}),
        )
        .await;
    harness
        .wait(started["executionArn"].as_str().unwrap())
        .await
}

#[tokio::test]
async fn parameters_の添字は空の配列なら_null_配列でなければ_states_runtime() {
    let harness = Harness::start().await;
    let definition = single(json!({"Type": "Pass", "Parameters": {"r.$": "$.a[0]"}, "End": true}));

    // 2026-12-22 実測。
    let described = run(&harness, "empty", &definition, r#"{"a": []}"#).await;
    assert_eq!(described["status"], "SUCCEEDED", "{described}");
    assert_eq!(described["output"], r#"{"r":null}"#);

    // 2026-12-22 実測。本物の cause には入力の空白も残る（sfn-local は空白の無い形で書く）。
    let described = run(&harness, "number", &definition, r#"{"a": 1}"#).await;
    assert_eq!(described["error"], "States.Runtime", "{described}");
    assert_eq!(
        described["cause"],
        located(
            "S",
            2,
            r#"The JSONPath '$.a[0]' specified for the field 'r.$' could not be found in the input '{"a":1}'"#
        )
    );
}

/// 2026-12-22 実測（`States.JsonToString` と、テンプレートの出力）。
#[tokio::test]
async fn object_のキーは入力の順のまま出る() {
    let harness = Harness::start().await;
    let definition = single(
        json!({"Type": "Pass", "Parameters": {"z.$": "$.v", "a": {"y": 1, "x": 2}}, "End": true}),
    );
    let input = r#"{"v": {"b": 1, "a": {"d": 1, "c": 2}, "10": 3, "9": 4, "B": 5, "あ": 6}}"#;

    let described = run(&harness, "example", &definition, input).await;
    assert_eq!(
        described["output"],
        r#"{"z":{"b":1,"a":{"d":1,"c":2},"10":3,"9":4,"B":5,"あ":6},"a":{"y":1,"x":2}}"#
    );
}

/// 上書きしたキーが元の位置に残るかは、本物では未実測。ほかのキーの順を崩さないことを固定する。
#[tokio::test]
async fn result_path_で書き込んでもほかのキーの順は変わらない() {
    let harness = Harness::start().await;
    let input = r#"{"d": 1, "c": {"z": 1, "y": 2, "x": 3}, "b": 3, "a": 4}"#;
    for (i, (path, expected)) in [
        ("$.d", r#"{"d":0,"c":{"z":1,"y":2,"x":3},"b":3,"a":4}"#),
        ("$.c.z", r#"{"d":1,"c":{"z":0,"y":2,"x":3},"b":3,"a":4}"#),
        (
            "$.0",
            r#"{"d":1,"c":{"z":1,"y":2,"x":3},"b":3,"a":4,"0":0}"#,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let definition =
            single(json!({"Type": "Pass", "Result": 0, "ResultPath": path, "End": true}));
        let described = run(&harness, &format!("example-{i}"), &definition, input).await;
        assert_eq!(described["output"], expected, "{path}");
    }
}

#[tokio::test]
async fn lambda_に渡す本文もキーの順を保つ() {
    let lambda = FakeLambda::echo().await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let definition = single(json!({
        "Type": "Task",
        "Resource": "arn:aws:lambda:us-east-1:123456789012:function:worker",
        "End": true
    }));

    let described = run(&harness, "example", &definition, r#"{"b": 1, "a": 2}"#).await;
    assert_eq!(lambda.calls()[0].body, r#"{"b":1,"a":2}"#);
    assert_eq!(described["output"], r#"{"b":1,"a":2}"#);
}
