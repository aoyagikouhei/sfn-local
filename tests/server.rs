//! テストのプロセスの中でサーバを立てる入口（`sfn_local::Server`）。

mod common;

use std::time::Duration;

use common::{FakeLambda, Harness, LambdaReply, state_machine_arn, temp_dir};
use serde_json::{Value, json};
use sfn_local::Server;
use sfn_local::config::Config;

const LIMIT: Duration = Duration::from_secs(5);

fn pass() -> Value {
    json!({ "StartAt": "P", "States": { "P": { "Type": "Pass", "End": true } } })
}

fn loopback() -> Config {
    let mut config = Config::default();
    config.bind_address = "127.0.0.1:0".into();
    config
}

/// 失敗し続ける Lambda を 1 秒おきに呼び直す実行を始め、1 回目の呼び出しが届くまで待つ。
async fn start_retrying(lambda: &FakeLambda) -> Harness {
    let harness = Harness::builder().lambda(lambda).start().await;
    let arn = harness
        .create(
            "retrying",
            json!({
                "StartAt": "T",
                "States": { "T": {
                    "Type": "Task",
                    "Resource": "arn:aws:states:::lambda:invoke",
                    "Parameters": { "FunctionName": "f" },
                    "Retry": [{
                        "ErrorEquals": ["States.ALL"],
                        "IntervalSeconds": 1,
                        "BackoffRate": 1.0,
                        "MaxAttempts": 100
                    }],
                    "End": true
                }}
            }),
        )
        .await;
    harness.start_execution(&arn, json!({})).await;
    tokio::time::timeout(LIMIT, async {
        while lambda.calls().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("1 回目の呼び出しが届く");
    harness
}

async fn failing_lambda() -> FakeLambda {
    FakeLambda::start(|_, _| LambdaReply::raw(500, "{}".into())).await
}

#[tokio::test]
async fn 同じプロセスに_2_つ立てても状態が混ざらない() {
    let a = Harness::start().await;
    let b = Harness::start().await;
    assert_ne!(a.server().addr(), b.server().addr());

    let arn = a.create("only-a", pass()).await;
    let execution_arn = a.start_execution(&arn, json!({})).await;
    assert_eq!(a.wait(&execution_arn).await["status"], "SUCCEEDED");

    assert_eq!(
        b.ok("ListStateMachines", json!({})).await,
        json!({ "stateMachines": [] })
    );
    let reply = b
        .call(
            "DescribeExecution",
            json!({ "executionArn": execution_arn }),
        )
        .await;
    assert_eq!(reply.status, 400);

    // 片方を止めても、もう片方は動き続ける。
    a.stop().await;
    b.create("only-b", pass()).await;
}

#[tokio::test]
async fn url_は実際に待ち受けたアドレスを指す() {
    let server = Server::start(loopback()).await.unwrap();
    assert_ne!(server.addr().port(), 0);
    assert_eq!(server.url(), format!("http://{}", server.addr()));
}

#[tokio::test]
async fn 止めると走っている実行も止まる() {
    let lambda = failing_lambda().await;
    let harness = start_retrying(&lambda).await;

    tokio::time::timeout(LIMIT, harness.stop())
        .await
        .expect("すぐに止まる");

    let calls = lambda.calls().len();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(lambda.calls().len(), calls);
}

#[tokio::test]
async fn 捨てると走っている実行も止まる() {
    let lambda = failing_lambda().await;
    let harness = start_retrying(&lambda).await;

    drop(harness);

    let calls = lambda.calls().len();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(lambda.calls().len(), calls);
}

#[tokio::test]
async fn 止めた後はつないだままのクライアントからも呼べず_同じアドレスで立て直せる() {
    let harness = Harness::start().await;
    harness.create("before", pass()).await;
    let (addr, url) = (harness.server().addr(), harness.server().url());

    let client = tokio::time::timeout(LIMIT, harness.stop())
        .await
        .expect("つないだままの接続があっても止まる");
    assert!(client.post(url).send().await.is_err());

    let mut config = loopback();
    config.bind_address = addr.to_string();
    let server = Server::start(config).await.unwrap();
    assert_eq!(server.addr(), addr);
}

#[tokio::test]
async fn 起動時に読み込んだ定義の_arn_を名前順で返す() {
    let dir = temp_dir("server-state-machines");
    for name in ["b", "a"] {
        std::fs::write(dir.join(format!("{name}.asl.json")), pass().to_string()).unwrap();
    }

    let harness = Harness::builder().state_machines_dir(dir).start().await;

    assert_eq!(
        harness.server().state_machine_arns(),
        [state_machine_arn("a"), state_machine_arn("b")]
    );
}

#[tokio::test]
async fn 起動できないときは理由を返す() {
    let mut config = loopback();
    config.lambda_endpoint = Some("localhost:9001".into());
    assert_eq!(
        Server::start(config).await.unwrap_err(),
        "SFN_LOCAL_LAMBDA_ENDPOINT: http:// で始まる URL を指定してください: \"localhost:9001\""
    );

    let running = Server::start(loopback()).await.unwrap();
    let mut config = loopback();
    config.bind_address = running.addr().to_string();
    let reason = Server::start(config).await.unwrap_err();
    let expected = format!("SFN_LOCAL_BIND: {}: 待ち受けできません: ", running.addr());
    assert!(reason.starts_with(&expected), "{reason}");

    let dir = temp_dir("server-broken");
    std::fs::write(dir.join("broken.asl.json"), "{").unwrap();
    let mut config = loopback();
    config.state_machines_dir = Some(dir.clone());
    let reason = Server::start(config).await.unwrap_err();
    let expected = format!("SFN_LOCAL_STATE_MACHINES_DIR: {}: ", dir.display());
    assert!(reason.starts_with(&expected), "{reason}");
}
