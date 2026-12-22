//! サーバを同じプロセスの中で動かす入口。バイナリ（main.rs）も結合テストもここから起動する。

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::routing::post;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::engine::executions::Executions;
use crate::engine::lambda::Lambda;
use crate::handler::{self, App};
use crate::loader;
use crate::store::Store;

/// 動いている sfn-local。
///
/// 捨てるか [`stop`](Self::stop) を呼ぶと、待ち受けと走っている実行が終わる。ステートマシンと実行は
/// `Server` ごとに分かれている。
///
/// [`start`](Self::start) を呼んだ tokio のランタイムの上で動くので、そのランタイムが終わると一緒に終わる。
/// `#[tokio::test]` はテストごとにランタイムを作るため、使い回さずテストごとに立てる。
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), String> {
/// use sfn_local::Server;
/// use sfn_local::config::Config;
///
/// let mut config = Config::default();
/// config.bind_address = "127.0.0.1:0".into(); // 空いているポート
/// let server = Server::start(config).await?;
/// println!("{}", server.url());
/// server.stop().await;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
#[must_use = "捨てるとサーバが止まる"]
pub struct Server {
    addr: SocketAddr,
    state_machine_arns: Vec<String>,
    executions: Arc<Executions>,
    /// 捨てると待ち受けを閉じる合図になる。値は送らない。
    shutdown: oneshot::Sender<()>,
    serving: JoinHandle<io::Result<()>>,
}

impl Server {
    /// 待ち受けを始める。設定の値が崩れている・待ち受けられない・定義を読めないときは理由を返す。
    pub async fn start(config: Config) -> Result<Self, String> {
        config.validate()?;
        let bind_error = |e: io::Error| {
            format!(
                "SFN_LOCAL_BIND: {}: 待ち受けできません: {e}",
                config.bind_address
            )
        };
        let listener = TcpListener::bind(&config.bind_address)
            .await
            .map_err(bind_error)?;
        let addr = listener.local_addr().map_err(bind_error)?;
        let (router, state_machine_arns, executions) = assemble(config)?;

        let (shutdown, on_shutdown) = oneshot::channel::<()>();
        let serve = axum::serve(listener, router).with_graceful_shutdown(async {
            // 送る側が捨てられると Err で終わる。それが合図。
            let _ = on_shutdown.await;
        });
        Ok(Self {
            addr,
            state_machine_arns,
            executions,
            shutdown,
            serving: tokio::spawn(serve.into_future()),
        })
    }

    /// 実際に待ち受けているアドレス。ポート 0 で始めたときは、割り当てられたポートが入る。
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// AWS SDK の endpoint URL に渡す URL（末尾の `/` は無い）。
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// 起動時に [`Config::state_machines_dir`] から読み込んだステートマシンの ARN（名前順）。
    pub fn state_machine_arns(&self) -> &[String] {
        &self.state_machine_arns
    }

    /// 待ち受けと接続を閉じ、走っている実行を打ち切って、すべて終わるまで待つ。
    /// Lambda にすでに届いた呼び出しは、Lambda の側では止まらない。
    pub async fn stop(self) {
        drop(self.shutdown);
        // 接続が全部閉じてから実行を打ち切るので、この後に新しい実行は始まらない。
        let _ = self.serving.await;
        self.executions.shutdown().await;
    }

    /// 止めずに動かし続ける。サーバが自分から終わることは無く、返るのは異常のときだけ。
    pub async fn wait(self) -> io::Result<()> {
        // 合図の送り手を持ったまま待つ（捨てると止まる）。
        let _shutdown = self.shutdown;
        self.serving.await?
    }
}

/// Step Functions API を受けるルータ、起動時に読み込んだステートマシンの ARN（名前順）、走っている実行の持ち主。
/// awsJson1.0 なのでパスは / だけ。定義を 1 つでも読めなければ理由を返す。
fn assemble(config: Config) -> Result<(Router, Vec<String>, Arc<Executions>), String> {
    let store = Arc::new(Store::default());
    let loaded = match &config.state_machines_dir {
        Some(dir) => loader::load(dir, &config, &store)?,
        None => Vec::new(),
    };
    let executions = Arc::new(Executions::default());
    let app = App {
        lambda: Arc::new(Lambda::new(
            config.lambda_endpoint.clone(),
            config.lambda_function_map.clone(),
        )),
        config: Arc::new(config),
        store,
        executions: executions.clone(),
    };

    let router = Router::new()
        .route("/", post(handler::dispatch))
        .with_state(app);
    Ok((router, loaded, executions))
}
