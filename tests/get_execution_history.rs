//! GetExecutionHistory の引数と検証。期待する値は 2026-12-22 に本物で測ったもの。

mod common;

use common::{ACCOUNT_ID, Harness, chain};
use serde_json::{Value, json};

const NS: &str = "com.amazonaws.swf.service.v2.model";
const VALIDATE: &str = "com.amazon.coral.validate#ValidationException";
const SERVICE: &str = "com.amazon.coral.service";

/// 6 つのイベントを残して終わる実行。
async fn finished(harness: &Harness, name: &str) -> String {
    let definition = json!({"StartAt": "A", "States": {
        "A": {"Type": "Pass", "Next": "B"},
        "B": {"Type": "Pass", "End": true},
    }});
    let machine = harness.create(name, definition).await;
    let arn = harness.start_execution(&machine, json!({})).await;
    harness.wait(&arn).await;
    arn
}

async fn get(harness: &Harness, arn: &str, extra: Value) -> Value {
    harness.ok("GetExecutionHistory", request(arn, extra)).await
}

fn request(arn: &str, extra: Value) -> Value {
    let mut body = json!({"executionArn": arn});
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    body
}

fn ids(body: &Value) -> Vec<u64> {
    let events = body["events"].as_array().unwrap();
    events.iter().map(|e| e["id"].as_u64().unwrap()).collect()
}

#[tokio::test]
async fn 逆順は_id_を変えずに新しいものから返す() {
    let harness = Harness::start().await;
    let arn = finished(&harness, "m").await;

    let forward = harness.history(&arn).await;
    let body = get(&harness, &arn, json!({"reverseOrder": true})).await;
    let mut reversed = body["events"].as_array().unwrap().clone();
    assert_eq!(chain(&reversed)[0], "6←5 ExecutionSucceeded");
    reversed.reverse();
    assert_eq!(reversed, forward);
}

#[tokio::test]
async fn max_results_で切り_next_token_で続きを読む() {
    let harness = Harness::start().await;
    let arn = finished(&harness, "m").await;

    // 0 と、ちょうどの件数では全部返り、続きは無い。1.5 は 1 になる。
    for max in [json!(0), json!(6), json!(1000), Value::Null] {
        let body = get(&harness, &arn, json!({"maxResults": max})).await;
        assert_eq!(ids(&body), [1, 2, 3, 4, 5, 6], "{max}");
        assert!(body.get("nextToken").is_none(), "{max}");
    }
    let body = get(&harness, &arn, json!({"maxResults": 1.5})).await;
    assert_eq!(ids(&body), [1]);

    for (reverse, pages) in [
        (false, [vec![1, 2], vec![3, 4, 5], vec![6]]),
        (true, [vec![6, 5], vec![4, 3, 2], vec![1]]),
    ] {
        let page = |extra: Value| {
            let mut extra = extra;
            extra["reverseOrder"] = json!(reverse);
            get(&harness, &arn, extra)
        };
        let first = page(json!({"maxResults": 2})).await;
        assert_eq!(ids(&first), pages[0]);
        // maxResults も includeExecutionData も、ページの間で変えてよい。
        let second = page(json!({"maxResults": 3, "includeExecutionData": false,
            "nextToken": first["nextToken"]}))
        .await;
        assert_eq!(ids(&second), pages[1]);
        let last = page(json!({"nextToken": second["nextToken"]})).await;
        assert_eq!(ids(&last), pages[2]);
        assert!(last.get("nextToken").is_none());
    }
}

#[tokio::test]
async fn 向きや実行を変えた_next_token_は_invalid_token() {
    let harness = Harness::start().await;
    let arn = finished(&harness, "m").await;
    let other = finished(&harness, "other").await;
    let first = get(&harness, &arn, json!({"maxResults": 1})).await;
    let token = &first["nextToken"];

    for (arn, extra) in [
        (&arn, json!({"nextToken": token, "reverseOrder": true})),
        (&other, json!({"nextToken": token})),
        (&arn, json!({"nextToken": "abc"})),
    ] {
        let reply = harness
            .call("GetExecutionHistory", request(arn, extra))
            .await;
        assert_eq!(reply.status, 400);
        // ListExecutions の文言とは違う。
        assert_eq!(
            reply.body,
            json!({"__type": format!("{NS}#InvalidToken"), "message": "Invalid Token"})
        );
    }
}

#[tokio::test]
async fn include_execution_data_が偽なら入出力だけが消える() {
    let harness = Harness::start().await;
    let task = json!({"StartAt": "T", "States": {"T": {"Type": "Task",
        "Resource": "arn:aws:states:::lambda:invoke",
        "Parameters": {"FunctionName": "f"},
        "Catch": [{"ErrorEquals": ["States.ALL"], "Next": "S"}], "End": true},
        "S": {"Type": "Succeed"}}});
    let machine = harness.create("m", task).await;
    let arn = harness.start_execution(&machine, json!({})).await;
    harness.wait(&arn).await;

    let full = harness.history(&arn).await;
    let body = get(&harness, &arn, json!({"includeExecutionData": false})).await;
    let events = body["events"].as_array().unwrap();
    assert_eq!(chain(events), chain(&full));

    let role = &full[0]["executionStartedEventDetails"]["roleArn"];
    assert_eq!(
        events[0]["executionStartedEventDetails"],
        json!({"roleArn": role})
    );
    assert_eq!(events[1]["stateEnteredEventDetails"], json!({"name": "T"}));
    // parameters と、失敗の error・cause は残る。
    assert_eq!(events[2], full[2]);
    assert_eq!(
        events[2]["taskScheduledEventDetails"]["parameters"],
        "{\"FunctionName\":\"f\"}"
    );
    assert_eq!(events[4], full[4]);
    assert_eq!(events[4]["type"], "TaskFailed");
    assert_eq!(events[5]["stateExitedEventDetails"], json!({"name": "T"}));
    // 詳細そのものは、空になっても残る。
    assert_eq!(
        events.last().unwrap()["executionSucceededEventDetails"],
        json!({})
    );

    // 真偽値の文字列は受け付ける。
    let text = get(&harness, &arn, json!({"includeExecutionData": "true"})).await;
    assert_eq!(text["events"], json!(full));
    let text = get(&harness, &arn, json!({"includeExecutionData": "false"})).await;
    assert_eq!(text["events"], body["events"]);
}

#[tokio::test]
async fn 検証は引数の形_arn_の形_実行の有無_トークンの順() {
    let harness = Harness::start().await;
    let known = finished(&harness, "m").await;
    let missing = format!("arn:aws:states:us-east-1:{ACCOUNT_ID}:execution:m:none");
    let machine = format!("arn:aws:states:us-east-1:{ACCOUNT_ID}:stateMachine:m");
    let one = |text: &str| format!("1 validation error detected: {text}");

    for (body, kind, message) in [
        (
            json!({}),
            VALIDATE.to_string(),
            one(
                "Value null at 'executionArn' failed to satisfy constraint: Member must not be null",
            ),
        ),
        (
            json!({"executionArn": "abc", "maxResults": -1}),
            VALIDATE.into(),
            one(
                "Value '-1' at 'maxResults' failed to satisfy constraint: Member must have value greater than or equal to 0",
            ),
        ),
        (
            json!({"executionArn": known, "maxResults": 1001}),
            VALIDATE.into(),
            one(
                "Value '1001' at 'maxResults' failed to satisfy constraint: Member must have value less than or equal to 1000",
            ),
        ),
        (
            json!({"executionArn": known, "nextToken": ""}),
            VALIDATE.into(),
            one(
                "Value '' at 'nextToken' failed to satisfy constraint: Member must have length greater than or equal to 1",
            ),
        ),
        (
            json!({"executionArn": machine, "nextToken": "abc"}),
            format!("{NS}#InvalidArn"),
            "Invalid Arn: 'Resource type not valid in this context: stateMachine'".into(),
        ),
        (
            json!({"executionArn": missing, "nextToken": "abc"}),
            format!("{NS}#ExecutionDoesNotExist"),
            format!("Execution Does Not Exist: '{missing}'"),
        ),
    ] {
        let reply = harness.call("GetExecutionHistory", body.clone()).await;
        assert_eq!(reply.status, 400, "{body}");
        assert_eq!(
            reply.body,
            json!({"__type": kind, "message": message}),
            "{body}"
        );
    }

    let serialization = format!("{SERVICE}#SerializationException");
    let reply = harness
        .call(
            "GetExecutionHistory",
            request(&known, json!({"maxResults": "1"})),
        )
        .await;
    assert_eq!(
        reply.body,
        json!({"__type": serialization, "Message": "STRING_VALUE can not be converted to an Integer"})
    );
    // 真偽値と読めない値の文言は未実測で、付けない。
    for value in [json!("yes"), json!(1)] {
        let reply = harness
            .call(
                "GetExecutionHistory",
                request(&known, json!({"reverseOrder": value})),
            )
            .await;
        assert_eq!(reply.body, json!({"__type": serialization}), "{value}");
    }
}
