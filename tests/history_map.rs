//! GetExecutionHistory のイベントのうち Map のもの。並びは、断りが無ければ 2026-12-22 に本物で測ったもの。

mod common;

use std::time::Duration;

use common::{FakeLambda, Harness, LambdaReply, chain};
use serde_json::{Value, json};

/// `M` が Map で、Catch は `Done` へ移る。
fn map(fields: Value, processor: Value) -> Value {
    let mut state = json!({"Type": "Map", "ItemProcessor": processor, "End": true});
    for (key, value) in fields.as_object().unwrap() {
        state[key] = value.clone();
    }
    json!({"StartAt": "M", "States": {"M": state, "Done": {"Type": "Pass", "End": true}}})
}

fn inline(states: Value) -> Value {
    json!({"StartAt": "A", "States": states})
}

fn distributed(states: Value) -> Value {
    json!({"ProcessorConfig": {"Mode": "DISTRIBUTED", "ExecutionType": "STANDARD"},
        "StartAt": "A", "States": states})
}

fn passing() -> Value {
    json!({"A": {"Type": "Pass", "End": true}})
}

/// 要素が `"bad"` のときだけ Fail で終わる。
fn picky() -> Value {
    json!({
        "A": {"Type": "Choice", "Choices": [{"Variable": "$", "StringEquals": "bad", "Next": "F"}],
            "Default": "P"},
        "P": {"Type": "Pass", "End": true},
        "F": {"Type": "Fail", "Error": "E", "Cause": "c"},
    })
}

fn catch_all() -> Value {
    json!([{"ErrorEquals": ["States.ALL"], "Next": "Done"}])
}

async fn run(harness: &Harness, name: &str, definition: Value, input: Value) -> Vec<Value> {
    let machine = harness.create(name, definition).await;
    let arn = harness.start_execution(&machine, input).await;
    harness.wait(&arn).await;
    harness.history(&arn).await
}

#[tokio::test]
async fn inline_を_1_つずつ動かすと_次の開始は前の子の最後のステートを指す() {
    let harness = Harness::start().await;
    let definition = map(json!({"MaxConcurrency": 1}), inline(passing()));
    let events = run(&harness, "one", definition, json!([1, 2])).await;

    assert_eq!(
        chain(&events),
        [
            "1←0 ExecutionStarted",
            "2←0 MapStateEntered",
            "3←2 MapStateStarted",
            "4←3 MapIterationStarted",
            "5←4 PassStateEntered",
            "6←5 PassStateExited",
            "7←6 MapIterationSucceeded",
            "8←6 MapIterationStarted",
            "9←8 PassStateEntered",
            "10←9 PassStateExited",
            "11←10 MapIterationSucceeded",
            "12←11 MapStateSucceeded",
            "13←11 MapStateExited",
            "14←13 ExecutionSucceeded",
        ]
    );
    assert_eq!(
        events[2]["mapStateStartedEventDetails"],
        json!({"length": 2})
    );
    for (at, key, index) in [
        (3, "mapIterationStartedEventDetails", 0),
        (6, "mapIterationSucceededEventDetails", 0),
        (7, "mapIterationStartedEventDetails", 1),
        (10, "mapIterationSucceededEventDetails", 1),
    ] {
        assert_eq!(events[at][key], json!({"name": "M", "index": index}));
    }
    assert_eq!(events[4]["stateEnteredEventDetails"]["name"], "A");
    // MapStateSucceeded に詳細は無い。
    assert_eq!(events[11].as_object().unwrap().len(), 5);
}

#[tokio::test]
async fn inline_を並べて動かすと_開始が先に並び_子ごとに直前のイベントを指す() {
    let harness = Harness::start().await;
    let definition = map(json!({}), inline(passing()));
    let events = run(&harness, "all", definition, json!([1, 2, 3])).await;

    assert_eq!(
        chain(&events)[2..],
        [
            "3←2 MapStateStarted",
            "4←3 MapIterationStarted",
            "5←3 MapIterationStarted",
            "6←3 MapIterationStarted",
            "7←4 PassStateEntered",
            "8←7 PassStateExited",
            "9←8 MapIterationSucceeded",
            "10←5 PassStateEntered",
            "11←10 PassStateExited",
            "12←11 MapIterationSucceeded",
            "13←6 PassStateEntered",
            "14←13 PassStateExited",
            "15←14 MapIterationSucceeded",
            "16←15 MapStateSucceeded",
            "17←15 MapStateExited",
            "18←17 ExecutionSucceeded",
        ]
    );
}

/// 終わる順が要素の順と違うときの `MapStateSucceeded` の `previousEventId` は未実測で、最後に終わった子を指す。
#[tokio::test]
async fn 子の中で待つと子どうしのイベントは混ざるが_つながりは子ごとに保つ() {
    let harness = Harness::builder().wait_time_scale(0.2).start().await;
    let states = json!({
        "A": {"Type": "Wait", "SecondsPath": "$", "Next": "B"},
        "B": {"Type": "Pass", "End": true},
    });
    let events = run(
        &harness,
        "mixed",
        map(json!({}), inline(states)),
        json!([2, 1]),
    )
    .await;

    assert_eq!(
        chain(&events)[3..],
        [
            "4←3 MapIterationStarted",
            "5←3 MapIterationStarted",
            "6←4 WaitStateEntered",
            "7←5 WaitStateEntered",
            "8←7 WaitStateExited",
            "9←8 PassStateEntered",
            "10←9 PassStateExited",
            "11←10 MapIterationSucceeded",
            "12←6 WaitStateExited",
            "13←12 PassStateEntered",
            "14←13 PassStateExited",
            "15←14 MapIterationSucceeded",
            "16←15 MapStateSucceeded",
            "17←15 MapStateExited",
            "18←17 ExecutionSucceeded",
        ]
    );
    assert_eq!(events[10]["mapIterationSucceededEventDetails"]["index"], 1);
}

#[tokio::test]
async fn inline_の空の配列() {
    let harness = Harness::start().await;
    let events = run(
        &harness,
        "empty",
        map(json!({}), inline(passing())),
        json!([]),
    )
    .await;
    assert_eq!(
        chain(&events)[2..],
        [
            "3←2 MapStateStarted",
            "4←3 MapStateSucceeded",
            "5←3 MapStateExited",
            "6←5 ExecutionSucceeded",
        ]
    );
    assert_eq!(
        events[2]["mapStateStartedEventDetails"],
        json!({"length": 0})
    );
}

#[tokio::test]
async fn inline_の子の失敗() {
    let harness = Harness::start().await;
    let fields = json!({"MaxConcurrency": 1});
    let events = run(
        &harness,
        "failed",
        map(fields.clone(), inline(picky())),
        json!(["ok", "bad"]),
    )
    .await;
    // 本物の記録（13←12 から 16←15）とは前の子のステートの数が違うが、つながり方は同じ。
    assert_eq!(
        chain(&events)[9..],
        [
            "10←8 MapIterationStarted",
            "11←10 ChoiceStateEntered",
            "12←11 ChoiceStateExited",
            "13←12 FailStateEntered",
            "14←13 MapIterationFailed",
            "15←13 MapStateFailed",
            "16←15 ExecutionFailed",
        ]
    );
    assert_eq!(
        events[13]["mapIterationFailedEventDetails"],
        json!({"name": "M", "index": 1})
    );
    // MapStateFailed に詳細は無い。
    assert_eq!(events[14].as_object().unwrap().len(), 5);

    let mut caught = fields;
    caught["Catch"] = catch_all();
    let events = run(
        &harness,
        "caught",
        map(caught, inline(picky())),
        json!(["bad"]),
    )
    .await;
    assert_eq!(
        chain(&events)[6..],
        [
            "7←6 FailStateEntered",
            "8←7 MapIterationFailed",
            "9←7 MapStateFailed",
            "10←9 MapStateExited",
            "11←10 PassStateEntered",
            "12←11 PassStateExited",
            "13←12 ExecutionSucceeded",
        ]
    );
}

#[tokio::test]
async fn items_path_が解決しなければ_map_state_started_も_map_state_failed_も無い() {
    let harness = Harness::start().await;
    for (name, processor) in [
        ("inline", inline(passing())),
        ("distributed", distributed(passing())),
    ] {
        for (case, input) in [("missing", json!({})), ("text", json!({"items": "x"}))] {
            let fields = json!({"ItemsPath": "$.items", "Catch": catch_all()});
            let definition = map(fields, processor.clone());
            let events = run(&harness, &format!("{name}-{case}"), definition, input).await;
            assert_eq!(
                chain(&events)[1..],
                ["2←0 MapStateEntered", "3←2 ExecutionFailed"],
                "{name} {case}"
            );
        }
    }
}

#[tokio::test]
async fn distributed_の成功は_map_run_が出て_子のイベントは出ない() {
    let harness = Harness::start().await;
    // 子の中の INLINE の Map のイベントも、親には出ない。
    let nested = json!({"A": {"Type": "Map", "ItemProcessor":
        {"StartAt": "B", "States": {"B": {"Type": "Pass", "End": true}}}, "End": true}});
    for (name, states, input) in [
        ("two", passing(), json!([1, 2])),
        ("empty", passing(), json!([])),
        ("nested", nested, json!([[1], [2, 3]])),
    ] {
        let events = run(
            &harness,
            name,
            map(json!({}), distributed(states)),
            input.clone(),
        )
        .await;
        assert_eq!(
            chain(&events),
            [
                "1←0 ExecutionStarted",
                "2←0 MapStateEntered",
                "3←2 MapStateStarted",
                "4←3 MapRunStarted",
                "5←4 MapRunSucceeded",
                "6←5 MapStateSucceeded",
                "7←4 MapStateExited",
                "8←7 ExecutionSucceeded",
            ],
            "{name}"
        );
        assert_eq!(
            events[2]["mapStateStartedEventDetails"],
            json!({"length": input.as_array().unwrap().len()})
        );
        let arn = events[3]["mapRunStartedEventDetails"]["mapRunArn"]
            .as_str()
            .unwrap();
        let prefix = format!("arn:aws:states:us-east-1:123456789012:mapRun:{name}/");
        let (label, run) = arn.strip_prefix(&prefix).unwrap().split_once(':').unwrap();
        assert_eq!((label.len(), run.len()), (36, 36), "{arn}");
    }
}

#[tokio::test]
async fn distributed_の失敗() {
    let harness = Harness::start().await;
    let failed = run(
        &harness,
        "failed",
        map(json!({}), distributed(picky())),
        json!(["bad"]),
    )
    .await;
    assert_eq!(
        chain(&failed)[3..],
        [
            "4←3 MapRunStarted",
            "5←4 MapRunFailed",
            "6←5 MapStateFailed",
            "7←6 ExecutionFailed",
        ]
    );
    // 中身が実行の失敗と同じことは、本物では記録していない。
    assert_eq!(
        failed[4]["mapRunFailedEventDetails"],
        failed[6]["executionFailedEventDetails"]
    );
    assert_eq!(
        failed[4]["mapRunFailedEventDetails"]["error"],
        "States.ExceedToleratedFailureThreshold"
    );

    let caught = run(
        &harness,
        "caught",
        map(json!({"Catch": catch_all()}), distributed(picky())),
        json!(["bad"]),
    )
    .await;
    assert_eq!(
        chain(&caught)[5..],
        [
            "6←5 MapStateFailed",
            "7←6 MapStateExited",
            "8←7 PassStateEntered",
            "9←8 PassStateExited",
            "10←9 ExecutionSucceeded",
        ]
    );
}

#[tokio::test]
async fn 子が動いている間に止めると_execution_aborted_だけが付く() {
    let lambda =
        FakeLambda::start(|_, _| LambdaReply::ok(json!(1)).delay(Duration::from_secs(30))).await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let states = json!({"A": {"Type": "Task",
        "Resource": "arn:aws:lambda:us-east-1:123456789012:function:slow", "End": true}});
    for (name, processor, last) in [
        ("inline", inline(states.clone()), "LambdaFunctionStarted"),
        ("distributed", distributed(states), "MapRunStarted"),
    ] {
        let before = lambda.calls().len();
        let machine = harness.create(name, map(json!({}), processor)).await;
        let arn = harness.start_execution(&machine, json!([1])).await;
        for _ in 0..250 {
            if lambda.calls().len() > before {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        harness
            .ok("StopExecution", json!({"executionArn": arn}))
            .await;

        let events = harness.history(&arn).await;
        let [.., previous, aborted] = events.as_slice() else {
            panic!("{events:?}");
        };
        assert_eq!(previous["type"], last, "{name}");
        assert_eq!(aborted["type"], "ExecutionAborted", "{name}");
        assert_eq!(aborted["previousEventId"], 0, "{name}");
    }
}

/// 待ちの無い子が続いても、子の合間に譲る。譲らないと、全部の子が終わるまで時間切れも StopExecution も効かない。
#[tokio::test]
async fn 待ちの無い子が続いても_timeout_seconds_が効く() {
    let harness = Harness::start().await;
    for fields in [json!({}), json!({"MaxConcurrency": 1})] {
        let mut definition = map(fields.clone(), inline(passing()));
        definition["TimeoutSeconds"] = json!(1);
        let name = format!("many-{}", fields.as_object().unwrap().len());
        let machine = harness.create(&name, definition).await;
        let arn = harness
            .start_execution(&machine, json!(vec![1; 50_000]))
            .await;
        assert_eq!(harness.wait(&arn).await["status"], "TIMED_OUT", "{fields}");
    }
}
