//! `sfn-local healthcheck`。バイナリを実際に起動して終了コードと標準エラーを見る。

use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use axum::Router;
use sfn_local::Server;
use sfn_local::config::Config;
use tokio::net::TcpSocket;

/// 引数と環境変数を渡して起動し、終わるまで待つ。サーバとして起動してしまったら 10 秒で失敗させる。
async fn run(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sfn-local"))
        .args(args)
        .env_clear()
        .envs(env.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("バイナリを起動できる");
    let started = Instant::now();
    // 相手のサーバは同じランタイムで動くので、止まって待たない。
    while child.try_wait().expect("状態を取れる").is_none() {
        if started.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            panic!("10 秒待っても終わらない: {args:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    child.wait_with_output().expect("出力を読める")
}

async fn healthcheck(bind: &str) -> Output {
    run(&["healthcheck"], &[("SFN_LOCAL_BIND", bind)]).await
}

async fn start(bind: &str) -> Server {
    let mut config = Config::default();
    config.bind_address = bind.into();
    Server::start(config).await.expect("起動できる")
}

#[track_caller]
fn assert_healthy(output: &Output) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
}

/// 終了コードが 1（Docker は 2 を予約している）で、理由が 1 行だけ出る。
#[track_caller]
fn assert_unhealthy(output: &Output, reason: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(reason), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
}

#[tokio::test]
async fn 起動中なら_0_で終わる() {
    // 待ち受けの書き方、確認に渡す書き方（ポートは割り当てられたもの）。
    for host in ["127.0.0.1", "0.0.0.0", "[::]", "[::1]", "localhost"] {
        let server = start(&format!("{host}:0")).await;
        let bind = format!("{host}:{}", server.addr().port());

        assert_healthy(&healthcheck(&bind).await);
    }
}

#[tokio::test]
async fn 止まっていれば_1_で終わる() {
    // 待ち受けずにポートだけを押さえる（並列に走るほかのテストに同じポートを使わせない）。
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let bind = socket.local_addr().unwrap().to_string();

    assert_unhealthy(&healthcheck(&bind).await, &format!("http://{bind}: "));
}

#[tokio::test]
async fn 応答しない相手を長く待たない() {
    // つながるが、誰も受け取らない。
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let bind = listener.local_addr().unwrap().to_string();
    let started = Instant::now();

    let output = healthcheck(&bind).await;

    assert_unhealthy(&output, "3 秒待っても応答がありません");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn sfn_local_でないサーバの応答は起動中とみなさない() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, Router::new()).await });

    assert_unhealthy(&healthcheck(&bind).await, "404");
}

#[tokio::test]
async fn プロキシの環境変数があっても直に確かめる() {
    let server = start("127.0.0.1:0").await;
    let bind = server.addr().to_string();

    let output = run(
        &["healthcheck"],
        &[
            ("SFN_LOCAL_BIND", &bind),
            ("HTTP_PROXY", "http://127.0.0.1:1"),
        ],
    )
    .await;

    assert_healthy(&output);
}

#[tokio::test]
async fn 待ち受けのほかの設定は見ない() {
    let server = start("127.0.0.1:0").await;
    let bind = server.addr().to_string();

    let output = run(
        &["healthcheck"],
        &[("SFN_LOCAL_BIND", &bind), ("SFN_LOCAL_ACCOUNT_ID", "abc")],
    )
    .await;

    assert_healthy(&output);
}

#[tokio::test]
async fn 知らない引数は理由を出して止める() {
    for (args, unknown) in [
        (&["healthchek"][..], "\"healthchek\""),
        (&["healthcheck", "x"], "\"healthcheck\" \"x\""),
        (&["--help"], "\"--help\""),
    ] {
        let output = run(args, &[("SFN_LOCAL_BIND", "127.0.0.1:0")]).await;

        assert_unhealthy(&output, &format!("知らない引数です: {unknown}"));
        assert!(output.stdout.is_empty(), "起動していない");
    }
}
