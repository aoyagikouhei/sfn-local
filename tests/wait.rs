//! Wait ステート（`Seconds`・`SecondsPath`）。期待値は 2026-12-22 の実測。

mod common;

use std::time::Duration;

use common::Harness;
use serde_json::{Value, json};

fn wait_state(fields: Value) -> Value {
    let mut state = json!({"Type": "Wait", "End": true});
    state
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    json!({"StartAt": "A", "States": {"A": state}})
}

fn elapsed(described: &Value) -> f64 {
    described["stopDate"].as_f64().unwrap() - described["startDate"].as_f64().unwrap()
}

#[tokio::test]
async fn 指定した秒数だけ待ち_入力をそのまま次へ渡す() {
    let harness = Harness::start().await;
    let cases = [
        ("literal", json!({"Seconds": 1}), json!({"k": "v"}), 1.0),
        ("path", json!({"SecondsPath": "$.s"}), json!({"s": 1}), 1.0),
        (
            "string",
            json!({"SecondsPath": "$.s"}),
            json!({"s": "1"}),
            1.0,
        ),
        ("zero", json!({"SecondsPath": "$.s"}), json!({"s": 0}), 0.0),
        ("literal-zero", json!({"Seconds": 0}), json!({}), 0.0),
    ];
    // 先に全部始めてから結果を見る（待ち時間を重ねる）。
    let mut started = Vec::new();
    for (name, fields, input, seconds) in cases {
        let mut definition = wait_state(fields);
        definition["States"]["A"]["Next"] = json!("Done");
        definition["States"]["A"]
            .as_object_mut()
            .unwrap()
            .remove("End");
        definition["States"]["Done"] = json!({"Type": "Succeed"});

        let arn = harness.create(name, definition).await;
        let execution = harness.start_execution(&arn, input.clone()).await;
        started.push((name, execution, input, seconds));
    }
    for (name, execution, input, seconds) in started {
        let described = harness.wait(&execution).await;
        assert_eq!(described["status"], "SUCCEEDED", "{name}: {described}");
        assert_eq!(described["output"], input.to_string(), "{name}");
        let elapsed = elapsed(&described);
        assert!(
            (seconds..seconds + 0.9).contains(&elapsed),
            "{name}: {elapsed}"
        );
    }
}

#[tokio::test]
async fn input_path_の後の値から秒数を読み_output_path_を掛ける() {
    let harness = Harness::start().await;
    let definition = wait_state(json!({
        "InputPath": "$.config", "SecondsPath": "$.s", "OutputPath": "$.rest"
    }));

    let described = harness
        .run(
            "example",
            definition,
            json!({"config": {"s": 0, "rest": {"x": 1}}}),
        )
        .await;
    assert_eq!(described["status"], "SUCCEEDED", "{described}");
    assert_eq!(described["output"], r#"{"x":1}"#);
}

#[tokio::test]
async fn 待っている間に_timeout_seconds_が来たら_timed_out() {
    let harness = Harness::start().await;
    let mut definition = wait_state(json!({"Seconds": 30}));
    definition["TimeoutSeconds"] = json!(1);

    let described = harness.run("example", definition, json!({})).await;
    assert_eq!(described["status"], "TIMED_OUT");
    assert!((elapsed(&described) - 1.0).abs() < 0.001);
}

#[tokio::test]
async fn 秒数として読めなければ_states_runtime_で失敗する() {
    let harness = Harness::start().await;
    let arn = harness
        .create("example", wait_state(json!({"SecondsPath": "$.s"})))
        .await;
    for (input, cause) in [
        (
            json!({"s": -1}),
            "The SecondsPath parameter references a negative value: $.s == -1",
        ),
        (
            json!({"x": 1}),
            "The SecondsPath parameter does not reference an input value: $.s",
        ),
    ] {
        let execution = harness.start_execution(&arn, input).await;
        let described = harness.wait(&execution).await;
        assert_eq!(described["status"], "FAILED");
        assert_eq!(described["error"], "States.Runtime");
        assert_eq!(described["cause"], cause);
    }
}

#[tokio::test]
async fn seconds_path_は直書きの上限を超えても待ち始める() {
    let harness = Harness::start().await;
    let arn = harness
        .create("example", wait_state(json!({"SecondsPath": "$.s"})))
        .await;
    for seconds in [100_000_000, i64::MAX] {
        let execution = harness.start_execution(&arn, json!({"s": seconds})).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            harness.describe(&execution).await["status"],
            "RUNNING",
            "{seconds}"
        );
    }
}
