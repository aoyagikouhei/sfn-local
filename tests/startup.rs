//! 起動時の表示。バイナリを実際に起動して標準出力と標準エラーを見る。

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

/// テストが途中で落ちてもバイナリを残さない。
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn 不正な環境変数で止まるときは理由を平文で標準エラーに出す() {
    let output = Command::new(env!("CARGO_BIN_EXE_sfn-local"))
        .env("SFN_LOCAL_BIND", "")
        .output()
        .expect("バイナリを起動できる");

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "SFN_LOCAL_BIND: 空です\n"
    );
}

#[test]
fn 読めない定義があれば起動を止める() {
    let dir = common::temp_dir("broken-definition");
    let file = dir.join("broken.asl.json");
    std::fs::write(
        &file,
        r#"{"StartAt": "A", "States": {"A": {"Type": "Parallel", "Branches": [], "End": true}}}"#,
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sfn-local"))
        .env("SFN_LOCAL_BIND", "127.0.0.1:0")
        .env("SFN_LOCAL_STATE_MACHINES_DIR", &dir)
        .output()
        .expect("バイナリを起動できる");

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "SFN_LOCAL_STATE_MACHINES_DIR: {}: {}: UNSUPPORTED_BY_SFN_LOCAL: the state type 'Parallel' is not supported by sfn-local yet at /States/A\n",
            dir.display(),
            file.display()
        )
    );
}

#[tokio::test]
async fn 実際に待ち受けたアドレスを表示して応答する() {
    let mut running = Running(
        Command::new(env!("CARGO_BIN_EXE_sfn-local"))
            .env("SFN_LOCAL_BIND", "127.0.0.1:0")
            .stdout(Stdio::piped())
            .spawn()
            .expect("バイナリを起動できる"),
    );
    let mut line = String::new();
    BufReader::new(running.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();

    let addr = line
        .strip_prefix("sfn-local listening on ")
        .and_then(|rest| rest.split_once(' '))
        .map(|(addr, _)| addr)
        .unwrap_or_else(|| panic!("{line}"));
    let response = reqwest::Client::new()
        .post(format!("http://{addr}"))
        .header("x-amz-target", "AWSStepFunctions.ListStateMachines")
        .body("{}")
        .send()
        .await
        .expect("応答が返る");
    assert_eq!(response.status(), 200);
}

#[test]
fn 待ち受けられないときは理由を平文で標準エラーに出す() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sfn-local"))
        .env("SFN_LOCAL_BIND", addr.to_string())
        .output()
        .expect("バイナリを起動できる");

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    let expected = format!("SFN_LOCAL_BIND: {addr}: 待ち受けできません: ");
    assert!(stderr.starts_with(&expected), "{stderr}");
}
