//! Fail の `ErrorPath`・`CausePath` と、組み込み関数 `States.JsonToString`。
//! 本物の `cause` には入力の空白も残る（sfn-local は空白の無い形で書く）。

mod common;

use common::{Harness, located};
use serde_json::{Value, json};

fn single(state: Value) -> Value {
    json!({"StartAt": "S", "States": {"S": state}})
}

/// 失敗した実行の `error` と `cause`（無ければ `None`）。
async fn fail(harness: &Harness, name: &str, state: Value, input: Value) -> [Option<String>; 2] {
    let described = harness.run(name, single(state), input).await;
    assert_eq!(described["status"], "FAILED", "{described}");
    ["error", "cause"].map(|key| {
        described
            .get(key)
            .map(|value| value.as_str().unwrap().to_string())
    })
}

fn pair(error: &str, cause: &str) -> [Option<String>; 2] {
    [Some(error.to_string()), Some(cause.to_string())]
}

/// 最初のステート `S` が `States.Runtime` で失敗したとき。
fn runtime(cause: &str) -> [Option<String>; 2] {
    pair("States.Runtime", &located("S", 2, cause))
}

/// 2026-12-22 実測。
#[tokio::test]
async fn error_path_と_cause_path_は入力の文字列を使い_文字列でなければ_states_runtime() {
    let harness = Harness::start().await;
    let missing = |field: &str| {
        format!(
            r#"The JSONPath '$.v' specified for the field '{field}' could not be found in the input '{{"x":1}}'"#
        )
    };
    let not_string = |field: &str, value: &Value| {
        format!("The value referenced by {field} must be a string, but the value was: {value}")
    };
    for (field, other) in [("ErrorPath", "Cause"), ("CausePath", "Error")] {
        let mut state = json!({"Type": "Fail", other: "fixed"});
        state[field] = json!("$.v");

        let text = fail(&harness, field, state.clone(), json!({"v": "text"})).await;
        let expected = match field {
            "ErrorPath" => pair("text", "fixed"),
            _ => pair("fixed", "text"),
        };
        assert_eq!(text, expected);

        let name = format!("{field}-missing");
        let described = fail(&harness, &name, state.clone(), json!({"x": 1})).await;
        assert_eq!(described, runtime(&missing(field)));

        for (i, value) in [
            json!(null),
            json!(1),
            json!(true),
            json!({"k": 1}),
            json!(["t"]),
        ]
        .into_iter()
        .enumerate()
        {
            let name = format!("{field}-{i}");
            let described = fail(&harness, &name, state.clone(), json!({"v": value})).await;
            assert_eq!(described, runtime(&not_string(field, &value)));
        }
    }
}

/// 2026-12-22 実測。
#[tokio::test]
async fn 空文字列は_cause_なら出て_error_なら出ない() {
    let harness = Harness::start().await;
    let input = json!({"v": ""});
    let state = json!({"Type": "Fail", "ErrorPath": "$.v", "Cause": "C"});
    assert_eq!(
        fail(&harness, "error", state, input.clone()).await,
        [None, Some("C".into())]
    );
    let state = json!({"Type": "Fail", "Error": "E", "CausePath": "$.v"});
    assert_eq!(fail(&harness, "cause", state, input).await, pair("E", ""));
}

/// 2026-12-22 実測。
#[tokio::test]
async fn 両方がおかしければ_error_path_の方の文言になる() {
    let harness = Harness::start().await;
    let state = json!({"Type": "Fail", "ErrorPath": "$.e", "CausePath": "$.c"});
    assert_eq!(
        fail(&harness, "example", state, json!({"e": 1, "c": 2})).await,
        runtime("The value referenced by ErrorPath must be a string, but the value was: 1")
    );
}

#[tokio::test]
async fn コンテキストオブジェクトも使える() {
    let harness = Harness::start().await;
    let state = json!({
        "Type": "Fail",
        "ErrorPath": "$$.State.Name",
        "CausePath": "States.JsonToString($$.StateMachine.Name)"
    });
    assert_eq!(
        fail(&harness, "example", state, json!({})).await,
        pair("S", r#""example""#)
    );

    // 「見つからない」の文言に出るのは、入力ではなくコンテキストオブジェクト（2026-12-22 実測は Parameters）。
    let state = json!({"Type": "Fail", "CausePath": "$$.Missing"});
    let [_, cause] = fail(&harness, "missing", state, json!({"x": 1})).await;
    let cause = cause.unwrap();
    assert!(
        cause.contains(r#"could not be found in the input '{"Execution":{"#),
        "{cause}"
    );
}

/// 2026-12-22 実測。
#[tokio::test]
async fn cause_path_に_json_to_string_を書ける() {
    let harness = Harness::start().await;
    let state = json!({"Type": "Fail", "Error": "E", "CausePath": "States.JsonToString($.failed)"});
    let input = json!({"failed": [{"b": 1, "a": "あ"}]});
    assert_eq!(
        fail(&harness, "example", state.clone(), input).await,
        pair("E", r#"[{"b":1,"a":"あ"}]"#)
    );
    assert_eq!(
        fail(&harness, "missing", state, json!({"x": 1})).await,
        runtime(
            r#"The function 'States.JsonToString($.failed)' had the following error: The JsonPath argument for the field '$.failed' could not be found in the input '{"x":1}'"#
        )
    );
}

/// 2026-12-22 実測。
#[tokio::test]
async fn parameters_にも_json_to_string_を書ける() {
    let harness = Harness::start().await;
    let state =
        json!({"Type": "Pass", "Parameters": {"s.$": "States.JsonToString($.v)"}, "End": true});
    let arn = harness.create("example", single(state)).await;
    let run = async |input: Value| {
        let execution = harness.start_execution(&arn, input).await;
        harness.wait(&execution).await
    };

    let described = run(json!({"v": {"b": 1, "a": [null]}})).await;
    assert_eq!(described["output"], r#"{"s":"{\"b\":1,\"a\":[null]}"}"#);

    let described = run(json!({"x": 1})).await;
    assert_eq!(described["error"], "States.Runtime");
    assert_eq!(
        described["cause"],
        located(
            "S",
            2,
            r#"The function 'States.JsonToString($.v)' had the following error: The JsonPath argument for the field '$.v' could not be found in the input '{"x":1}'"#
        )
    );
}

#[tokio::test]
async fn 実行できない_error_path_と_cause_path_は読み込みで断る() {
    let harness = Harness::start().await;
    for (state, expected) in [
        // 同時の指定を断るのは ASL の仕様。文言は未実測。
        (
            json!({"Type": "Fail", "Error": "E", "ErrorPath": "$.e"}),
            "SCHEMA_VALIDATION_FAILED: 'Error' and 'ErrorPath' must not be used together at /States/S",
        ),
        (
            json!({"Type": "Fail", "Cause": "C", "CausePath": "$.c"}),
            "SCHEMA_VALIDATION_FAILED: 'Cause' and 'CausePath' must not be used together at /States/S",
        ),
        (
            json!({"Type": "Fail", "CausePath": null}),
            "SCHEMA_VALIDATION_FAILED: 'CausePath' must be a string",
        ),
        (
            json!({"Type": "Fail", "CausePath": "text"}),
            "SCHEMA_VALIDATION_FAILED: path must start with '$': text at /States/S/CausePath",
        ),
        (
            json!({"Type": "Fail", "CausePath": "$.r[?(@.s=='x')]"}),
            "UNSUPPORTED_BY_SFN_LOCAL: unsupported path",
        ),
        (
            json!({"Type": "Fail", "ErrorPath": "States.Format('x{}', $.v)"}),
            "UNSUPPORTED_BY_SFN_LOCAL: intrinsic functions other than States.JsonToString",
        ),
        (
            json!({"Type": "Pass", "Parameters": {"s.$": "States.JsonToString('a')"}, "End": true}),
            "UNSUPPORTED_BY_SFN_LOCAL: unsupported argument",
        ),
    ] {
        let reply = harness
            .call(
                "CreateStateMachine",
                json!({
                    "name": "example",
                    "definition": single(state.clone()).to_string(),
                    "roleArn": "arn:aws:iam::123456789012:role/example",
                }),
            )
            .await;
        assert_eq!(reply.status, 400, "{state}");
        let message = reply.body["message"].as_str().unwrap();
        assert!(message.contains(expected), "{state}: {message}");
    }
}
