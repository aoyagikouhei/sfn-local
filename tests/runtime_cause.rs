//! `States.Runtime` の `cause` の前置き（ステートの名前と、その `…StateEntered` の番号）。
//! 値ごとの文言は各ステートのテスト（`choice`・`fail`・`filter`・`paths`・`wait`・`map*`）で確かめる。

mod common;

use common::{FakeLambda, Harness, LambdaReply, located};
use serde_json::{Value, json};

const INVOKE: &str = "arn:aws:states:::lambda:invoke";

/// `P` を通ってから `state`（名前は `A`）に入る。`A` の `TaskStateEntered` などの番号は 4。
fn second(state: Value) -> Value {
    json!({"StartAt": "P", "States": {
        "P": {"Type": "Pass", "Next": "A"},
        "A": state,
        "Done": {"Type": "Succeed"},
    }})
}

fn map_state(fields: Value, states: Value) -> Value {
    let mut state = json!({
        "Type": "Map", "ItemProcessor": {"StartAt": "B", "States": states}, "End": true
    });
    for (key, value) in fields.as_object().unwrap() {
        state[key] = value.clone();
    }
    state
}

/// 必ず `States.Runtime` で失敗する子。
fn broken() -> Value {
    json!({"B": {"Type": "Pass", "InputPath": "$.none", "End": true}})
}

const NO_RESULTS: &str = "Invalid path '$.none' : No results for path: $['none']";

/// 失敗した実行の `error` と `cause`。履歴の `ExecutionFailed` にも同じものがあることを確かめる。
async fn fail(harness: &Harness, name: &str, definition: Value, input: Value) -> (String, String) {
    let machine = harness.create(name, definition).await;
    let arn = harness.start_execution(&machine, input).await;
    let described = harness.wait(&arn).await;
    assert_eq!(described["status"], "FAILED", "{name}: {described}");
    let events = harness.history(&arn).await;
    let failed = &events.last().unwrap()["executionFailedEventDetails"];
    for key in ["error", "cause"] {
        assert_eq!(failed[key], described[key], "{name}");
    }
    // 前置きの番号のイベントは、その名前のステートの `…StateEntered`。
    let cause = described["cause"].as_str().unwrap().to_string();
    if let Some((_, rest)) = cause.split_once("executing the state '") {
        let (state, rest) = rest.split_once("' (entered at the event id #").unwrap();
        let id: usize = rest.split_once(')').unwrap().0.parse().unwrap();
        let entered = &events[id - 1];
        assert_eq!(entered["id"], id, "{name}");
        assert_eq!(entered["stateEnteredEventDetails"]["name"], state, "{name}");
    }
    (described["error"].as_str().unwrap().to_string(), cause)
}

/// 2026-12-22 実測（2 つ目のステートの番号は 4）。
#[tokio::test]
async fn 二つ目のステートの番号は_4() {
    let harness = Harness::start().await;
    for (name, state) in [
        (
            "input",
            json!({"Type": "Pass", "InputPath": "$.none", "End": true}),
        ),
        (
            "output",
            json!({"Type": "Pass", "OutputPath": "$.none", "End": true}),
        ),
    ] {
        let failure = fail(&harness, name, second(state), json!({"x": 1})).await;
        assert_eq!(
            failure,
            ("States.Runtime".into(), located("A", 4, NO_RESULTS))
        );
    }
}

/// 前置きが付くかは未実測。付かないと実測したのは Map の ItemsPath だけなので、ほかと同じく付ける。
#[tokio::test]
async fn 測っていない場所にも付ける() {
    let lambda = FakeLambda::start(|call, _| match call.function.as_str() {
        "boom" => LambdaReply::raw(200, r#"{"errorType":"Boom"}"#.into())
            .header("x-amz-function-error", "Unhandled"),
        _ => LambdaReply::ok(json!(1)),
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let task = |fields: Value| {
        let mut state = json!({"Type": "Task", "Resource": INVOKE,
            "Parameters": {"FunctionName": "f"}, "End": true});
        for (key, value) in fields.as_object().unwrap() {
            state[key] = value.clone();
        }
        state
    };
    let not_found = "The JSONPath '$.none' specified for the field 'r.$' could not be found";
    let not_object = "Unable to apply ResultPath '$.r'";
    let catch = json!([{"ErrorEquals": ["Boom"], "ResultPath": "$.r", "Next": "Done"}]);
    let passing = json!({"B": {"Type": "Pass", "End": true}});
    for (name, state, expected) in [
        (
            "result-selector",
            task(json!({"ResultSelector": {"r.$": "$.none"}})),
            not_found,
        ),
        (
            "result-path",
            task(json!({"ResultPath": "$.r"})),
            not_object,
        ),
        (
            "catch",
            task(json!({"Parameters": {"FunctionName": "boom"}, "Catch": catch})),
            not_object,
        ),
        (
            "function-name",
            task(json!({"Parameters": {"FunctionName": 1}})),
            "'FunctionName' in 'Parameters' must be a string",
        ),
        (
            "item-selector",
            map_state(json!({"ItemSelector": {"r.$": "$.none"}}), passing),
            not_found,
        ),
    ] {
        let (error, cause) = fail(&harness, name, second(state), json!([1])).await;
        assert_eq!(error, "States.Runtime", "{name}");
        assert!(
            cause.starts_with(&located("A", 4, expected)),
            "{name}: {cause}"
        );
    }
}

/// やり直しの途中で失敗しても、番号は `TaskScheduled` などではなくステートに入ったイベント。
#[tokio::test]
async fn retry_の後の失敗もステートに入った番号を指す() {
    let lambda = FakeLambda::start(|_, index| match index {
        0 => LambdaReply::raw(200, r#"{"errorType":"Boom"}"#.into())
            .header("x-amz-function-error", "Unhandled"),
        _ => LambdaReply::ok(json!(1)),
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let state = json!({
        "Type": "Task", "Resource": INVOKE, "Parameters": {"FunctionName": "f"},
        "Retry": [{"ErrorEquals": ["Boom"], "IntervalSeconds": 0}],
        "OutputPath": "$.none", "End": true
    });
    let (_, cause) = fail(&harness, "example", second(state), json!({})).await;
    assert_eq!(cause, located("A", 4, NO_RESULTS));
    assert_eq!(lambda.calls().len(), 2);
}

/// 子のエラーは外側の Map のものになるが、前置きは子のステートの 1 つだけ。
#[tokio::test]
async fn inline_の子の失敗は子のステートの名前と番号で_1_回だけ付く() {
    let harness = Harness::start().await;
    let one = json!({"MaxConcurrency": 1});

    // 2026-12-22 実測: 要素が 2 つなら、4 と 5 が MapIterationStarted で、1 つ目の子のステートが 6。
    let definition = json!({"StartAt": "M", "States": {"M": map_state(json!({}), broken())}});
    let input = json!([{"x": 1}, {"x": 2}]);
    let (_, cause) = fail(&harness, "measured", definition, input).await;
    assert_eq!(cause, located("B", 6, NO_RESULTS));

    // 入れ子では、内側の Map が 5 で、その中が 6 MapStateStarted、7 MapIterationStarted、8 PassStateEntered
    let mut outer = map_state(one.clone(), json!({}));
    outer["ItemProcessor"] = json!({"StartAt": "N", "States": {"N": map_state(one, broken())}});
    let definition = json!({"StartAt": "M", "States": {"M": outer}});
    let (_, cause) = fail(&harness, "nested", definition, json!([[{"x": 1}]])).await;
    assert_eq!(cause, located("B", 8, NO_RESULTS));
}

/// 入れ子の Map の ItemsPath の型違いは、外側の Map でも前置きが付かないまま（前置きが無いことは 1 段の Map で 2026-12-22 実測）。
#[tokio::test]
async fn 内側の_map_の_items_path_の型違いには外側でも付かない() {
    let harness = Harness::start().await;
    let passing = json!({"C": {"Type": "Pass", "End": true}});
    let mut inner = map_state(json!({"ItemsPath": "$.a"}), json!({}));
    inner["ItemProcessor"] = json!({"StartAt": "C", "States": passing});
    let definition =
        json!({"StartAt": "M", "States": {"M": map_state(json!({}), json!({"B": inner}))}});
    let failure = fail(&harness, "example", definition, json!([{"a": 1}])).await;
    let cause = r#"Reference path "$.a" must point to array."#;
    assert_eq!(failure, ("States.Runtime".into(), cause.into()));
}

/// `$$` のパスが無いときの `cause` には、コンテキストオブジェクトが丸ごと出る。キーの順は 2026-12-22 実測。
/// 本物には `Execution.RedriveCount` もあり、Pass の `State` に `RetryCount` は無い（sfn-local は逆）。
#[tokio::test]
async fn コンテキストオブジェクトのキーは本物と同じ順に出る() {
    let harness = Harness::start().await;
    let state = json!({"Type": "Pass", "Parameters": {"r.$": "$$.none"}, "End": true});
    let machine = harness.create("example", second(state)).await;
    let arn = harness.start_execution(&machine, json!({"x": 1})).await;
    let described = harness.wait(&arn).await;
    let cause = described["cause"].as_str().unwrap();
    let (_, context) = cause.split_once("in the input '").unwrap();
    let context: Value = serde_json::from_str(context.strip_suffix('\'').unwrap()).unwrap();
    let keys = |value: &Value| {
        value
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&context), ["Execution", "StateMachine", "State"]);
    assert_eq!(
        keys(&context["Execution"]),
        ["Id", "Input", "StartTime", "Name", "RoleArn"]
    );
    assert_eq!(keys(&context["StateMachine"]), ["Id", "Name"]);
    assert_eq!(
        keys(&context["State"]),
        ["Name", "EnteredTime", "RetryCount"]
    );
}

/// 利用者が書いた `States.Runtime` は、エンジンのエラーではない。
#[tokio::test]
async fn fail_と関数が名乗った_states_runtime_の_cause_は変えない() {
    let body = r#"{"errorType":"States.Runtime","errorMessage":"mine"}"#;
    let lambda = FakeLambda::start(move |_, _| {
        LambdaReply::raw(200, body.into()).header("x-amz-function-error", "Unhandled")
    })
    .await;
    let harness = Harness::builder().lambda(&lambda).start().await;
    let fixed = json!({"Type": "Fail", "Error": "States.Runtime", "Cause": "mine"});
    let path = json!({"Type": "Fail", "ErrorPath": "$.e", "Cause": "mine"});
    let task = json!({"Type": "Task", "Resource": INVOKE,
        "Parameters": {"FunctionName": "f"}, "End": true});
    let input = json!({"e": "States.Runtime"});
    for (name, state, expected) in [
        ("fixed", fixed, "mine"),
        ("path", path, "mine"),
        ("task", task, body),
    ] {
        let expected = ("States.Runtime".to_string(), expected.to_string());
        let direct = fail(&harness, name, second(state.clone()), input.clone()).await;
        assert_eq!(direct, expected, "{name}");

        // INLINE の Map の子でも同じ。
        let map = map_state(json!({}), json!({"B": state}));
        let definition = json!({"StartAt": "M", "States": {"M": map}});
        let name = format!("{name}-child");
        let child = fail(&harness, &name, definition, json!([input.clone()])).await;
        assert_eq!(child, expected, "{name}");
    }
}
