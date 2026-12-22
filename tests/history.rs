//! GetExecutionHistory のイベントの並びと詳細（Map 以外）。期待する値は 2026-12-22 に本物で測ったもの。

mod common;

use std::time::Duration;

use common::{ACCOUNT_ID, FakeLambda, Harness, LambdaReply, chain};
use serde_json::{Value, json};

const FUNCTION: &str = "arn:aws:lambda:us-east-1:123456789012:function:f";

/// `lambda:invoke` で `f` を呼ぶ Task。
fn invoke(extra: Value) -> Value {
    merge(
        json!({"Type": "Task", "Resource": "arn:aws:states:::lambda:invoke",
            "Parameters": {"FunctionName": "f", "Payload.$": "$"}}),
        extra,
    )
}

/// 関数の ARN を直に書いた Task。
fn direct(extra: Value) -> Value {
    merge(json!({"Type": "Task", "Resource": FUNCTION}), extra)
}

fn merge(mut base: Value, extra: Value) -> Value {
    for (key, value) in extra.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

fn one(state: Value) -> Value {
    json!({"StartAt": "A", "States": {"A": state}})
}

fn boom() -> LambdaReply {
    LambdaReply::raw(200, r#"{"errorType":"Boom"}"#.into())
        .header("x-amz-function-error", "Unhandled")
}

/// 終わるまで動かして、イベントを返す。
async fn run(harness: &Harness, name: &str, definition: Value, input: Value) -> Vec<Value> {
    let machine = harness.create(name, definition).await;
    let arn = harness.start_execution(&machine, input).await;
    harness.wait(&arn).await;
    harness.history(&arn).await
}

/// イベントの詳細。`type` から決まるキーの下にあることも確かめる。
fn details<'a>(event: &'a Value, key: &str) -> &'a Value {
    event
        .get(key)
        .unwrap_or_else(|| panic!("{key} が無い: {event}"))
}

/// `kind` のイベントが 1 つ以上たまるまで待つ。
async fn wait_for(harness: &Harness, arn: &str, kind: &str) {
    for _ in 0..250 {
        let events = harness.history(arn).await;
        if events.iter().any(|event| event["type"] == kind) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("5 秒待っても {kind} が出ない");
}

#[tokio::test]
async fn pass_choice_wait_succeed_は入ったと出たが並ぶ() {
    let harness = Harness::start().await;
    let definition = json!({"StartAt": "P", "States": {
        "P": {"Type": "Pass", "Result": {"k": "x"}, "Next": "C"},
        "C": {"Type": "Choice", "Choices": [{"Variable": "$.k", "StringEquals": "x", "Next": "W"}]},
        "W": {"Type": "Wait", "Seconds": 0, "Next": "S"},
        "S": {"Type": "Succeed"},
    }});
    let machine = harness.create("basic", definition).await;
    let arn = harness.start_execution(&machine, json!({"a": 1})).await;
    let described = harness.wait(&arn).await;
    let events = harness.history(&arn).await;

    assert_eq!(
        chain(&events),
        [
            "1←0 ExecutionStarted",
            "2←0 PassStateEntered",
            "3←2 PassStateExited",
            "4←3 ChoiceStateEntered",
            "5←4 ChoiceStateExited",
            "6←5 WaitStateEntered",
            "7←6 WaitStateExited",
            "8←7 SucceedStateEntered",
            "9←8 SucceedStateExited",
            "10←9 ExecutionSucceeded",
        ]
    );
    let full = json!({"truncated": false});
    assert_eq!(
        events[0],
        json!({
            "__type": "com.amazonaws.swf.base.model#HistoryEvent",
            "id": 1,
            "previousEventId": 0,
            "timestamp": described["startDate"],
            "type": "ExecutionStarted",
            "executionStartedEventDetails": {
                "input": "{\"a\":1}",
                "inputDetails": full,
                "roleArn": format!("arn:aws:iam::{ACCOUNT_ID}:role/example"),
            },
        })
    );
    assert_eq!(
        details(&events[1], "stateEnteredEventDetails"),
        &json!({"name": "P", "input": "{\"a\":1}", "inputDetails": full})
    );
    assert_eq!(
        details(&events[2], "stateExitedEventDetails"),
        &json!({"name": "P", "output": "{\"k\":\"x\"}", "outputDetails": full})
    );
    assert_eq!(events[9]["timestamp"], described["stopDate"]);
    assert_eq!(
        details(&events[9], "executionSucceededEventDetails"),
        &json!({"output": "{\"k\":\"x\"}", "outputDetails": full})
    );
}

#[tokio::test]
async fn lambda_invoke_は_task_の系統で_入力は_parameters_を掛ける前() {
    let lambda = FakeLambda::echo().await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let events = run(
        &harness,
        "invoke",
        one(invoke(json!({"TimeoutSeconds": 30, "End": true}))),
        json!({"a": 1}),
    )
    .await;

    assert_eq!(
        chain(&events),
        [
            "1←0 ExecutionStarted",
            "2←0 TaskStateEntered",
            "3←2 TaskScheduled",
            "4←3 TaskStarted",
            "5←4 TaskSucceeded",
            "6←5 TaskStateExited",
            "7←6 ExecutionSucceeded",
        ]
    );
    assert_eq!(events[1]["stateEnteredEventDetails"]["input"], "{\"a\":1}");
    assert_eq!(
        details(&events[2], "taskScheduledEventDetails"),
        &json!({
            "resourceType": "lambda",
            "resource": "invoke",
            "region": "us-east-1",
            "parameters": "{\"FunctionName\":\"f\",\"Payload\":{\"a\":1}}",
            "timeoutInSeconds": 30,
        })
    );
    assert_eq!(
        details(&events[3], "taskStartedEventDetails"),
        &json!({"resourceType": "lambda", "resource": "invoke"})
    );
    let output = "{\"ExecutedVersion\":\"$LATEST\",\"Payload\":{\"a\":1},\"StatusCode\":200}";
    assert_eq!(
        details(&events[4], "taskSucceededEventDetails"),
        &json!({"resourceType": "lambda", "resource": "invoke", "output": output,
            "outputDetails": {"truncated": false}})
    );
}

#[tokio::test]
async fn 関数の_arn_を直に書いた_task_は_lambda_function_の系統で_retry_ごとに呼び出しが並ぶ() {
    let lambda = FakeLambda::start(|_, index| match index {
        0 => boom(),
        _ => LambdaReply::ok(json!(5)),
    })
    .await;
    let harness = Harness::builder()
        .lambda(&lambda)
        .wait_time_scale(0.001)
        .start()
        .await;
    let retry = json!({"Retry": [{"ErrorEquals": ["Boom"]}], "End": true});
    let events = run(&harness, "direct", one(direct(retry)), json!({"a": 1})).await;

    assert_eq!(
        chain(&events),
        [
            "1←0 ExecutionStarted",
            "2←0 TaskStateEntered",
            "3←2 LambdaFunctionScheduled",
            "4←3 LambdaFunctionStarted",
            "5←4 LambdaFunctionFailed",
            "6←5 LambdaFunctionScheduled",
            "7←6 LambdaFunctionStarted",
            "8←7 LambdaFunctionSucceeded",
            "9←8 TaskStateExited",
            "10←9 ExecutionSucceeded",
        ]
    );
    // TimeoutSeconds を書いていないので、timeoutInSeconds は無い。
    assert_eq!(
        details(&events[2], "lambdaFunctionScheduledEventDetails"),
        &json!({"resource": FUNCTION, "input": "{\"a\":1}", "inputDetails": {"truncated": false}})
    );
    let started = events[3].as_object().unwrap();
    assert!(
        started.keys().all(|key| !key.ends_with("EventDetails")),
        "{started:?}"
    );
    assert_eq!(
        details(&events[4], "lambdaFunctionFailedEventDetails"),
        &json!({"error": "Boom", "cause": "{\"errorType\":\"Boom\"}"})
    );
    assert_eq!(
        details(&events[7], "lambdaFunctionSucceededEventDetails"),
        &json!({"output": "5", "outputDetails": {"truncated": false}})
    );
}

#[tokio::test]
async fn retry_を使い切ると最後の失敗のすぐ後に_execution_failed() {
    let lambda = FakeLambda::start(|_, _| boom()).await;
    let harness = Harness::builder()
        .lambda(&lambda)
        .wait_time_scale(0.001)
        .start()
        .await;
    let retry = json!({"Retry": [{"ErrorEquals": ["Boom"], "MaxAttempts": 1}], "End": true});
    let events = run(&harness, "exhausted", one(invoke(retry)), json!({})).await;

    assert_eq!(
        chain(&events)[4..],
        [
            "5←4 TaskFailed",
            "6←5 TaskScheduled",
            "7←6 TaskStarted",
            "8←7 TaskFailed",
            "9←8 ExecutionFailed",
        ]
    );
    let failure = json!({"error": "Boom", "cause": "{\"errorType\":\"Boom\"}"});
    assert_eq!(
        details(&events[7], "taskFailedEventDetails"),
        &merge(
            json!({"resourceType": "lambda", "resource": "invoke"}),
            failure.clone()
        )
    );
    assert_eq!(details(&events[8], "executionFailedEventDetails"), &failure);
}

#[tokio::test]
async fn catch_で移るときも_task_state_exited_が出て_出力は_result_path_の後の値() {
    let lambda = FakeLambda::start(|call, _| match call.function.as_str() {
        "slow" => LambdaReply::ok(json!(1)).delay(Duration::from_secs(30)),
        _ => boom(),
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let definition = |function: &str| {
        json!({"StartAt": "A", "States": {
            "A": {"Type": "Task", "Resource": "arn:aws:states:::lambda:invoke",
                "Parameters": {"FunctionName": function}, "TimeoutSeconds": 1,
                "Catch": [{"ErrorEquals": ["States.ALL"], "ResultPath": "$.e", "Next": "B"}],
                "End": true},
            "B": {"Type": "Pass", "End": true},
        }})
    };

    let failed = run(&harness, "caught", definition("f"), json!({"a": 1})).await;
    let rest = [
        "6←5 TaskStateExited",
        "7←6 PassStateEntered",
        "8←7 PassStateExited",
        "9←8 ExecutionSucceeded",
    ];
    assert_eq!(chain(&failed)[4], "5←4 TaskFailed");
    assert_eq!(chain(&failed)[5..], rest);
    assert_eq!(
        failed[5]["stateExitedEventDetails"]["output"],
        json!({"a": 1, "e": {"Error": "Boom", "Cause": "{\"errorType\":\"Boom\"}"}}).to_string()
    );

    let timed_out = run(&harness, "timeout", definition("slow"), json!({})).await;
    assert_eq!(chain(&timed_out)[4], "5←4 TaskTimedOut");
    assert_eq!(chain(&timed_out)[5..], rest);
    // cause は無い。
    assert_eq!(
        details(&timed_out[4], "taskTimedOutEventDetails"),
        &json!({"resourceType": "lambda", "resource": "invoke", "error": "States.Timeout"})
    );
}

#[tokio::test]
async fn 直に書いた_task_の時間切れは_lambda_function_timed_out() {
    let lambda =
        FakeLambda::start(|_, _| LambdaReply::ok(json!(1)).delay(Duration::from_secs(30))).await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let state = direct(json!({"TimeoutSeconds": 1, "End": true}));
    let events = run(&harness, "timeout", one(state), json!({})).await;

    assert_eq!(
        chain(&events)[4..],
        ["5←4 LambdaFunctionTimedOut", "6←5 ExecutionFailed"]
    );
    assert_eq!(
        events[2]["lambdaFunctionScheduledEventDetails"]["timeoutInSeconds"],
        1
    );
    let error = json!({"error": "States.Timeout"});
    assert_eq!(
        details(&events[4], "lambdaFunctionTimedOutEventDetails"),
        &error
    );
    assert_eq!(details(&events[5], "executionFailedEventDetails"), &error);
}

#[tokio::test]
async fn ステートの中で決まる失敗は_入ったイベントのすぐ後に_execution_failed() {
    let harness = Harness::start().await;
    let failure = |error: &str, cause: &str| json!({"error": error, "cause": cause});
    for (name, state, kind, expected) in [
        ("empty", json!({"Type": "Fail"}), "Fail", Some(json!({}))),
        (
            "fail",
            json!({"Type": "Fail", "Error": "E", "Cause": "c"}),
            "Fail",
            Some(failure("E", "c")),
        ),
        (
            "path",
            json!({"Type": "Pass", "InputPath": "$.none", "End": true}),
            "Pass",
            None,
        ),
        (
            "choice",
            json!({"Type": "Choice", "Choices": [{"Variable": "$.k", "StringEquals": "x", "Next": "A"}]}),
            "Choice",
            None,
        ),
        // Parameters が解決しなければ TaskScheduled は出ない。
        (
            "parameters",
            invoke(
                json!({"Parameters": {"FunctionName": "f", "Payload.$": "$.none"}, "End": true}),
            ),
            "Task",
            None,
        ),
        // 関数名が文字列でないときは未実測。解決しないときと同じにする。
        (
            "function-name",
            invoke(json!({"Parameters": {"FunctionName.$": "$.k"}, "End": true})),
            "Task",
            None,
        ),
    ] {
        let events = run(&harness, name, one(state), json!({"k": 1})).await;
        assert_eq!(
            chain(&events)[1..],
            [
                format!("2←0 {kind}StateEntered"),
                "3←2 ExecutionFailed".into()
            ],
            "{name}"
        );
        let found = details(&events[2], "executionFailedEventDetails");
        match expected {
            Some(expected) => assert_eq!(found, &expected, "{name}"),
            None => assert_eq!(found["error"], "States.Runtime", "{name}"),
        }
    }
}

/// 関数が自分で `States.Runtime` を名乗ったときも、呼び出しの失敗は残す（本物での並びは未実測）。
#[tokio::test]
async fn 関数の_error_type_が_states_runtime_でも_task_failed_が出る() {
    let lambda = FakeLambda::start(|_, _| {
        LambdaReply::raw(200, r#"{"errorType":"States.Runtime"}"#.into())
            .header("x-amz-function-error", "Unhandled")
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let events = run(
        &harness,
        "named",
        one(invoke(json!({"End": true}))),
        json!({}),
    )
    .await;
    assert_eq!(
        chain(&events)[3..],
        ["4←3 TaskStarted", "5←4 TaskFailed", "6←5 ExecutionFailed"]
    );
}

#[tokio::test]
async fn 実行の時間切れは_previous_event_id_が_0() {
    let lambda =
        FakeLambda::start(|_, _| LambdaReply::ok(json!(1)).delay(Duration::from_secs(30))).await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let limited = |state| merge(one(state), json!({"TimeoutSeconds": 1}));

    let wait = json!({"Type": "Wait", "Seconds": 600, "End": true});
    let events = run(&harness, "wait", limited(wait), json!({})).await;
    assert_eq!(
        chain(&events)[1..],
        ["2←0 WaitStateEntered", "3←0 ExecutionTimedOut"]
    );
    assert_eq!(
        details(&events[2], "executionTimedOutEventDetails"),
        &json!({"error": "States.Timeout"})
    );

    let task = invoke(json!({"End": true}));
    let events = run(&harness, "task", limited(task), json!({})).await;
    assert_eq!(
        chain(&events)[3..],
        ["4←3 TaskStarted", "5←0 ExecutionTimedOut"]
    );
}

#[tokio::test]
async fn 止めると最後に_execution_aborted_が_1_つだけ付く() {
    let lambda = FakeLambda::start(|call, _| match call.function.as_str() {
        "slow" => LambdaReply::ok(json!(1)).delay(Duration::from_secs(30)),
        _ => boom(),
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let retry = json!({"Retry": [{"ErrorEquals": ["Boom"], "IntervalSeconds": 600}], "End": true});
    let slow = json!({"Parameters": {"FunctionName": "slow"}, "End": true});
    for (name, state, last, given) in [
        (
            "wait",
            json!({"Type": "Wait", "Seconds": 600, "End": true}),
            "WaitStateEntered",
            json!({}),
        ),
        (
            "task",
            invoke(slow),
            "TaskStarted",
            json!({"error": "E", "cause": "c"}),
        ),
        ("retry", invoke(retry), "TaskFailed", json!({"error": ""})),
    ] {
        let machine = harness.create(name, one(state)).await;
        let arn = harness.start_execution(&machine, json!({})).await;
        // 走っている実行も、そこまでのイベントが読める。
        wait_for(&harness, &arn, last).await;
        let before = harness.history(&arn).await;
        assert_eq!(before.last().unwrap()["type"], last, "{name}");

        let stop = merge(json!({"executionArn": arn}), given.clone());
        let stopped = harness.ok("StopExecution", stop.clone()).await;
        // 終わった実行をもう一度止めても増えない。
        harness.ok("StopExecution", stop).await;

        let events = harness.history(&arn).await;
        assert_eq!(events[..before.len()], before, "{name}");
        assert_eq!(events.len(), before.len() + 1, "{name}");
        let aborted = events.last().unwrap();
        assert_eq!(
            chain(std::slice::from_ref(aborted)),
            [format!("{}←0 ExecutionAborted", events.len())]
        );
        assert_eq!(aborted["timestamp"], stopped["stopDate"], "{name}");
        assert_eq!(
            details(aborted, "executionAbortedEventDetails"),
            &given,
            "{name}"
        );
    }
}
