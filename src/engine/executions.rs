//! 走っている実行の tokio タスク。サーバが終わるときに実行も終わるよう、切り離さずにまとめて持つ。

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinSet};

/// 捨てると、走っている実行をすべて打ち切る（`JoinSet` の drop）。
#[derive(Debug, Default)]
pub struct Executions {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    tasks: JoinSet<()>,
    /// 実行の ARN から、そのタスクを引く。
    running: HashMap<String, Running>,
}

#[derive(Debug)]
struct Running {
    abort: AbortHandle,
    /// 送り手はタスクが持つ。値は送らず、タスクが消えて送り手が捨てられるのが合図。
    ended: watch::Receiver<()>,
}

impl Executions {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // 保持中に panic するコードは無いので、poison しても中身は壊れていない。
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn spawn(&self, arn: String, execution: impl Future<Output = ()> + Send + 'static) {
        let mut inner = self.lock();
        // JoinSet は終わったタスクも取り出すまで持ち続けるので、増える前に捨てる。
        while inner.tasks.try_join_next().is_some() {}
        inner.running.retain(|_, task| !task.abort.is_finished());

        let (alive, ended) = watch::channel(());
        let abort = inner.tasks.spawn(async move {
            // `execution` より後に捨てられる。
            let _alive = alive;
            execution.await;
        });
        inner.running.insert(arn, Running { abort, ended });
    }

    /// 実行を打ち切り、そのタスクが消えるまで待つ。走っていなければ何もしない。
    ///
    /// 打ち切りは次の await まで効かず、その間に Lambda を呼びうるので、消えるのを待つ。
    /// 打ち切りそのものは最初の await より前に済むので、途中で捨てられても実行は止まる。
    pub async fn stop(&self, arn: &str) {
        let ended = self.lock().running.get(arn).map(|task| {
            task.abort.abort();
            task.ended.clone()
        });
        if let Some(mut ended) = ended {
            // 値は送られないので、返るのは送り手が捨てられたとき（Err）だけ。
            let _ = ended.changed().await;
        }
    }

    /// 走っている実行をすべて打ち切り、終わるまで待つ。
    pub async fn shutdown(&self) {
        let mut inner = std::mem::take(&mut *self.lock());
        inner.tasks.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn 打ち切った実行が終わるまで待つ() {
        let executions = Executions::default();
        let held = Arc::new(());
        let in_task = held.clone();
        executions.spawn("a".into(), async move {
            let _in_task = in_task;
            std::future::pending::<()>().await;
        });

        executions.shutdown().await;

        assert_eq!(Arc::strong_count(&held), 1);
    }

    #[tokio::test]
    async fn 終わった実行は次の実行を始めるときに捨てる() {
        let executions = Executions::default();
        for arn in ["a", "b", "c"] {
            executions.spawn(arn.into(), async {});
            tokio::task::yield_now().await;
        }

        let inner = executions.lock();
        assert_eq!(inner.tasks.len(), 1);
        assert_eq!(inner.running.keys().collect::<Vec<_>>(), ["c"]);
    }

    /// 打ち切りが効くのは次の await なので、別のスレッドで動いている途中のタスクは、少しの間そのまま進む。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn 止めるとその実行だけが消え_消えるまで待つ() {
        let executions = Executions::default();
        let (stopped, other) = (Arc::new(()), Arc::new(()));
        let (busy, started) = tokio::sync::oneshot::channel();
        let held = stopped.clone();
        executions.spawn("a".into(), async move {
            let _held = held;
            let _ = busy.send(());
            std::thread::sleep(Duration::from_millis(200));
            std::future::pending::<()>().await;
        });
        let held = other.clone();
        executions.spawn("b".into(), async move {
            let _held = held;
            std::future::pending::<()>().await;
        });
        started.await.unwrap();

        // 同時に 2 回止めても、どちらも消えるまで待つ。
        let check = async {
            executions.stop("a").await;
            assert_eq!(Arc::strong_count(&stopped), 1);
        };
        let again = async {
            executions.stop("a").await;
            assert_eq!(Arc::strong_count(&stopped), 1);
        };
        tokio::join!(check, again);

        assert_eq!(Arc::strong_count(&other), 2);
        // もう消えた実行と、知らない実行では、すぐに返る。
        executions.stop("a").await;
        executions.stop("none").await;
    }

    /// StopExecution を呼んだ側が応答の前に切断すると、待っている途中で捨てられる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn 待つのをやめても打ち切りは効いている() {
        let executions = Executions::default();
        let held = Arc::new(());
        let in_task = held.clone();
        let (busy, started) = tokio::sync::oneshot::channel();
        executions.spawn("a".into(), async move {
            let _in_task = in_task;
            let _ = busy.send(());
            std::thread::sleep(Duration::from_millis(200));
            std::future::pending::<()>().await;
        });
        started.await.unwrap();

        let stop = tokio::time::timeout(Duration::from_millis(10), executions.stop("a"));
        assert!(stop.await.is_err());

        tokio::time::timeout(Duration::from_secs(5), async {
            while Arc::strong_count(&held) > 1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("タスクが消える");
    }
}
