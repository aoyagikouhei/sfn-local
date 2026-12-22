//! テストのプロセスの中でサーバを立てる入口（`sfn_local::Server`）。

mod common;

use std::time::Duration;

use common::{FakeLambda, Harness, LambdaReply, state_machine_arn, temp_dir};
use serde_json::{Value, json};
use sfn_local::Server;
use sfn_local::config::Config;
use tokio::net::TcpStream;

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

/// つないで `request` を送り、サーバが読むまで待つ。リクエストの途中までを渡すと、送りきらない接続になる。
async fn connect_and_send(server: &Server, request: &str) -> TcpStream {
    let stream = TcpStream::connect(server.addr()).await.unwrap();
    send(&stream, request).await;
    // 読まれたことを外から知る方法が無いので、時間で待つ。
    tokio::time::sleep(Duration::from_millis(200)).await;
    stream
}

async fn send(stream: &TcpStream, bytes: &str) {
    stream.writable().await.unwrap();
    assert_eq!(stream.try_write(bytes.as_bytes()).unwrap(), bytes.len());
}

/// サーバが閉じるまで読む。
async fn read_to_close(stream: &TcpStream) -> String {
    let read = async {
        let (mut received, mut buffer) = (Vec::new(), [0; 1024]);
        loop {
            stream.readable().await.unwrap();
            match stream.try_read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => received.extend_from_slice(&buffer[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                // 読み残しのあるまま閉じると RST になる。
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => break,
                Err(e) => panic!("{e}"),
            }
        }
        String::from_utf8(received).unwrap()
    };
    tokio::time::timeout(LIMIT, read)
        .await
        .expect("サーバが接続を閉じる")
}

/// 本文を送りきるまでの 2 つに分けたリクエスト。
fn split_request(operation: &str, body: &Value) -> (String, String) {
    let body = body.to_string();
    let (first, rest) = body.split_at(body.len() / 2);
    let head = format!(
        "POST / HTTP/1.1\r\nHost: localhost\r\nX-Amz-Target: AWSStepFunctions.{operation}\r\n\
         Content-Length: {}\r\n\r\n{first}",
        body.len()
    );
    (head, rest.to_string())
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
async fn ヘッダを送りきらない接続があっても止まる() {
    let harness = Harness::start().await;
    let stream = connect_and_send(harness.server(), "POST / HTTP/1.1\r\n").await;

    tokio::time::timeout(LIMIT, harness.stop())
        .await
        .expect("送りきらない接続を待ち続けない");

    assert_eq!(read_to_close(&stream).await, "");
}

#[tokio::test]
async fn 本文を送りきらない接続があっても止まり_後から送りきっても実行は始まらない() {
    let lambda = failing_lambda().await;
    let harness = start_retrying(&lambda).await;
    let (head, rest) = split_request(
        "StartExecution",
        &json!({ "stateMachineArn": state_machine_arn("retrying"), "input": "{}" }),
    );
    let stream = connect_and_send(harness.server(), &head).await;

    tokio::time::timeout(LIMIT, harness.stop())
        .await
        .expect("送りきらない接続を待ち続けない");

    let calls = lambda.calls().len();
    // 相手はもう閉じているので、送れても送れなくてもよい。
    let _ = stream.try_write(rest.as_bytes());
    assert_eq!(read_to_close(&stream).await, "");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(lambda.calls().len(), calls);
}

/// 1 秒は合図から数える。届くたびに延びない。
#[tokio::test]
async fn 少しずつ送り続ける接続があっても止まる() {
    let harness = Harness::start().await;
    let stream = connect_and_send(harness.server(), "POST / HTTP/1.1\r\nX-Slow: ").await;

    let trickle = async {
        loop {
            // 切られた後は送れない。
            let _ = stream.try_write(b"a");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::select! {
        stopped = tokio::time::timeout(LIMIT, harness.stop()) => {
            stopped.expect("送り続ける接続を待ち続けない");
        }
        () = trickle => {}
    }
}

/// サーバが書き込みで待っている間は、リクエストの続きを読まない。書き込みの側でも切れないと終わらない。
#[tokio::test]
async fn 応答を読まない接続があっても止まる() {
    let harness = Harness::start().await;
    let arn = harness.create("large", pass()).await;
    let input = json!({ "large": "a".repeat(200_000) });
    let execution_arn = harness.start_execution(&arn, input).await;
    harness.wait(&execution_arn).await;
    // 入力と出力で 1 件 400 KB ほど。ソケットのバッファに収まらない量を求めて、読まない。
    let (head, rest) = split_request(
        "DescribeExecution",
        &json!({ "executionArn": execution_arn }),
    );
    let _stream = connect_and_send(harness.server(), &(head + &rest).repeat(100)).await;

    tokio::time::timeout(LIMIT, harness.stop())
        .await
        .expect("読まない接続を待ち続けない");
}

#[tokio::test]
async fn 何も送っていない接続は待たずに閉じる() {
    let harness = Harness::start().await;
    // 1 回使って、つないだままにする。
    harness.create("before", pass()).await;
    let _unused = connect_and_send(harness.server(), "").await;

    // 接続を切るまでの 1 秒を待たない。
    tokio::time::timeout(Duration::from_millis(500), harness.stop())
        .await
        .expect("すぐに止まる");
}

#[tokio::test]
async fn 止めている間に送りきった_stop_execution_には応答してから閉じる() {
    let lambda = failing_lambda().await;
    let harness = start_retrying(&lambda).await;
    let listed = harness
        .ok(
            "ListExecutions",
            json!({ "stateMachineArn": state_machine_arn("retrying") }),
        )
        .await;
    let (head, rest) = split_request(
        "StopExecution",
        &json!({ "executionArn": listed["executions"][0]["executionArn"] }),
    );
    let stream = connect_and_send(harness.server(), &head).await;

    let finish = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        send(&stream, &rest).await;
        read_to_close(&stream).await
    };
    let (stopped, response) = tokio::join!(tokio::time::timeout(LIMIT, harness.stop()), finish);

    stopped.expect("StopExecution と重なっても止まる");
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(response.contains("stopDate"), "{response}");
}

#[tokio::test]
async fn 送りきらない接続があっても_捨てると走っている実行も止まる() {
    let lambda = failing_lambda().await;
    let harness = start_retrying(&lambda).await;
    let stream = connect_and_send(harness.server(), "POST / HTTP/1.1\r\n").await;

    drop(harness);

    assert_eq!(read_to_close(&stream).await, "");
    let calls = lambda.calls().len();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(lambda.calls().len(), calls);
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
