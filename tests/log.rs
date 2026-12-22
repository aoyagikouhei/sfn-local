//! 実行の経過のログ。バイナリを起動して標準エラーを見る。

#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::time::Duration;

use common::{ACCOUNT_ID, FakeLambda, LambdaReply, temp_dir};
use serde_json::{Value, json};
use sfn_local::Server;
use sfn_local::config::Config;

/// 入力・payload・出力に入れる目印。ログのどこにも出てはいけない。
const SECRET: &str = "s3cret";

/// 起動したバイナリ。テストが失敗しても残らないよう、捨てるときに殺す。
struct Binary {
    child: Child,
    url: String,
    stderr: Option<BufReader<ChildStderr>>,
}

impl Drop for Binary {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Binary {
    fn start(lambda: Option<&FakeLambda>, env: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sfn-local"));
        command
            .env_clear()
            .env("SFN_LOCAL_BIND", "127.0.0.1:0")
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(lambda) = lambda {
            command.env("SFN_LOCAL_LAMBDA_ENDPOINT", lambda.endpoint());
        }
        let mut child = command.spawn().expect("起動できる");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .expect("起動の行が読める");
        let address = line.split_whitespace().nth(3).expect("アドレスがある");
        Self {
            url: format!("http://{address}"),
            stderr: child.stderr.take().map(BufReader::new),
            child,
        }
    }

    async fn call(&self, operation: &str, body: Value) -> Value {
        let response = reqwest::Client::new()
            .post(&self.url)
            .header("x-amz-target", format!("AWSStepFunctions.{operation}"))
            .body(body.to_string())
            .send()
            .await
            .expect("応答が返る");
        assert_eq!(response.status().as_u16(), 200, "{operation}");
        response.json().await.expect("本文が JSON")
    }

    /// `machine:run` という実行を始めて、その ARN を返す。
    async fn begin(&self, definition: Value, input: Value) -> String {
        let role = format!("arn:aws:iam::{ACCOUNT_ID}:role/example");
        let machine =
            json!({"name": "machine", "definition": definition.to_string(), "roleArn": role});
        let created = self.call("CreateStateMachine", machine).await;
        let start = json!({
            "stateMachineArn": created["stateMachineArn"],
            "name": "run",
            "input": input.to_string(),
        });
        let started = self.call("StartExecution", start).await;
        started["executionArn"].as_str().unwrap().to_string()
    }

    /// 終わるまで待って DescribeExecution の本文を返す。
    async fn wait(&self, arn: &str) -> Value {
        for _ in 0..500 {
            let body = self
                .call("DescribeExecution", json!({"executionArn": arn}))
                .await;
            if body["status"] != "RUNNING" {
                return body;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("終わらない");
    }

    /// バイナリを止めて、標準エラーの全体を返す。終わりの行は状態が変わった直後に書かれるので、少し待ってから止める。
    async fn stderr(mut self) -> String {
        tokio::time::sleep(Duration::from_millis(200)).await;
        self.child.kill().unwrap();
        let mut text = String::new();
        let mut stderr = self.stderr.take().unwrap();
        stderr.read_to_string(&mut text).unwrap();
        text
    }
}

/// 時刻の形を確かめて落とし、呼び出しの時間を `ms=_` にした行。
fn lines(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .map(|line| {
            let (time, rest) = line.split_once(' ').unwrap();
            assert!(time.len() == 24 && time.ends_with('Z'), "{line}");
            match rest.split_once(" ms=") {
                Some((before, after)) => {
                    let end = after.find(' ').unwrap_or(after.len());
                    after[..end].parse::<u64>().expect("時間は整数");
                    format!("{before} ms=_{}", &after[end..])
                }
                None => rest.to_string(),
            }
        })
        .collect()
}

/// `machine:run` として 1 回動かした行。入力の目印が出ていないことも見る。
async fn run(lambda: Option<&FakeLambda>, definition: Value, input: Value) -> Vec<String> {
    let binary = Binary::start(lambda, &[("SFN_LOCAL_WAIT_TIME_SCALE", "0.01")]);
    let arn = binary.begin(definition, input).await;
    binary.wait(&arn).await;
    let stderr = binary.stderr().await;
    assert!(!stderr.contains(SECRET), "{stderr}");
    lines(&stderr)
}

fn task(fields: Value) -> Value {
    let mut state = json!({
        "Type": "Task",
        "Resource": "arn:aws:states:::lambda:invoke",
        "Parameters": {"FunctionName": "worker", "Payload.$": "$"},
        "End": true,
    });
    let map = state.as_object_mut().unwrap();
    map.extend(fields.as_object().unwrap().clone());
    state
}

fn one(state: Value) -> Value {
    json!({"StartAt": "A", "States": {"A": state}})
}

fn map(mode: Value, start: &str, state: Value) -> Value {
    json!({
        "Type": "Map",
        "MaxConcurrency": 1,
        "ItemProcessor": {"ProcessorConfig": mode, "StartAt": start, "States": {start: state}},
        "End": true,
    })
}

fn distributed() -> Value {
    json!({"Mode": "DISTRIBUTED", "ExecutionType": "STANDARD"})
}

#[tokio::test]
async fn 成功した実行の行() {
    let lambda = FakeLambda::echo().await;
    let definition = json!({"StartAt": "Call it", "States": {
        "Call it": {
            "Type": "Task",
            "Resource": "arn:aws:lambda:us-east-1:123456789012:function:worker",
            "Next": "End",
        },
        "End": {"Type": "Succeed"},
    }});
    assert_eq!(
        run(Some(&lambda), definition, json!({"a": SECRET})).await,
        [
            "ExecutionStarted execution=machine:run",
            r#"StateEntered execution=machine:run state="Call it" type=Task"#,
            r#"LambdaSucceeded execution=machine:run state="Call it" function="arn:aws:lambda:us-east-1:123456789012:function:worker" ms=_"#,
            r#"StateEntered execution=machine:run state="End" type=Succeed"#,
            "ExecutionSucceeded execution=machine:run",
        ]
    );
}

#[tokio::test]
async fn 再試行と_catch_の行() {
    let lambda = FakeLambda::start(|_, _| {
        LambdaReply::ok(json!({"errorType": "Boom", "errorMessage": "x\ny"}))
            .header("x-amz-function-error", "Unhandled")
    })
    .await;
    let definition = json!({"StartAt": "A", "States": {
        "A": task(json!({
            "Retry": [{"ErrorEquals": ["Boom"], "IntervalSeconds": 1, "MaxAttempts": 2, "BackoffRate": 2.0}],
            "Catch": [{"ErrorEquals": ["States.ALL"], "Next": "B"}],
        })),
        "B": {"Type": "Fail", "Error": "Gave up", "Cause": "line 1\nline 2"},
    }});
    let failed = r#"LambdaFailed execution=machine:run state="A" function="worker" ms=_ error="Boom" cause="{\"errorType\":\"Boom\",\"errorMessage\":\"x\\ny\"}""#;
    assert_eq!(
        run(Some(&lambda), definition, json!({"a": SECRET})).await,
        [
            "ExecutionStarted execution=machine:run",
            r#"StateEntered execution=machine:run state="A" type=Task"#,
            failed,
            r#"Retrying execution=machine:run state="A" retry=1 delay_seconds=0.01 error="Boom""#,
            failed,
            r#"Retrying execution=machine:run state="A" retry=2 delay_seconds=0.02 error="Boom""#,
            failed,
            r#"Caught execution=machine:run state="A" next="B" error="Boom""#,
            r#"StateEntered execution=machine:run state="B" type=Fail"#,
            r#"ExecutionFailed execution=machine:run error="Gave up" cause="line 1\nline 2""#,
        ]
    );
}

#[tokio::test]
async fn 時間切れの行() {
    let lambda =
        FakeLambda::start(|_, _| LambdaReply::ok(json!({})).delay(Duration::from_secs(60))).await;
    let mut definition = json!({"StartAt": "A", "States": {
        "A": task(json!({
            "TimeoutSeconds": 1,
            "Catch": [{"ErrorEquals": ["States.Timeout"], "Next": "B"}],
        })),
        "B": {"Type": "Wait", "Seconds": 100000, "End": true},
    }});
    definition["TimeoutSeconds"] = json!(2);
    assert_eq!(
        run(Some(&lambda), definition, json!({})).await,
        [
            "ExecutionStarted execution=machine:run",
            r#"StateEntered execution=machine:run state="A" type=Task"#,
            r#"LambdaFailed execution=machine:run state="A" function="worker" ms=_ error="States.Timeout""#,
            r#"Caught execution=machine:run state="A" next="B" error="States.Timeout""#,
            r#"StateEntered execution=machine:run state="B" type=Wait"#,
            "ExecutionTimedOut execution=machine:run",
        ]
    );
}

/// 外側が DISTRIBUTED、内側が INLINE。内側の子の失敗は、内側の Map、外側の子、外側の Map の順に伝わる。
#[tokio::test]
async fn map_の子の行には要素の番号が付く() {
    let lambda = FakeLambda::start(|_, index| match index {
        0 => LambdaReply::ok(json!(SECRET)),
        _ => LambdaReply::raw(500, r#"{"errorType":"Boom"}"#.into()),
    })
    .await;
    let inner = map(json!({"Mode": "INLINE"}), "Work", task(json!({})));
    let definition = one(map(distributed(), "Inner", inner));
    assert_eq!(
        run(Some(&lambda), definition, json!([[SECRET, SECRET]])).await,
        [
            "ExecutionStarted execution=machine:run",
            r#"StateEntered execution=machine:run state="A" type=Map"#,
            r#"StateEntered execution=machine:run child="A[0]" state="Inner" type=Map"#,
            r#"StateEntered execution=machine:run child="A[0]/Inner[0]" state="Work" type=Task"#,
            r#"LambdaSucceeded execution=machine:run child="A[0]/Inner[0]" state="Work" function="worker" ms=_"#,
            r#"StateEntered execution=machine:run child="A[0]/Inner[1]" state="Work" type=Task"#,
            r#"LambdaFailed execution=machine:run child="A[0]/Inner[1]" state="Work" function="worker" ms=_ error="Boom" cause="{\"errorType\":\"Boom\"}""#,
            r#"MapChildFailed execution=machine:run child="A[0]/Inner[1]" error="Boom" cause="{\"errorType\":\"Boom\"}""#,
            r#"MapChildFailed execution=machine:run child="A[0]" error="Boom" cause="{\"errorType\":\"Boom\"}""#,
            r#"ExecutionFailed execution=machine:run error="States.ExceedToleratedFailureThreshold" cause="The specified tolerated failure threshold was exceeded""#,
        ]
    );
}

/// 入力の値を引用する `cause` の全部。目印の前に、文言と同じ言い回しや引用符も入れる。
#[tokio::test]
async fn cause_が引用する入力は伏せる() {
    let tricky = format!("' == could not be found in the input 'x' to input {{}} {SECRET}");
    let input = json!({"v": tricky, "n": {"v": tricky}});
    let pass = |path: &str| json!({"Type": "Pass", "Parameters": {"r.$": path}, "End": true});
    let not_found = "The JSONPath '$.x' specified for the field 'r.$' could not be found in the input '(omitted)'";
    let cases = [
        (pass("$.x"), not_found.to_string()),
        (
            pass("$$.x"),
            "The JSONPath '$$.x' specified for the field 'r.$' could not be found in the input '(omitted)'".into(),
        ),
        (
            pass("States.JsonToString($.x)"),
            "The function 'States.JsonToString($.x)' had the following error: The JsonPath argument for the field '$.x' could not be found in the input '(omitted)'".into(),
        ),
        (
            json!({"Type": "Fail", "CausePath": "$.x"}),
            "The JSONPath '$.x' specified for the field 'CausePath' could not be found in the input '(omitted)'".into(),
        ),
        (
            json!({"Type": "Fail", "ErrorPath": "$.n"}),
            "The value referenced by ErrorPath must be a string, but the value was: (omitted)".into(),
        ),
        (
            json!({"Type": "Wait", "SecondsPath": "$.v", "End": true}),
            "The SecondsPath parameter cannot be parsed as a long value: $.v == (omitted)".into(),
        ),
    ];
    for (state, cause) in cases {
        let lines = run(None, one(state), input.clone()).await;
        let cause = format!(
            "An error occurred while executing the state 'A' (entered at the event id #2). {cause}"
        );
        assert_eq!(
            lines.last().unwrap(),
            &format!(
                "ExecutionFailed execution=machine:run error=\"States.Runtime\" cause={}",
                json!(cause)
            )
        );
    }

    // 負の秒数（値は数なので、目印の代わりに数で見る）。
    let wait = json!({"Type": "Wait", "SecondsPath": "$.s", "End": true});
    let lines = run(None, one(wait), json!({"s": -8642})).await;
    let last = lines.last().unwrap();
    assert!(
        last.ends_with(r#"negative value: $.s == (omitted)""#),
        "{last}"
    );

    let mut items = map(json!({"Mode": "INLINE"}), "B", json!({"Type": "Succeed"}));
    items["ItemsPath"] = json!("$.x");
    assert_eq!(
        run(None, one(items), input.clone()).await.last().unwrap(),
        r#"ExecutionFailed execution=machine:run error="States.ReferencePathConflict" cause="Unable to apply step \"x\" to input (omitted)""#
    );

    // 子の States.Runtime は、INLINE なら親の失敗にもなり、DISTRIBUTED なら子の行にだけ出る。
    let items = json!([input]);
    let child = "An error occurred while executing the state 'B'";
    let inline = map(json!({"Mode": "INLINE"}), "B", pass("$.x"));
    let lines = run(None, one(inline), items.clone()).await;
    let cause = json!(format!("{child} (entered at the event id #5). {not_found}"));
    assert_eq!(
        lines[lines.len() - 2..],
        [
            format!(
                r#"MapChildFailed execution=machine:run child="A[0]" error="States.Runtime" cause={cause}"#
            ),
            format!(
                r#"ExecutionFailed execution=machine:run error="States.Runtime" cause={cause}"#
            ),
        ]
    );
    let lines = run(None, one(map(distributed(), "B", pass("$.x"))), items).await;
    let cause = json!(format!("{child}. {not_found}"));
    assert_eq!(
        lines[lines.len() - 2],
        format!(
            r#"MapChildFailed execution=machine:run child="A[0]" error="States.Runtime" cause={cause}"#
        )
    );
}

#[tokio::test]
async fn 止めた実行の終わりの行は_1_回だけ() {
    let binary = Binary::start(None, &[]);
    let wait = json!({"Type": "Wait", "Seconds": 600, "End": true});
    let arn = binary.begin(one(wait), json!({})).await;
    // ステートに入るまで待つ。
    for _ in 0..500 {
        let body = json!({"executionArn": arn});
        let history = binary.call("GetExecutionHistory", body).await;
        if history["events"].as_array().unwrap().len() > 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for error in ["Stop", "Again"] {
        let body = json!({"executionArn": arn, "error": error, "cause": "by hand"});
        binary.call("StopExecution", body).await;
    }
    assert_eq!(
        lines(&binary.stderr().await),
        [
            "ExecutionStarted execution=machine:run",
            r#"StateEntered execution=machine:run state="A" type=Wait"#,
            r#"ExecutionAborted execution=machine:run error="Stop" cause="by hand""#,
        ]
    );
}

#[tokio::test]
async fn off_なら何も出さない() {
    let binary = Binary::start(None, &[("SFN_LOCAL_LOG", "off")]);
    let arn = binary
        .begin(one(json!({"Type": "Fail", "Error": "E"})), json!({}))
        .await;
    binary.wait(&arn).await;
    assert_eq!(binary.stderr().await, "");
}

#[tokio::test]
async fn 標準エラーの読み手がいなくなっても実行は終わる() {
    let mut binary = Binary::start(None, &[]);
    drop(binary.stderr.take());
    let arn = binary
        .begin(one(json!({"Type": "Succeed"})), json!({}))
        .await;
    assert_eq!(binary.wait(&arn).await["status"], "SUCCEEDED");
}

/// 子のプロセスとして動かす側。`SFN_LOCAL_TEST_LOG` があれば `log` を true にする。
#[tokio::test]
#[ignore = "下のテストが別のプロセスで動かす"]
async fn 組み込んで_1_回動かす() {
    let mut config = Config::default();
    config.bind_address = "127.0.0.1:0".into();
    config.log = std::env::var_os("SFN_LOCAL_TEST_LOG").is_some();
    let dir = temp_dir("embedded-log");
    // DISTRIBUTED の子の失敗は、前は組み込んだときも必ず出ていた。
    let fail = json!({"Type": "Fail", "Error": "Boom"});
    let definition = one(map(distributed(), "B", fail));
    std::fs::write(dir.join("machine.asl.json"), definition.to_string()).unwrap();
    config.state_machines_dir = Some(dir);
    let server = Server::start(config).await.unwrap();

    let post = |operation: &str, body: Value| {
        reqwest::Client::new()
            .post(server.url())
            .header("x-amz-target", format!("AWSStepFunctions.{operation}"))
            .body(body.to_string())
            .send()
    };
    let start =
        json!({"stateMachineArn": server.state_machine_arns()[0], "name": "run", "input": "[1]"});
    let started: Value = post("StartExecution", start)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    for _ in 0..500 {
        let body = json!({"executionArn": started["executionArn"]});
        let described: Value = post("DescribeExecution", body)
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if described["status"] == "FAILED" {
            tokio::time::sleep(Duration::from_millis(100)).await;
            server.stop().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("終わらない");
}

#[test]
fn 組み込んだときは_log_を立てたときだけ出る() {
    let embedded = |log: bool| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args([
            "--ignored",
            "--exact",
            "組み込んで_1_回動かす",
            "--nocapture",
        ]);
        if log {
            command.env("SFN_LOCAL_TEST_LOG", "1");
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(embedded(false), "");
    let logged = lines(&embedded(true));
    assert!(
        logged
            .contains(&r#"MapChildFailed execution=machine:run child="A[0]" error="Boom""#.into()),
        "{logged:?}"
    );
}
