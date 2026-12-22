//! バイナリがシグナルを受けて終わること。コンテナでは sfn-local が PID 1 になり、
//! ハンドラの無いシグナルは無視されるので、`docker stop` が SIGKILL まで待たされる。

#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use common::{ACCOUNT_ID, FakeLambda, LambdaReply};
use serde_json::{Value, json};

/// 起動したバイナリ。テストが失敗しても残らないよう、捨てるときに殺す。
struct Binary {
    child: Child,
    address: String,
    /// 閉じるとバイナリの `println!` が失敗するので、終わるまで持っておく。
    _stdout: BufReader<ChildStdout>,
}

impl Binary {
    fn start(lambda_endpoint: Option<&str>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sfn-local"));
        command
            .env_clear()
            .env("SFN_LOCAL_BIND", "127.0.0.1:0")
            .stdout(Stdio::piped());
        if let Some(endpoint) = lambda_endpoint {
            command.env("SFN_LOCAL_LAMBDA_ENDPOINT", endpoint);
        }
        let mut child = command.spawn().expect("起動できる");
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).expect("起動の行が読める");
        let address = line
            .strip_prefix("sfn-local listening on ")
            .and_then(|rest| rest.split_whitespace().next())
            .unwrap_or_else(|| panic!("起動の行ではない: {line:?}"))
            .to_string();
        Self {
            child,
            address,
            _stdout: stdout,
        }
    }

    async fn call(&self, operation: &str, body: Value) -> Value {
        let response = reqwest::Client::new()
            .post(format!("http://{}", self.address))
            .header("x-amz-target", format!("AWSStepFunctions.{operation}"))
            .body(body.to_string())
            .send()
            .await
            .expect("応答が返る");
        assert_eq!(response.status().as_u16(), 200, "{operation}");
        response.json().await.expect("本文が JSON")
    }

    /// シグナルを送り、終わるまで待つ。
    async fn signal(&mut self, name: &str) -> ExitStatus {
        let sent = Command::new("sh")
            .args(["-c", &format!("kill -s {name} {}", self.child.id())])
            .status()
            .expect("kill を流せる");
        assert!(sent.success(), "シグナルを送れない: {name}");
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            if let Some(status) = self.child.try_wait().expect("状態を取れる") {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{name} を送って 5 秒待っても終わらない");
    }
}

impl Drop for Binary {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn sigterm_を受けると終了コード_0_で終わる() {
    let mut binary = Binary::start(None);

    assert_eq!(binary.signal("TERM").await.code(), Some(0));
}

#[tokio::test]
async fn sigint_を受けると終了コード_0_で終わる() {
    let mut binary = Binary::start(None);

    assert_eq!(binary.signal("INT").await.code(), Some(0));
}

#[tokio::test]
async fn 実行やリクエストが途中でも待たずに終わる() {
    let lambda =
        FakeLambda::start(|_, _| LambdaReply::ok(json!({})).delay(Duration::from_secs(60))).await;
    let mut binary = Binary::start(Some(&lambda.endpoint()));
    let definition = json!({
        "StartAt": "Invoke",
        "States": { "Invoke": {
            "Type": "Task",
            "Resource": "arn:aws:states:::lambda:invoke",
            "Parameters": { "FunctionName": "slow" },
            "End": true,
        } },
    });
    let created = binary
        .call(
            "CreateStateMachine",
            json!({
                "name": "slow",
                "definition": definition.to_string(),
                "roleArn": format!("arn:aws:iam::{ACCOUNT_ID}:role/example"),
            }),
        )
        .await;
    binary
        .call(
            "StartExecution",
            json!({ "stateMachineArn": created["stateMachineArn"] }),
        )
        .await;
    for _ in 0..500 {
        if !lambda.calls().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(lambda.calls().len(), 1, "Lambda を待っている");
    // ヘッダを送りきらないクライアント。接続が閉じるのを待つ止め方だと、ここで終われなくなる。
    let mut half = TcpStream::connect(&binary.address).expect("つながる");
    half.write_all(b"POST / HTTP/1.1\r\n").expect("送れる");

    assert_eq!(binary.signal("TERM").await.code(), Some(0));
}
