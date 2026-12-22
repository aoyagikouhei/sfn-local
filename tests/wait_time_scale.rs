//! 待ち時間の倍率（`SFN_LOCAL_WAIT_TIME_SCALE`）。Wait と Retry に掛かり、時間切れには掛からない。

mod common;

use std::time::Duration;

use common::{FakeLambda, Harness, LambdaReply};
use serde_json::{Value, json};

fn elapsed(described: &Value) -> f64 {
    described["stopDate"].as_f64().unwrap() - described["startDate"].as_f64().unwrap()
}

/// `$$.State.RetryCount` を渡して Lambda を呼ぶだけの定義。
fn invoking(fields: Value) -> Value {
    let mut state = json!({
        "Type": "Task",
        "Resource": "arn:aws:states:::lambda:invoke",
        "Parameters": {"FunctionName": "worker", "Payload": {"retry.$": "$$.State.RetryCount"}},
        "OutputPath": "$.Payload",
        "End": true
    });
    state
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    json!({"StartAt": "A", "States": {"A": state}})
}

#[tokio::test]
async fn wait_の秒数に掛かる() {
    let harness = Harness::builder().wait_time_scale(0.001).start().await;
    let literal = json!({"Type": "Wait", "Seconds": 200, "End": true});
    let path = json!({"Type": "Wait", "SecondsPath": "$[0]", "End": true});
    let in_map = json!({
        "Type": "Map",
        "ItemProcessor": {
            "ProcessorConfig": {"Mode": "DISTRIBUTED", "ExecutionType": "STANDARD"},
            "StartAt": "Child",
            "States": {"Child": {"Type": "Wait", "Seconds": 200, "End": true}}
        },
        "End": true
    });
    for (name, state) in [("literal", literal), ("path", path), ("map", in_map)] {
        let definition = json!({"StartAt": "A", "States": {"A": state}});
        let described = harness.run(name, definition, json!([200])).await;
        assert_eq!(described["status"], "SUCCEEDED", "{name}: {described}");
        let elapsed = elapsed(&described);
        assert!((0.2..1.0).contains(&elapsed), "{name}: {elapsed}");
    }
}

#[tokio::test]
async fn retry_の間隔には_max_delay_seconds_の後に掛かり_retry_count_は増える() {
    let lambda = FakeLambda::start(|call, index| match index {
        0 | 1 => LambdaReply::raw(502, String::new()),
        _ => LambdaReply::raw(200, call.body.clone()),
    })
    .await;
    let harness = Harness::builder()
        .lambda(&lambda)
        .wait_time_scale(0.001)
        .start()
        .await;
    // 上限を倍率の後に掛けると、1 回の間隔が 0.1 秒でなく 100 秒になる。
    let definition = invoking(json!({"Retry": [{
        "ErrorEquals": ["Lambda.ServiceException"],
        "IntervalSeconds": 100_000,
        "MaxDelaySeconds": 100
    }]}));

    let described = harness.run("example", definition, json!({})).await;
    assert_eq!(described["status"], "SUCCEEDED", "{described}");
    let elapsed = elapsed(&described);
    assert!((0.2..1.0).contains(&elapsed), "{elapsed}");
    let bodies: Vec<_> = lambda.calls().into_iter().map(|call| call.body).collect();
    assert_eq!(
        bodies,
        [r#"{"retry":0}"#, r#"{"retry":1}"#, r#"{"retry":2}"#]
    );
}

#[tokio::test]
async fn 倍率を下げても_timeout_seconds_は縮まない() {
    let lambda =
        FakeLambda::start(|_, _| LambdaReply::ok(json!({})).delay(Duration::from_millis(300)))
            .await;
    let harness = Harness::builder()
        .lambda(&lambda)
        .wait_time_scale(0.001)
        .start()
        .await;
    let mut definition = invoking(json!({"TimeoutSeconds": 5}));
    definition["TimeoutSeconds"] = json!(5);

    let described = harness.run("example", definition, json!({})).await;
    assert_eq!(described["status"], "SUCCEEDED", "{described}");
}

/// panic した実行は RUNNING のまま残るので、時間切れで終わることまで見る。
#[tokio::test]
async fn 倍率が大きくても_panic_せず_timeout_seconds_は延びない() {
    let lambda = FakeLambda::start(|_, _| LambdaReply::raw(502, String::new())).await;
    let harness = Harness::builder()
        .lambda(&lambda)
        .wait_time_scale(f64::MAX)
        .start()
        .await;
    let wait = json!({
        "StartAt": "A",
        "States": {"A": {"Type": "Wait", "SecondsPath": "$.s", "End": true}}
    });
    let retry = invoking(json!({"Retry": [{
        "ErrorEquals": ["Lambda.ServiceException"], "IntervalSeconds": 100
    }]}));

    for (name, mut definition) in [("wait", wait), ("retry", retry)] {
        definition["TimeoutSeconds"] = json!(1);
        let described = harness.run(name, definition, json!({"s": i64::MAX})).await;
        assert_eq!(described["status"], "TIMED_OUT", "{name}: {described}");
    }
    assert_eq!(lambda.calls().len(), 1);
}
