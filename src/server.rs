//! サーバを同じプロセスの中で動かす入口。バイナリ（main.rs）も結合テストもここから起動する。

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::routing::post;
use axum::serve::Listener;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::engine::executions::Executions;
use crate::engine::lambda::Lambda;
use crate::handler::{self, App};
use crate::loader;
use crate::store::Store;

/// 終わる合図から、残っている接続を切るまでの時間。リクエストを送りきらない接続があっても終われるようにする。
///
/// 待つのは、受け取り中のリクエストに応答を返すため。同じ PC の中の相手ならミリ秒で済むので、遅い環境での余裕をみて
/// 1 秒にした（見積もりで、実測した値ではない）。処理に 1 秒を超えたリクエストは、応答を返さずに切る。
const CLOSE_LIMIT: Duration = Duration::from_secs(1);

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
    shutdown: watch::Sender<()>,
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

        let (shutdown, on_shutdown) = watch::channel(());
        let (cut, on_cut) = watch::channel(());
        let listener = CuttableListener { listener, on_cut };
        let serve = axum::serve(listener, router)
            .with_graceful_shutdown(sender_dropped(on_shutdown.clone()));
        let serving = async move {
            let limit = async {
                sender_dropped(on_shutdown).await;
                tokio::time::sleep(CLOSE_LIMIT).await;
                drop(cut);
                // 切った接続が閉じると、待ち受けの側が終わる。
                std::future::pending().await
            };
            tokio::select! {
                result = serve.into_future() => result,
                never = limit => never,
            }
        };
        Ok(Self {
            addr,
            state_machine_arns,
            executions,
            shutdown,
            serving: tokio::spawn(serving),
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
    ///
    /// 受け取り中のリクエストには応答を返してから閉じるが、待つのは 1 秒まで。それを過ぎた接続は切る。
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

/// 送り手が捨てられるのを待つ。値は送らないので、返るのは Err のときだけ。
async fn sender_dropped(mut receiver: watch::Receiver<()>) {
    let _ = receiver.changed().await;
}

/// 受けた接続を、後からまとめて切れる待ち受け。
///
/// axum は接続ごとに別のタスクを作って手放すので、待ち受けのタスクを打ち切っても接続は残り、ハンドラも動きうる。
/// 読み書きをエラーにすれば、接続のタスクは自分で終わり、axum はそれを待ってから返る。
struct CuttableListener {
    listener: TcpListener,
    /// 送り手が捨てられるのが、切る合図。
    on_cut: watch::Receiver<()>,
}

impl Listener for CuttableListener {
    type Io = CuttableStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        // 失敗したときの再試行は axum の実装に任せる。
        let (stream, addr) = Listener::accept(&mut self.listener).await;
        let cut = Some(Box::pin(sender_dropped(self.on_cut.clone())) as _);
        (CuttableStream { stream, cut }, addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

/// 切る合図の後は、読み書きがエラーになる接続。
struct CuttableStream {
    stream: TcpStream,
    /// 切る合図を待つ future。終わったら `None`。
    cut: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl CuttableStream {
    /// 切られていればエラーを返す。まだなら、合図で起きるように `cx` を登録する。
    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if let Some(cut) = &mut self.cut {
            if cut.as_mut().poll(cx).is_pending() {
                return Ok(());
            }
            self.cut = None;
        }
        Err(io::ErrorKind::ConnectionAborted.into())
    }
}

impl AsyncRead for CuttableStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check(cx)?;
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for CuttableStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check(cx)?;
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    // TCP の flush と shutdown は待たないので、切った後もそのまま通す。
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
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
