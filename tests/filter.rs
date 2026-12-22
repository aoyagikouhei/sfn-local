//! JSONPath のフィルタ（`[?(@.field=='value')]`）。使えるのは Parameters・ResultSelector のテンプレートの中だけ。

mod common;

use common::{FakeLambda, Harness, LambdaReply};
use serde_json::{Value, json};

const FAILED: &str = "$.results[?(@.status=='failed')]";

fn single(state: Value) -> Value {
    json!({"StartAt": "S", "States": {"S": state}})
}

fn pass(path: &str) -> Value {
    single(json!({"Type": "Pass", "Parameters": {"found.$": path}, "End": true}))
}

fn output(described: &Value) -> Value {
    assert_eq!(described["status"], "SUCCEEDED", "{described}");
    serde_json::from_str(described["output"].as_str().expect("output がある")).unwrap()
}

/// CreateStateMachine が断ったときの文言。
async fn rejected(harness: &Harness, state: Value) -> String {
    let reply = harness
        .call(
            "CreateStateMachine",
            json!({
                "name": "rejected",
                "definition": single(state).to_string(),
                "roleArn": "arn:aws:iam::123456789012:role/example",
            }),
        )
        .await;
    assert_eq!(reply.status, 400, "{}", reply.body);
    reply.body["message"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn parameters_のフィルタは一致した要素を元の順の配列で渡す() {
    let harness = Harness::start().await;
    let cases = [
        (
            json!([{"id": 3, "status": "failed"}, {"id": 2, "status": "ok"}, {"id": 1, "status": "failed"}]),
            json!([{"id": 3, "status": "failed"}, {"id": 1, "status": "failed"}]),
        ),
        (
            json!([{"id": 1, "status": "failed"}, {"id": 2}]),
            json!([{"id": 1, "status": "failed"}]),
        ),
        (json!([{"id": 1, "status": "ok"}, {"id": 2}]), json!([])),
        (json!([]), json!([])),
    ];
    for (i, (results, expected)) in cases.into_iter().enumerate() {
        let described = harness
            .run(
                &format!("filter-{i}"),
                pass(FAILED),
                json!({"results": results}),
            )
            .await;
        assert_eq!(output(&described), json!({"found": expected}), "{i}");
    }
}

#[tokio::test]
async fn result_selector_でも入れ子のフィールドで選べる() {
    let body = json!([{"Payload": {"status": "failed", "id": 1}}, {"Payload": {"status": "ok"}}]);
    let lambda = FakeLambda::start(move |_, _| LambdaReply::ok(body.clone())).await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let described = harness
        .run(
            "example",
            single(json!({
                "Type": "Task",
                "Resource": "arn:aws:states:::lambda:invoke",
                "Parameters": {"FunctionName": "worker"},
                "ResultSelector": {"failed.$": "$.Payload[?(@.Payload.status == 'failed')]"},
                "End": true
            })),
            json!({}),
        )
        .await;
    assert_eq!(
        output(&described),
        json!({"failed": [{"Payload": {"status": "failed", "id": 1}}]})
    );
}

#[tokio::test]
async fn 配列でない値と無いパスへのフィルタは_states_runtime_で失敗する() {
    let harness = Harness::start().await;
    for (i, input) in [
        json!({}),
        json!({"results": null}),
        json!({"results": {"status": "failed"}}),
    ]
    .into_iter()
    .enumerate()
    {
        let described = harness
            .run(&format!("broken-{i}"), pass(FAILED), input)
            .await;
        assert_eq!(described["status"], "FAILED", "{described}");
        assert_eq!(described["error"], "States.Runtime", "{described}");
    }
}

#[tokio::test]
async fn 参照パスを求める場所ではフィルタを断る() {
    let harness = Harness::start().await;
    let filter = "$.a[?(@.s=='x')]";
    for state in [
        json!({"Type": "Pass", "ResultPath": filter, "End": true}),
        json!({"Type": "Pass", "InputPath": filter, "End": true}),
        json!({"Type": "Pass", "OutputPath": filter, "End": true}),
        json!({"Type": "Choice", "Choices": [{"Variable": filter, "IsPresent": true, "Next": "S"}]}),
    ] {
        let message = rejected(&harness, state.clone()).await;
        assert!(message.contains("unsupported path"), "{state}: {message}");
    }
}

#[tokio::test]
async fn テンプレートの断り方は_未対応と壊れた書き方で前置きが違う() {
    let harness = Harness::start().await;
    for (path, prefix) in [
        (
            "$.a[?(@.s!='x')]",
            "UNSUPPORTED_BY_SFN_LOCAL: unsupported filter",
        ),
        ("$.a[*]", "UNSUPPORTED_BY_SFN_LOCAL: unsupported path"),
        ("a", "SCHEMA_VALIDATION_FAILED: path must start with '$'"),
        ("$.a.", "SCHEMA_VALIDATION_FAILED: invalid path"),
        ("$.a[0", "SCHEMA_VALIDATION_FAILED: unterminated bracket"),
        (
            "$.a[?(@.s=='x'",
            "SCHEMA_VALIDATION_FAILED: unterminated filter",
        ),
        (
            "States.Format('{}', $.a)",
            "UNSUPPORTED_BY_SFN_LOCAL: intrinsic functions",
        ),
    ] {
        let state = json!({"Type": "Pass", "Parameters": {"v.$": path}, "End": true});
        let message = rejected(&harness, state).await;
        assert!(message.contains(prefix), "{path}: {message}");
        assert!(
            message.contains("at /States/S/Parameters/v.$"),
            "{path}: {message}"
        );
    }
}
