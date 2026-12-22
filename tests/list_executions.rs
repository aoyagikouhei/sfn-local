//! ListExecutions の並び・絞り込み・ページ送り・検証。期待する値は 2026-12-22 に本物で測ったもの。

mod common;

use std::time::Duration;

use common::{ACCOUNT_ID, FakeLambda, Harness, LambdaReply, state_machine_arn};
use serde_json::{Value, json};

const NS: &str = "com.amazonaws.swf.service.v2.model";
const VALIDATE: &str = "com.amazon.coral.validate#ValidationException";
const SERIALIZATION: &str = "com.amazon.coral.service#SerializationException";
const STATUSES: &str = "[SUCCEEDED, TIMED_OUT, PENDING_REDRIVE, ABORTED, FAILED, RUNNING]";

/// 入力の `go` が `fail` なら失敗、`wait` なら走ったまま、ほかは成功する。
fn by_input() -> Value {
    json!({"StartAt": "C", "States": {
        "C": {"Type": "Choice", "Default": "Ok", "Choices": [
            {"Variable": "$.go", "StringEquals": "fail", "Next": "Ng"},
            {"Variable": "$.go", "StringEquals": "wait", "Next": "Wait"},
        ]},
        "Ok": {"Type": "Succeed"},
        "Ng": {"Type": "Fail", "Error": "E"},
        "Wait": {"Type": "Wait", "Seconds": 600, "End": true},
    }})
}

/// 名前を付けて始める。`wait` のほかは終わるまで待つ。
async fn start(harness: &Harness, arn: &str, name: &str, go: &str) -> Value {
    let started = harness
        .ok(
            "StartExecution",
            json!({"stateMachineArn": arn, "name": name, "input": json!({"go": go}).to_string()}),
        )
        .await;
    let execution_arn = started["executionArn"].as_str().unwrap();
    if go == "wait" {
        harness.describe(execution_arn).await
    } else {
        harness.wait(execution_arn).await
    }
}

fn names(listed: &Value) -> Vec<&str> {
    listed["executions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect()
}

/// 名前の順と始めた順を変えた 5 件（実測と同じ並べ方）。
async fn five(harness: &Harness) -> String {
    let arn = harness.create("listed", by_input()).await;
    for (name, go) in [
        ("e3", "ok"),
        ("e1", "fail"),
        ("e5", "wait"),
        ("e2", "wait"),
        ("e4", "ok"),
    ] {
        start(harness, &arn, name, go).await;
    }
    arn
}

#[tokio::test]
async fn 新しく始まったものから並び_1_件の形は実測どおり() {
    let harness = Harness::start().await;
    let arn = harness.create("listed", by_input()).await;
    let first = start(&harness, &arn, "b", "ok").await;
    let second = start(&harness, &arn, "a", "wait").await;

    let listed = harness
        .ok("ListExecutions", json!({"stateMachineArn": arn}))
        .await;
    let base = format!("arn:aws:states:us-east-1:{ACCOUNT_ID}:execution:listed");
    assert_eq!(
        listed,
        json!({"executions": [
            {"executionArn": format!("{base}:a"), "stateMachineArn": arn, "name": "a", "status": "RUNNING",
             "redriveCount": 0, "startDate": second["startDate"]},
            {"executionArn": format!("{base}:b"), "stateMachineArn": arn, "name": "b", "status": "SUCCEEDED",
             "redriveCount": 0, "startDate": first["startDate"], "stopDate": first["stopDate"]},
        ]})
    );
}

#[tokio::test]
async fn status_filter_で絞る() {
    let harness = Harness::start().await;
    let arn = five(&harness).await;

    for (status, expected) in [
        ("RUNNING", vec!["e2", "e5"]),
        ("SUCCEEDED", vec!["e4", "e3"]),
        ("FAILED", vec!["e1"]),
        ("TIMED_OUT", vec![]),
        ("ABORTED", vec![]),
    ] {
        let listed = harness
            .ok(
                "ListExecutions",
                json!({"stateMachineArn": arn, "statusFilter": status}),
            )
            .await;
        assert_eq!(names(&listed), expected, "{status}");
    }
}

#[tokio::test]
async fn 時間切れの実行は_timed_out_で_stop_date_がある() {
    let lambda =
        FakeLambda::start(|_, _| LambdaReply::ok(json!({})).delay(Duration::from_secs(30))).await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let arn = harness
        .create(
            "slow",
            json!({"StartAt": "T", "TimeoutSeconds": 1, "States": {"T": {"Type": "Task",
                "Resource": "arn:aws:states:::lambda:invoke", "Parameters": {"FunctionName": "slow"}, "End": true}}}),
        )
        .await;
    let execution_arn = harness.start_execution(&arn, json!({})).await;
    let described = harness.wait(&execution_arn).await;

    let listed = harness
        .ok(
            "ListExecutions",
            json!({"stateMachineArn": arn, "statusFilter": "TIMED_OUT"}),
        )
        .await;
    assert_eq!(listed["executions"][0]["executionArn"], execution_arn);
    assert_eq!(listed["executions"][0]["stopDate"], described["stopDate"]);
}

#[tokio::test]
async fn ページを送ると重ならずに全部出て_最後に_next_token_が無い() {
    let harness = Harness::start().await;
    let arn = five(&harness).await;
    let mut request = json!({"stateMachineArn": arn, "maxResults": 2});

    let mut pages = Vec::new();
    loop {
        let listed = harness.ok("ListExecutions", request.clone()).await;
        pages.push(names(&listed).join(","));
        if pages.len() == 1 {
            // ページの間に始まった実行は、新しい側なので続きには出ない。
            start(&harness, &arn, "late", "ok").await;
        }
        match listed.get("nextToken") {
            Some(token) => request["nextToken"] = token.clone(),
            None => break,
        }
    }
    assert_eq!(pages, ["e4,e2", "e5,e1", "e3"]);
}

#[tokio::test]
async fn max_results_がちょうどの件数か_0_なら全部返して_next_token_は無い() {
    let harness = Harness::start().await;
    let arn = five(&harness).await;

    for max in [0, 5, 1000] {
        let listed = harness
            .ok(
                "ListExecutions",
                json!({"stateMachineArn": arn, "maxResults": max}),
            )
            .await;
        assert_eq!(names(&listed), ["e4", "e2", "e5", "e1", "e3"], "{max}");
        assert!(listed.get("nextToken").is_none(), "{max}");
    }
}

#[tokio::test]
async fn max_results_を省くと_100_件ずつ返す() {
    let harness = Harness::start().await;
    let arn = harness.create("listed", by_input()).await;
    for _ in 0..101 {
        harness.start_execution(&arn, json!({"go": "ok"})).await;
    }

    for request in [
        json!({"stateMachineArn": arn}),
        json!({"stateMachineArn": arn, "maxResults": 0}),
    ] {
        let mut request = request;
        let listed = harness.ok("ListExecutions", request.clone()).await;
        assert_eq!(names(&listed).len(), 100);
        request["nextToken"] = listed["nextToken"].clone();
        let rest = harness.ok("ListExecutions", request).await;
        assert_eq!(names(&rest).len(), 1);
        assert!(rest.get("nextToken").is_none());
    }
}

#[tokio::test]
async fn next_token_は_max_results_や_status_filter_やステートマシンを変えても使える() {
    let harness = Harness::start().await;
    let arn = five(&harness).await;
    let never = harness.create("never-run", by_input()).await;
    let first = harness
        .ok(
            "ListExecutions",
            json!({"stateMachineArn": arn, "maxResults": 2}),
        )
        .await;
    let token = &first["nextToken"];

    for (request, expected) in [
        (
            json!({"stateMachineArn": arn, "nextToken": token, "maxResults": 1}),
            vec!["e5"],
        ),
        (
            json!({"stateMachineArn": arn, "nextToken": token}),
            vec!["e5", "e1", "e3"],
        ),
        (
            json!({"stateMachineArn": arn, "nextToken": token, "statusFilter": "SUCCEEDED"}),
            vec!["e3"],
        ),
        (
            json!({"stateMachineArn": never, "nextToken": token}),
            vec![],
        ),
    ] {
        let listed = harness.ok("ListExecutions", request.clone()).await;
        assert_eq!(names(&listed), expected, "{request}");
    }
}

#[tokio::test]
async fn 絞ってから_max_results_で切る() {
    let harness = Harness::start().await;
    let arn = five(&harness).await;
    let mut request = json!({"stateMachineArn": arn, "maxResults": 1, "statusFilter": "SUCCEEDED"});

    let first = harness.ok("ListExecutions", request.clone()).await;
    assert_eq!(names(&first), ["e4"]);
    request["nextToken"] = first["nextToken"].clone();
    let second = harness.ok("ListExecutions", request).await;
    assert_eq!(names(&second), ["e3"]);
    assert!(second.get("nextToken").is_none());
}

#[tokio::test]
async fn 別のステートマシンの実行は混ざらない() {
    let harness = Harness::start().await;
    let arn = harness.create("listed", by_input()).await;
    let prefix = harness.create("listed-2", by_input()).await;
    start(&harness, &arn, "mine", "ok").await;
    start(&harness, &prefix, "other", "ok").await;

    let listed = harness
        .ok("ListExecutions", json!({"stateMachineArn": arn}))
        .await;
    assert_eq!(names(&listed), ["mine"]);
}

#[tokio::test]
async fn 流していないステートマシンと無い版は空の一覧() {
    let harness = Harness::start().await;
    let arn = harness.create("listed", by_input()).await;
    let empty = json!({"executions": []});
    assert_eq!(
        harness
            .ok("ListExecutions", json!({"stateMachineArn": arn}))
            .await,
        empty
    );

    start(&harness, &arn, "e", "ok").await;
    assert_eq!(
        harness
            .ok(
                "ListExecutions",
                json!({"stateMachineArn": format!("{arn}:1")})
            )
            .await,
        empty
    );
}

#[tokio::test]
async fn 小数の_max_results_は切り捨てる() {
    let harness = Harness::start().await;
    let arn = five(&harness).await;
    let listed = harness
        .ok(
            "ListExecutions",
            json!({"stateMachineArn": arn, "maxResults": 1.5}),
        )
        .await;
    assert_eq!(names(&listed), ["e4"]);
}

/// モデル制約の違反の本文。
fn violations(details: &[String]) -> Value {
    let errors = if details.len() == 1 {
        "error"
    } else {
        "errors"
    };
    json!({"__type": VALIDATE, "message": format!(
        "{} validation {errors} detected: {}", details.len(), details.join("; "))})
}

fn violation(value: &str, field: &str, text: &str) -> String {
    format!("Value '{value}' at '{field}' failed to satisfy constraint: {text}")
}

#[tokio::test]
async fn 引数の誤り() {
    let harness = Harness::start().await;
    let arn = harness.create("listed", by_input()).await;
    let map_run = "arn:aws:states:us-east-1:123456789012:mapRun:listed/label:0";
    let long = format!("{arn}{}", "a".repeat(257 - arn.len()));
    let bad_status = |value: &str| {
        violation(
            value,
            "statusFilter",
            &format!("Member must satisfy enum value set: {STATUSES}"),
        )
    };
    let too_many = violation(
        "1001",
        "maxResults",
        "Member must have value less than or equal to 1000",
    );
    let too_short = "Member must have length greater than or equal to 1";
    let plain = |message: &str| json!({"__type": VALIDATE, "message": message});
    let neither = plain("Must provide a StateMachine ARN or MapRun ARN");

    let cases = [
        (
            json!({"stateMachineArn": arn, "statusFilter": "BAD"}),
            violations(&[bad_status("BAD")]),
        ),
        (
            json!({"stateMachineArn": arn, "statusFilter": "running"}),
            violations(&[bad_status("running")]),
        ),
        (
            json!({"stateMachineArn": arn, "statusFilter": ""}),
            violations(&[bad_status("")]),
        ),
        (
            json!({"stateMachineArn": arn, "maxResults": -1}),
            violations(&[violation(
                "-1",
                "maxResults",
                "Member must have value greater than or equal to 0",
            )]),
        ),
        (
            json!({"stateMachineArn": arn, "maxResults": 1001}),
            violations(std::slice::from_ref(&too_many)),
        ),
        (
            json!({"stateMachineArn": arn, "statusFilter": "BAD", "maxResults": 1001}),
            violations(&[bad_status("BAD"), too_many.clone()]),
        ),
        (
            json!({"stateMachineArn": arn, "nextToken": ""}),
            violations(&[violation("", "nextToken", too_short)]),
        ),
        (
            json!({"stateMachineArn": ""}),
            violations(&[violation("", "stateMachineArn", too_short)]),
        ),
        (
            json!({"stateMachineArn": long}),
            violations(&[violation(
                &long,
                "stateMachineArn",
                "Member must have length less than or equal to 256",
            )]),
        ),
        (
            json!({"stateMachineArn": arn, "statusFilter": "PENDING_REDRIVE"}),
            plain(
                "StatusFilter of PENDING_REDRIVE cannot be applied to ListExecutions call with StateMachine ARN",
            ),
        ),
        (
            json!({"stateMachineArn": arn, "redriveFilter": "REDRIVEN"}),
            plain("RedriveFilter cannot be applied to ListExecutions call with StateMachine ARN"),
        ),
        (json!({}), neither.clone()),
        (json!({"stateMachineArn": null}), neither.clone()),
        (
            json!({"stateMachineArn": arn, "mapRunArn": map_run}),
            neither,
        ),
        (
            json!({"stateMachineArn": arn, "maxResults": "1"}),
            json!({"__type": SERIALIZATION, "Message": "STRING_VALUE can not be converted to an Integer"}),
        ),
        (
            json!({"stateMachineArn": 1}),
            json!({"__type": SERIALIZATION, "Message": "NUMBER_VALUE can not be converted to a String"}),
        ),
        // ほかの型の文言は未実測なので付けない。
        (
            json!({"stateMachineArn": []}),
            json!({"__type": SERIALIZATION}),
        ),
        (
            json!({"stateMachineArn": arn, "maxResults": true}),
            json!({"__type": SERIALIZATION}),
        ),
    ];
    for (request, expected) in cases {
        let reply = harness.call("ListExecutions", request.clone()).await;
        assert_eq!(reply.status, 400, "{request}");
        assert_eq!(reply.body, expected, "{request}");
    }
}

#[tokio::test]
async fn arn_の誤りと無いものと_next_token_の誤り() {
    let harness = Harness::start().await;
    let arn = harness.create("listed", by_input()).await;
    let express = harness
        .ok(
            "CreateStateMachine",
            json!({"name": "express", "definition": by_input().to_string(), "type": "EXPRESS",
                   "roleArn": format!("arn:aws:iam::{ACCOUNT_ID}:role/example")}),
        )
        .await["stateMachineArn"]
        .clone();
    let missing = state_machine_arn("missing");
    let execution = "arn:aws:states:us-east-1:123456789012:execution:listed:e";
    let map_run = "arn:aws:states:us-east-1:123456789012:mapRun:listed/label:0";
    let service =
        |code: &str, message: String| json!({"__type": format!("{NS}#{code}"), "message": message});
    let not_an_arn = service(
        "InvalidArn",
        "Invalid Arn: 'Invalid ARN prefix: abc'".into(),
    );
    let does_not_exist = |arn: &str| {
        service(
            "StateMachineDoesNotExist",
            format!("State Machine Does Not Exist: '{arn}'"),
        )
    };
    let too_many = violations(&[violation(
        "1001",
        "maxResults",
        "Member must have value less than or equal to 1000",
    )]);

    let cases = [
        (json!({"stateMachineArn": "abc"}), not_an_arn.clone()),
        (
            json!({"stateMachineArn": execution}),
            service(
                "InvalidArn",
                "Invalid Arn: 'Resource type not valid in this context: execution'".into(),
            ),
        ),
        (
            json!({"stateMachineArn": missing}),
            does_not_exist(&missing),
        ),
        // 無いステートマシンの版と、版ではない後ろ（別名は未実測）。
        (
            json!({"stateMachineArn": format!("{missing}:1")}),
            does_not_exist(&format!("{missing}:1")),
        ),
        (
            json!({"stateMachineArn": format!("{arn}:PROD")}),
            does_not_exist(&format!("{arn}:PROD")),
        ),
        (
            json!({"stateMachineArn": express}),
            service(
                "StateMachineTypeNotSupported",
                "This operation is not supported by this type of state machine".into(),
            ),
        ),
        (
            json!({"mapRunArn": map_run}),
            service(
                "ResourceNotFound",
                format!("Resource not found: '{map_run}'"),
            ),
        ),
        (
            json!({"stateMachineArn": arn, "nextToken": "abc"}),
            service("InvalidToken", "Invalid Token: 'Invalid token'".into()),
        ),
        // 検証の順: 引数の形 → ARN の形 → 有無 → nextToken。
        (
            json!({"stateMachineArn": "abc", "maxResults": 1001}),
            too_many.clone(),
        ),
        (
            json!({"stateMachineArn": missing, "maxResults": 1001}),
            too_many,
        ),
        (
            json!({"stateMachineArn": "abc", "nextToken": "abc"}),
            not_an_arn,
        ),
        (
            json!({"stateMachineArn": missing, "nextToken": "abc"}),
            does_not_exist(&missing),
        ),
    ];
    for (request, expected) in cases {
        let reply = harness.call("ListExecutions", request.clone()).await;
        assert_eq!(reply.status, 400, "{request}");
        assert_eq!(reply.body, expected, "{request}");
    }
}
