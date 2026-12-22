use std::error::Error;
use std::io;

use sfn_local::Server;
use sfn_local::config::{Config, LOG_KEY};

mod healthcheck;

/// ローカル用の Step Functions 代役。引数なしで起動し、`healthcheck` を付けると動いている sfn-local を確かめる。
#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    // 設定エラーは `String` なので、`?` で `main` の出口に渡すと Rust の既定のハンドラが
    // `Error: "..."` と Debug 形（引用符とエスケープ付き）で表示する。理由を平文の 1 行で出して止める。
    let exit = |reason: String| -> ! {
        eprintln!("{reason}");
        std::process::exit(1);
    };
    // 書き間違いを無視すると 2 つ目のサーバが起動するので、知らない引数では止める。
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => {}
        [command] if command == "healthcheck" => {
            healthcheck::run()
                .await
                .unwrap_or_else(|reason| exit(reason));
            // 終わらない名前解決をランタイムの後始末が待たないよう、ここで終わる。
            std::process::exit(0);
        }
        _ => {
            let args: Vec<_> = args.iter().map(|arg| format!("{arg:?}")).collect();
            exit(format!(
                "知らない引数です: {}（使えるのは healthcheck だけ。サーバは引数なしで起動します）",
                args.join(" ")
            ));
        }
    }
    // 起動より先に受け始める。起動の途中で届いたシグナルも取りこぼさない。
    let stop_signal =
        stop_signal().unwrap_or_else(|e| exit(format!("シグナルを受けられません: {e}")));
    let mut config = Config::from_env().unwrap_or_else(|reason| exit(reason));
    // 組み込んで使うときの既定は「出さない」なので、出す方の既定はバイナリの側で決める。
    if std::env::var_os(LOG_KEY).is_none() {
        config.log = true;
    }
    let settings = format!(
        "region: {}, account: {}, lambda endpoint: {}",
        config.region,
        config.account_id,
        config.lambda_endpoint.as_deref().unwrap_or("-")
    );
    let server = Server::start(config)
        .await
        .unwrap_or_else(|reason| exit(reason));

    println!("sfn-local listening on {} ({settings})", server.addr());
    for arn in server.state_machine_arns() {
        println!("state machine loaded: {arn}");
    }

    // シグナルが来たら `wait` の future ごと `Server` を捨てて待ち受けを閉じ、走っている実行はランタイムと一緒に
    // 終わらせる。`Server::stop` は、リクエストを送りきらないクライアントがいると最大 1 秒待つ。
    tokio::select! {
        result = server.wait() => result?,
        () = stop_signal => {}
    }

    Ok(())
}

/// SIGTERM（`docker stop`）か SIGINT（Ctrl-C）が届くと終わる future。
///
/// コンテナでは sfn-local が PID 1 になり、ハンドラの無いシグナルは無視される。
#[cfg(unix)]
fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}

#[cfg(not(unix))]
fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    Ok(async {
        // 受けられないときは、OS の既定の動き（終了）に任せる。
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    })
}
