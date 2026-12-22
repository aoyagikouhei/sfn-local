//! `sfn-local healthcheck`。同じコンテナ（ホスト）で動く sfn-local の API に 1 回問い合わせる。
//!
//! イメージに curl などが無いので、Dockerfile の `HEALTHCHECK` は実行ファイル自身で確かめる。本物に無い HTTP の経路は足さず、
//! 必須の引数が無く読み取りだけの `ListStateMachines` を呼ぶ。

use std::env;
use std::error::Error;
use std::net::SocketAddr;
use std::time::Duration;

use sfn_local::config::DEFAULT_BIND_ADDRESS;

/// 名前解決から応答までの上限。Dockerfile の `--timeout` はこれより長くする。
const TIMEOUT: Duration = Duration::from_secs(3);

/// 200 が返れば成功。ほかは理由を返す。設定は `SFN_LOCAL_BIND` だけを読む（ほかの設定が崩れていても確かめられる）。
pub async fn run() -> Result<(), String> {
    let bind = env::var("SFN_LOCAL_BIND").unwrap_or_else(|_| DEFAULT_BIND_ADDRESS.into());
    let url = format!("http://{}", target(&bind));
    let fail = |reason: String| format!("{url}: {reason}");

    let response = reqwest::Client::builder()
        // コンテナに注入された HTTP_PROXY を使わない。
        .no_proxy()
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| fail(describe(&e.without_url())))?
        .post(&url)
        .header("x-amz-target", "AWSStepFunctions.ListStateMachines")
        .header("content-type", "application/x-amz-json-1.0")
        .body("{}")
        .send()
        .await
        .map_err(|e| {
            fail(if e.is_timeout() {
                format!("{} 秒待っても応答がありません", TIMEOUT.as_secs())
            } else {
                describe(&e.without_url())
            })
        })?;
    // 別のサーバが同じポートを使っていることもある。
    if response.status() != reqwest::StatusCode::OK {
        return Err(fail(format!(
            "sfn-local の応答ではありません: {}",
            response.status()
        )));
    }
    Ok(())
}

/// 待ち受けのアドレスを接続先に読み替える。`0.0.0.0` と `[::]` は接続先にできないので、ループバックにする。
///
/// `[::]` も `127.0.0.1` にする。Linux の既定では `[::]` が IPv4 も受け、`::1` の無いコンテナでも通る。
fn target(bind: &str) -> String {
    match bind.parse::<SocketAddr>() {
        Ok(addr) if addr.ip().is_unspecified() => format!("127.0.0.1:{}", addr.port()),
        _ => bind.to_string(),
    }
}

/// 原因までつないだ文言。`reqwest::Error` の表示だけでは、つながらなかった理由が出ない。
fn describe(error: &dyn Error) -> String {
    match error.source() {
        Some(source) => format!("{error}: {}", describe(source)),
        None => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 接続先にできないアドレスだけをループバックに読み替える() {
        for (bind, expected) in [
            (DEFAULT_BIND_ADDRESS, "127.0.0.1:8083"),
            ("0.0.0.0:9000", "127.0.0.1:9000"),
            ("[::]:9000", "127.0.0.1:9000"),
            ("127.0.0.2:9000", "127.0.0.2:9000"),
            ("[::1]:9000", "[::1]:9000"),
            ("localhost:9000", "localhost:9000"),
        ] {
            assert_eq!(target(bind), expected);
        }
    }
}
