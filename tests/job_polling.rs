//! 「開始 → 待つ → 確認」を繰り返す子を Map で並べる定義を、端から端まで流す。
//! Map・Choice・Wait・Retry・Catch・フィルタ・`CausePath` が、組み合わせても動くことを見る。1 つずつの細かい挙動は各ファイルのテストが持つ。

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{FakeLambda, Harness, LambdaReply};
use serde_json::{Value, json};

/// 定義の 1 秒を 50 ミリ秒にする。
const SCALE: f64 = 0.05;
/// 確認の前に待つ秒数（倍率を掛ける前）。
const CHECK_SECONDS: u64 = 2;
/// ぶつかったときに、開始の前に待つ秒数。`CHECK_SECONDS` と取り違えれば分かるように、長くする。
const CONFLICT_SECONDS: u64 = 6;

/// CDK の `LambdaInvoke` が作る形の Task。`Retry` は CDK が既定で付けるもの。
fn invoke(function: &str, result_path: &str, next: &str) -> Value {
    json!({
        "Next": next,
        "Retry": [{
            "ErrorEquals": [
                "Lambda.ClientExecutionTimeoutException",
                "Lambda.ServiceException",
                "Lambda.AWSLambdaException",
                "Lambda.SdkClientException"
            ],
            "IntervalSeconds": 2,
            "MaxAttempts": 6,
            "BackoffRate": 2
        }],
        "Catch": [{"ErrorEquals": ["States.ALL"], "ResultPath": "$.error", "Next": "Job errored"}],
        "Type": "Task",
        "ResultPath": result_path,
        "ResultSelector": {
            "status.$": "$.Payload.status",
            "seconds.$": "$.Payload.seconds",
            "reason.$": "$.Payload.reason"
        },
        "Resource": "arn:aws:states:::lambda:invoke",
        "Parameters": {
            "FunctionName": format!("arn:aws:lambda:us-east-1:123456789012:function:{function}"),
            "Payload": {"job.$": "$.job", "execution.$": "$.execution"}
        }
    })
}

/// 子の失敗は `status: failed` の出力にし、親が最後にまとめて失敗にする。
fn definition() -> Value {
    let child = json!({
        "Start job": invoke("start", "$.start", "Started?"),
        "Started?": {
            "Type": "Choice",
            "Choices": [
                {"Variable": "$.start.status", "StringEquals": "started", "Next": "Wait for check"}
            ],
            "Default": "Job succeeded"
        },
        "Wait for check": {"Type": "Wait", "SecondsPath": "$.start.seconds", "Next": "Check job"},
        "Check job": invoke("check", "$.check", "Checked?"),
        "Checked?": {
            "Type": "Choice",
            "Choices": [
                {"Variable": "$.check.status", "StringEquals": "running", "Next": "Wait for check"},
                {"Variable": "$.check.status", "StringEquals": "remaining", "Next": "Start job"},
                {"Variable": "$.check.status", "StringEquals": "conflict", "Next": "Wait for start"},
                {"Variable": "$.check.status", "StringEquals": "succeeded", "Next": "Job succeeded"}
            ],
            "Default": "Job failed"
        },
        "Wait for start": {"Type": "Wait", "SecondsPath": "$.check.seconds", "Next": "Start job"},
        "Job succeeded": {
            "Type": "Pass",
            "Parameters": {"name.$": "$.job.name", "status": "succeeded"},
            "End": true
        },
        "Job failed": {
            "Type": "Pass",
            "Parameters": {
                "name.$": "$.job.name",
                "status": "failed",
                "error": "JobFailed",
                "reason.$": "$.check.reason"
            },
            "End": true
        },
        "Job errored": {
            "Type": "Pass",
            "Parameters": {
                "name.$": "$.job.name",
                "status": "failed",
                "error.$": "$.error.Error",
                "reason.$": "$.error.Cause"
            },
            "End": true
        }
    });
    json!({
        "StartAt": "Run jobs",
        "States": {
            "Run jobs": {
                "Type": "Map",
                "ItemsPath": "$.jobs",
                "ItemSelector": {
                    "job.$": "$$.Map.Item.Value",
                    "execution.$": "$$.Execution.Name"
                },
                "MaxConcurrency": 5,
                "ItemProcessor": {
                    "ProcessorConfig": {"Mode": "DISTRIBUTED", "ExecutionType": "STANDARD"},
                    "StartAt": "Start job",
                    "States": child
                },
                "ResultPath": "$.results",
                "Next": "Collect failures"
            },
            "Collect failures": {
                "Type": "Pass",
                "Parameters": {
                    "results.$": "$.results",
                    "failed.$": "$.results[?(@.status=='failed')]"
                },
                "Next": "Any failure?"
            },
            "Any failure?": {
                "Type": "Choice",
                "Choices": [
                    {"Variable": "$.failed[0]", "IsPresent": true, "Next": "Jobs failed"}
                ],
                "Default": "Jobs succeeded"
            },
            "Jobs failed": {
                "Type": "Fail",
                "Error": "JobsFailed",
                "CausePath": "States.JsonToString($.failed)"
            },
            "Jobs succeeded": {"Type": "Succeed"}
        }
    })
}

/// 1 つのジョブへの Lambda の答え。呼ばれるたびに次へ進み、最後の答えは繰り返す。
#[derive(Clone)]
struct Job {
    name: &'static str,
    start: Vec<LambdaReply>,
    check: Vec<LambdaReply>,
}

impl Job {
    /// 開始はいつもでき、確認が `check` の順に答えるジョブ。
    fn new(name: &'static str, check: Vec<LambdaReply>) -> Self {
        Self {
            name,
            start: vec![started()],
            check,
        }
    }

    fn start(mut self, start: Vec<LambdaReply>) -> Self {
        self.start = start;
        self
    }

    /// どの答えも `delay` だけ遅らせる。
    fn delay(mut self, delay: Duration) -> Self {
        for reply in self.start.iter_mut().chain(&mut self.check) {
            reply.delay = delay;
        }
        self
    }
}

fn payload(status: &str, seconds: u64, reason: Option<&str>) -> LambdaReply {
    LambdaReply::ok(json!({"status": status, "seconds": seconds, "reason": reason}))
}

fn started() -> LambdaReply {
    payload("started", CHECK_SECONDS, None)
}

fn checked(status: &str) -> LambdaReply {
    payload(status, 0, None)
}

fn conflict() -> LambdaReply {
    payload("conflict", CONFLICT_SECONDS, None)
}

/// `Lambda.ServiceException`（`Retry` にある）になる答え。
fn unavailable() -> LambdaReply {
    LambdaReply::raw(502, String::new())
}

/// 関数のエラー（`Retry` に無い名前）。
fn function_error(error: &str) -> LambdaReply {
    LambdaReply::ok(function_error_body(error)).header("x-amz-function-error", "Unhandled")
}

fn function_error_body(error: &str) -> Value {
    json!({"errorType": error, "errorMessage": "message"})
}

fn succeeded(name: &str) -> Value {
    json!({"name": name, "status": "succeeded"})
}

fn failed(name: &str, error: &str, reason: &str) -> Value {
    json!({"name": name, "status": "failed", "error": error, "reason": reason})
}

/// Lambda が受け取った呼び出し。
#[derive(Clone)]
struct Call {
    function: String,
    payload: Value,
    at: Instant,
}

struct World {
    harness: Harness,
    input: Value,
    calls: Arc<Mutex<Vec<Call>>>,
}

impl World {
    async fn new(jobs: Vec<Job>) -> Self {
        let input = json!({
            "jobs": jobs.iter().map(|job| json!({"name": job.name})).collect::<Vec<_>>()
        });
        let jobs: BTreeMap<_, _> = jobs.into_iter().map(|job| (job.name, job)).collect();
        let calls = Arc::new(Mutex::new(Vec::<Call>::new()));
        let recorded = calls.clone();
        let lambda = FakeLambda::start(move |call, _| {
            let payload: Value = serde_json::from_str(&call.body).expect("本文が JSON");
            let mut calls = recorded.lock().unwrap();
            let nth = calls
                .iter()
                .filter(|c| c.function == call.function && c.payload["job"] == payload["job"])
                .count();
            let job = &jobs[payload["job"]["name"].as_str().expect("名前がある")];
            let replies = match call.function.as_str() {
                "start" => &job.start,
                "check" => &job.check,
                other => panic!("知らない関数: {other}"),
            };
            calls.push(Call {
                function: call.function.clone(),
                payload,
                at: Instant::now(),
            });
            replies[nth.min(replies.len() - 1)].clone()
        })
        .await;
        let harness = Harness::builder()
            .lambda(&lambda)
            .wait_time_scale(SCALE)
            .start()
            .await;
        Self {
            harness,
            input,
            calls,
        }
    }

    async fn start(&self) -> String {
        let machine = self.harness.create("jobs", definition()).await;
        self.harness
            .start_execution(&machine, self.input.clone())
            .await
    }

    async fn run(&self) -> Value {
        let execution = self.start().await;
        self.harness.wait(&execution).await
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    /// 呼ばれた関数を順に並べたもの。
    fn functions(&self) -> Vec<String> {
        self.calls().into_iter().map(|call| call.function).collect()
    }

    /// 隣り合う呼び出しの間隔が、定義の秒数（倍率を掛ける前）より短くない。
    fn assert_gaps(&self, seconds: &[u64]) {
        let calls = self.calls();
        assert_eq!(calls.len(), seconds.len() + 1);
        for (i, (pair, seconds)) in calls.windows(2).zip(seconds).enumerate() {
            let gap = pair[1].at.duration_since(pair[0].at);
            let least = Duration::from_secs_f64(*seconds as f64 * SCALE);
            assert!(gap >= least, "{i} 番目の間隔: {gap:?} < {least:?}");
        }
    }
}

/// 失敗が無く、子の結果が `expected`。
fn assert_succeeded(described: &Value, expected: Value) {
    assert_eq!(described["status"], "SUCCEEDED", "{described}");
    let output: Value = serde_json::from_str(described["output"].as_str().unwrap()).unwrap();
    assert_eq!(output, json!({"results": expected, "failed": []}));
}

/// 親が失敗し、`cause` が失敗した子の一覧の JSON 文字列。
fn assert_failed(described: &Value, expected: Value) {
    assert_eq!(described["status"], "FAILED", "{described}");
    assert_eq!(described["error"], "JobsFailed", "{described}");
    assert_eq!(described["cause"], expected.to_string(), "{described}");
}

// 筋書きごとのジョブと、失敗するものの結果。

fn finishing() -> Job {
    Job::new("finishing", vec![checked("succeeded")])
}

fn remaining() -> Job {
    let check = ["remaining", "remaining", "succeeded"].map(checked);
    Job::new("remaining", check.into())
}

fn conflicting() -> Job {
    Job::new("conflicting", vec![conflict(), checked("succeeded")])
}

fn flaky() -> Job {
    Job::new("flaky", vec![checked("succeeded")]).start(vec![unavailable(), started()])
}

fn failing() -> Job {
    Job::new("failing", vec![payload("failed", 0, Some(REASON))])
}

fn broken() -> Job {
    Job::new("broken", vec![checked("succeeded")]).start(vec![function_error("StartError")])
}

fn endless() -> Job {
    let running = checked("running");
    let check = vec![
        running.clone(),
        running.clone(),
        running,
        function_error("CheckError"),
    ];
    Job::new("endless", check)
}

/// 引用符・改行・日本語が、`cause` の JSON 文字列の中でも壊れないことも見る。
const REASON: &str = "\"a\" が無い\n2 行目";

fn failing_result() -> Value {
    failed("failing", "JobFailed", REASON)
}

fn broken_result() -> Value {
    let cause = function_error_body("StartError").to_string();
    failed("broken", "StartError", &cause)
}

fn endless_result() -> Value {
    let cause = function_error_body("CheckError").to_string();
    failed("endless", "CheckError", &cause)
}

#[tokio::test]
async fn すぐ終わる() {
    let world = World::new(vec![finishing()]).await;
    assert_succeeded(&world.run().await, json!([succeeded("finishing")]));
    assert_eq!(world.functions(), ["start", "check"]);
    world.assert_gaps(&[CHECK_SECONDS]);
}

#[tokio::test]
async fn 開始が始めるものは無いと答えれば_確認しない() {
    let job = Job::new("idle", vec![checked("succeeded")]).start(vec![checked("idle")]);
    let world = World::new(vec![job]).await;
    assert_succeeded(&world.run().await, json!([succeeded("idle")]));
    assert_eq!(world.functions(), ["start"]);
}

#[tokio::test]
async fn 残りがあれば開始に戻る() {
    let world = World::new(vec![remaining()]).await;
    assert_succeeded(&world.run().await, json!([succeeded("remaining")]));
    assert_eq!(
        world.functions(),
        ["start", "check", "start", "check", "start", "check"]
    );
}

#[tokio::test]
async fn ぶつかれば_答えの秒数だけ待ってから開始に戻る() {
    let world = World::new(vec![conflicting()]).await;
    assert_succeeded(&world.run().await, json!([succeeded("conflicting")]));
    assert_eq!(world.functions(), ["start", "check", "start", "check"]);
    world.assert_gaps(&[CHECK_SECONDS, CONFLICT_SECONDS, CHECK_SECONDS]);
}

#[tokio::test]
async fn 開始が一時的に失敗しても_再試行で成功する() {
    let world = World::new(vec![flaky()]).await;
    assert_succeeded(&world.run().await, json!([succeeded("flaky")]));
    assert_eq!(world.functions(), ["start", "start", "check"]);
}

#[tokio::test]
async fn 再試行の間隔は_backoff_rate_で伸びる() {
    let job = finishing().start(vec![unavailable(), unavailable(), unavailable(), started()]);
    let world = World::new(vec![job]).await;
    assert_succeeded(&world.run().await, json!([succeeded("finishing")]));
    assert_eq!(
        world.functions(),
        ["start", "start", "start", "start", "check"]
    );
    world.assert_gaps(&[2, 4, 8, CHECK_SECONDS]);
}

#[tokio::test]
async fn 確認が失敗と答えれば_理由がそのまま残る() {
    let world = World::new(vec![failing()]).await;
    assert_failed(&world.run().await, json!([failing_result()]));
    assert_eq!(world.functions(), ["start", "check"]);
}

#[tokio::test]
async fn 開始が失敗し続ければ_再試行せずにエラー名が残る() {
    let world = World::new(vec![broken()]).await;
    assert_failed(&world.run().await, json!([broken_result()]));
    assert_eq!(world.functions(), ["start"]);
}

#[tokio::test]
async fn 終わらない確認は_待って繰り返し_最後の失敗で終わる() {
    let world = World::new(vec![endless()]).await;
    assert_failed(&world.run().await, json!([endless_result()]));
    assert_eq!(
        world.functions(),
        ["start", "check", "check", "check", "check"]
    );
    world.assert_gaps(&[CHECK_SECONDS; 4]);
}

// 全体で確かめること。

/// 遅く終わる `endless` を先に置き、終わった順と入力の順を違わせる。
#[tokio::test]
async fn 失敗が混ざれば_cause_は失敗だけを入力の順に並べる() {
    let world = World::new(vec![
        endless(),
        finishing(),
        remaining(),
        failing(),
        conflicting(),
        flaky(),
        broken(),
    ])
    .await;
    assert_failed(
        &world.run().await,
        json!([endless_result(), failing_result(), broken_result()]),
    );
}

#[tokio::test]
async fn 失敗が無ければ_結果は全部が入力の順に並ぶ() {
    let world = World::new(vec![remaining(), conflicting(), flaky(), finishing()]).await;
    assert_succeeded(
        &world.run().await,
        json!([
            succeeded("remaining"),
            succeeded("conflicting"),
            succeeded("flaky"),
            succeeded("finishing")
        ]),
    );
}

#[tokio::test]
async fn どの呼び出しにも_要素と親の実行の名前が渡る() {
    let world = World::new(vec![finishing(), remaining()]).await;
    let execution = world.start().await;
    world.harness.wait(&execution).await;

    let name = execution.rsplit(':').next().unwrap();
    let calls = world.calls();
    assert_eq!(calls.len(), 2 + 6);
    for call in calls {
        let job = &call.payload["job"]["name"];
        assert!(job == "finishing" || job == "remaining", "{job}");
        assert_eq!(
            call.payload,
            json!({"job": {"name": job}, "execution": name})
        );
    }
}

/// 子は別の実行として動くが、API からは見えない。
#[tokio::test]
async fn 子の実行は_親のステートマシンの一覧に混ざらない() {
    let world = World::new(vec![finishing(), failing()]).await;
    let execution = world.start().await;
    let described = world.harness.wait(&execution).await;

    let listed = world
        .harness
        .ok(
            "ListExecutions",
            json!({"stateMachineArn": described["stateMachineArn"]}),
        )
        .await;
    let arns: Vec<_> = listed["executions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|listed| &listed["executionArn"])
        .collect();
    assert_eq!(arns, [&json!(execution)]);
}

#[tokio::test]
async fn 同時の呼び出しは_max_concurrency_を超えない() {
    const DELAY: Duration = Duration::from_millis(400);
    let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let jobs = names.map(|name| Job::new(name, vec![checked("succeeded")]).delay(DELAY));
    let world = World::new(jobs.into()).await;
    assert_succeeded(&world.run().await, json!(names.map(succeeded)));

    // 呼び出しは始まってから少なくとも `DELAY` は続くので、その間に始まったものは確かに重なっている。
    let calls = world.calls();
    assert_eq!(calls.len(), names.len() * 2);
    let most = calls
        .iter()
        .map(|from| {
            let overlaps = |call: &&Call| call.at >= from.at && call.at - from.at < DELAY;
            calls.iter().filter(overlaps).count()
        })
        .max();
    assert_eq!(most, Some(5));
}

#[tokio::test]
async fn start_execution_は_lambda_の終わりを待たずに返る() {
    let world = World::new(vec![finishing().delay(Duration::from_secs(1))]).await;
    let execution = world.start().await;
    // 待って返るなら、もう終わっている。
    let described = world.harness.describe(&execution).await;
    assert_eq!(described["status"], "RUNNING", "{described}");

    let described = world.harness.wait(&execution).await;
    assert_succeeded(&described, json!([succeeded("finishing")]));
}
