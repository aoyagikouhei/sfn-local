//! StopExecution の応答・止めた後の見え方・検証。期待する値は 2026-12-22 に本物で測ったもの。

mod common;

use std::time::Duration;

use common::{ACCOUNT_ID, FakeLambda, Harness, LambdaReply};
use serde_json::{Value, json};

const NS: &str = "com.amazonaws.swf.service.v2.model";
const VALIDATE: &str = "com.amazon.coral.validate#ValidationException";
const SERVICE: &str = "com.amazon.coral.service";
const LIMIT: Duration = Duration::from_secs(5);

fn waiting() -> Value {
    json!({"StartAt": "W", "States": {"W": {"Type": "Wait", "Seconds": 600, "End": true}}})
}

/// `f` を呼ぶ Task。
fn task(next: Value) -> Value {
    let mut task = json!({"Type": "Task", "Resource": "arn:aws:states:::lambda:invoke",
        "Parameters": {"FunctionName": "f"}});
    for (key, value) in next.as_object().unwrap() {
        task[key] = value.clone();
    }
    task
}

fn execution_arn(name: &str) -> String {
    format!("arn:aws:states:us-east-1:{ACCOUNT_ID}:execution:{name}")
}

async fn stop(harness: &Harness, body: Value) -> Value {
    tokio::time::timeout(LIMIT, harness.ok("StopExecution", body))
        .await
        .expect("すぐに返る")
}

#[tokio::test]
async fn 止めると_aborted_になり_渡した_error_と_cause_だけが出る() {
    let harness = Harness::start().await;
    let machine = harness.create("waiting", waiting()).await;

    for given in [
        json!({}),
        json!({"error": "MyError", "cause": "my cause"}),
        json!({"error": "MyError"}),
        json!({"cause": "my cause"}),
        json!({"error": "", "cause": ""}),
        json!({"error": null, "cause": null}),
        json!({"error": "e".repeat(256), "cause": "c".repeat(32_768)}),
    ] {
        let arn = harness.start_execution(&machine, json!({})).await;
        let running = harness.describe(&arn).await;

        let mut body = given.clone();
        body["executionArn"] = json!(arn);
        let stopped = stop(&harness, body).await;

        let mut expected = running.clone();
        expected["status"] = json!("ABORTED");
        expected["stopDate"] = stopped["stopDate"].clone();
        for (key, value) in given.as_object().unwrap() {
            if !value.is_null() {
                expected[key] = value.clone();
            }
        }
        assert_eq!(harness.describe(&arn).await, expected, "{given}");
        assert_eq!(stopped, json!({"stopDate": expected["stopDate"]}));
        assert!(stopped["stopDate"].as_f64() >= running["startDate"].as_f64());
    }
}

#[tokio::test]
async fn 止めた実行は_list_executions_に_aborted_で出る() {
    let harness = Harness::start().await;
    let machine = harness.create("waiting", waiting()).await;
    let arn = harness.start_execution(&machine, json!({})).await;
    harness.start_execution(&machine, json!({})).await;
    let stopped = stop(&harness, json!({"executionArn": arn})).await;

    let listed = harness
        .ok(
            "ListExecutions",
            json!({"stateMachineArn": machine, "statusFilter": "ABORTED"}),
        )
        .await;
    let items = listed["executions"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["executionArn"], json!(arn));
    assert_eq!(items[0]["stopDate"], stopped["stopDate"]);
}

/// TIMED_OUT だけは本物で測っていない（ほかの終わった実行と同じにしている）。
#[tokio::test]
async fn 終わった実行を止めても変わらず_元の_stop_date_を返す() {
    let harness = Harness::start().await;
    let mut timed_out = waiting();
    timed_out["TimeoutSeconds"] = json!(1);
    let ended = [
        ("SUCCEEDED", json!({"Type": "Succeed"})),
        (
            "FAILED",
            json!({"Type": "Fail", "Error": "E", "Cause": "c"}),
        ),
    ]
    .map(|(status, state)| (status, json!({"StartAt": "A", "States": {"A": state}})))
    .into_iter()
    .chain([("TIMED_OUT", timed_out), ("ABORTED", waiting())]);

    for (status, definition) in ended {
        let machine = harness.create(status, definition).await;
        let arn = harness.start_execution(&machine, json!({})).await;
        if status == "ABORTED" {
            stop(
                &harness,
                json!({"executionArn": arn, "error": "First", "cause": "first"}),
            )
            .await;
        }
        let before = harness.wait(&arn).await;
        assert_eq!(before["status"], status);

        tokio::time::sleep(Duration::from_millis(5)).await;
        let late = json!({"executionArn": arn, "error": "Late", "cause": "late"});
        assert_eq!(
            stop(&harness, late).await,
            json!({"stopDate": before["stopDate"]}),
            "{status}"
        );
        assert_eq!(harness.describe(&arn).await, before);
    }
}

#[tokio::test]
async fn 止めた実行と同じ名前では始められない() {
    let harness = Harness::start().await;
    let machine = harness.create("waiting", waiting()).await;
    let start = |input: &str| json!({"stateMachineArn": machine, "name": "same", "input": input});
    harness.ok("StartExecution", start("{}")).await;
    let arn = execution_arn("waiting:same");
    stop(&harness, json!({"executionArn": arn})).await;

    for input in ["{}", r#"{"x": 1}"#] {
        let reply = harness.call("StartExecution", start(input)).await;
        assert_eq!(reply.status, 400);
        assert_eq!(
            reply.body,
            json!({"__type": format!("{NS}#ExecutionAlreadyExists"),
                "message": format!("Execution Already Exists: '{arn}'")})
        );
    }
}

/// 1 秒待ってから Lambda を呼ぶ流れ。
fn wait_then_task() -> Value {
    json!({"StartAt": "W", "States": {
        "W": {"Type": "Wait", "Seconds": 1, "Next": "T"}, "T": task(json!({"End": true}))}})
}

/// Lambda が `before` 回呼ばれてから止め、その後は呼ばれないことを見る。どの定義も、止めなければ 1 秒後に次を呼ぶ。
async fn no_call_after_stop(definition: Value, before: usize) {
    let lambda = FakeLambda::start(|call, _| match call.function.as_str() {
        "slow" => LambdaReply::ok(json!({})).delay(Duration::from_secs(1)),
        _ => LambdaReply::raw(500, "{}".into()),
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let machine = harness.create("machine", definition).await;
    let arn = harness
        .start_execution(&machine, json!({"items": [1, 2, 3]}))
        .await;
    tokio::time::timeout(LIMIT, async {
        while lambda.calls().len() < before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("呼び出しが届く");
    // 呼び出しの応答が戻って、待ちに入るまで。
    tokio::time::sleep(Duration::from_millis(100)).await;

    stop(&harness, json!({"executionArn": arn})).await;

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(lambda.calls().len(), before);
    assert_eq!(harness.describe(&arn).await["status"], "ABORTED");
}

#[tokio::test]
async fn wait_の途中で止めると_lambda_を呼ばない() {
    no_call_after_stop(wait_then_task(), 0).await;
}

#[tokio::test]
async fn retry_の待ちの間に止めるとやり直さない() {
    let retry = json!({"Retry": [{"ErrorEquals": ["States.ALL"], "IntervalSeconds": 1, "BackoffRate": 1.0,
        "MaxAttempts": 100}], "End": true});
    let definition = json!({"StartAt": "T", "States": {"T": task(retry)}});
    no_call_after_stop(definition, 1).await;
}

#[tokio::test]
async fn lambda_の応答を待っている間に止めると次の_lambda_を呼ばない() {
    let mut slow = task(json!({"Next": "T"}));
    slow["Parameters"]["FunctionName"] = json!("slow");
    let definition =
        json!({"StartAt": "S", "States": {"S": slow, "T": task(json!({"End": true}))}});
    no_call_after_stop(definition, 1).await;
}

#[tokio::test]
async fn map_の子が待っている間に止めると子も止まる() {
    let mut children = wait_then_task();
    children["ProcessorConfig"] = json!({"Mode": "DISTRIBUTED", "ExecutionType": "STANDARD"});
    let definition = json!({"StartAt": "M", "States": {"M": {"Type": "Map", "ItemsPath": "$.items",
        "ItemProcessor": children, "End": true}}});
    no_call_after_stop(definition, 0).await;
}

#[tokio::test]
async fn 待ちの無いループも止まる() {
    let harness = Harness::start().await;
    let definition = json!({"StartAt": "P", "States": {
        "P": {"Type": "Pass", "Next": "Q"}, "Q": {"Type": "Pass", "Next": "P"}}});
    let machine = harness.create("loop", definition).await;
    let arn = harness.start_execution(&machine, json!({})).await;
    stop(&harness, json!({"executionArn": arn})).await;
    assert_eq!(harness.describe(&arn).await["status"], "ABORTED");
}

fn violation(texts: &[&str]) -> Value {
    let noun = if texts.len() == 1 { "error" } else { "errors" };
    let count = texts.len();
    json!({"__type": VALIDATE,
        "message": format!("{count} validation {noun} detected: {}", texts.join("; "))})
}

#[tokio::test]
async fn 引数の誤り() {
    let harness = Harness::start().await;
    let machine = harness.create("waiting", waiting()).await;
    let live = harness.start_execution(&machine, json!({})).await;
    let missing = execution_arn("waiting:none");
    let long = "a".repeat(257);

    const TOO_LONG_ERROR: &str = "Value at 'error' failed to satisfy constraint: Member must have length less than or equal to 256";
    const TOO_LONG_CAUSE: &str = "Value at 'cause' failed to satisfy constraint: Member must have length less than or equal to 32768";
    const NO_ARN: &str =
        "Value null at 'executionArn' failed to satisfy constraint: Member must not be null";
    let not_a_string = json!({"__type": format!("{SERVICE}#SerializationException"),
        "Message": "NUMBER_VALUE can not be converted to a String"});

    for (body, expected) in [
        (json!({}), violation(&[NO_ARN])),
        (json!({"executionArn": null}), violation(&[NO_ARN])),
        (
            json!({"executionArn": ""}),
            violation(&[
                "Value '' at 'executionArn' failed to satisfy constraint: Member must have length greater than or equal to 1",
            ]),
        ),
        (
            json!({"executionArn": long}),
            violation(&[&format!(
                "Value '{long}' at 'executionArn' failed to satisfy constraint: Member must have length less than or equal to 256"
            )]),
        ),
        (
            json!({"executionArn": live, "error": long}),
            violation(&[TOO_LONG_ERROR]),
        ),
        (
            json!({"executionArn": live, "cause": "c".repeat(32_769)}),
            violation(&[TOO_LONG_CAUSE]),
        ),
        // 2 つ以上の並びは未実測。
        (
            json!({"error": long, "cause": "c".repeat(32_769)}),
            violation(&[NO_ARN, TOO_LONG_ERROR, TOO_LONG_CAUSE]),
        ),
        // 長さの誤りは、ARN の形と実行の有無より先に出る。
        (
            json!({"executionArn": "abc", "error": long}),
            violation(&[TOO_LONG_ERROR]),
        ),
        (
            json!({"executionArn": missing, "error": long}),
            violation(&[TOO_LONG_ERROR]),
        ),
        (
            json!({"executionArn": live, "error": 1}),
            not_a_string.clone(),
        ),
        (
            json!({"executionArn": live, "cause": 1}),
            not_a_string.clone(),
        ),
        (json!({"executionArn": 1}), not_a_string),
    ] {
        let reply = harness.call("StopExecution", body.clone()).await;
        assert_eq!(reply.status, 400, "{body}");
        assert_eq!(reply.body, expected, "{body}");
    }
    assert_eq!(harness.describe(&live).await["status"], "RUNNING");
}

#[tokio::test]
async fn arn_の誤りと無い実行() {
    let harness = Harness::start().await;
    harness.create("waiting", waiting()).await;
    let error =
        |name: &str, message: String| json!({"__type": format!("{NS}#{name}"), "message": message});

    for arn in [
        execution_arn("waiting:none"),
        execution_arn("no-such-machine:run"),
        execution_arn("waiting:a*b"),
    ] {
        let reply = harness
            .call("StopExecution", json!({"executionArn": arn}))
            .await;
        assert_eq!(reply.status, 400);
        assert_eq!(
            reply.body,
            error(
                "ExecutionDoesNotExist",
                format!("Execution Does Not Exist: '{arn}'")
            )
        );
    }

    // ARN の形の誤りの全部は `arn::check_execution_arn` のテストで見る。ここでは自分のリージョンとアカウントで見ていること。
    let other_region = execution_arn("waiting:run").replace("us-east-1", "eu-west-1");
    let reply = harness
        .call("StopExecution", json!({"executionArn": other_region}))
        .await;
    assert_eq!(reply.status, 400);
    assert_eq!(
        reply.body,
        error(
            "InvalidArn",
            format!(
                "Invalid Arn: 'Expected the ARN {other_region} to be within region (us-east-1).'"
            )
        )
    );

    let other_account = execution_arn("waiting:run").replace(ACCOUNT_ID, "999999999999");
    let reply = harness
        .call("StopExecution", json!({"executionArn": other_account}))
        .await;
    assert_eq!(reply.status, 400);
    assert_eq!(
        reply.body,
        json!({"__type": format!("{SERVICE}#AccessDeniedException"),
            "Message": format!("User: arn:aws:iam::{ACCOUNT_ID}:root is not authorized to access this resource")})
    );
}
