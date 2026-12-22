//! 走っている実行の tokio タスク。サーバが終わるときに実行も終わるよう、切り離さずにまとめて持つ。

use std::sync::{Mutex, MutexGuard};

use tokio::task::JoinSet;

/// 捨てると、走っている実行をすべて打ち切る（`JoinSet` の drop）。
#[derive(Debug, Default)]
pub struct Executions {
    tasks: Mutex<JoinSet<()>>,
}

impl Executions {
    fn lock(&self) -> MutexGuard<'_, JoinSet<()>> {
        // 保持中に panic するコードは無いので、poison しても中身は壊れていない。
        self.tasks.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn spawn(&self, execution: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self.lock();
        // JoinSet は終わったタスクも取り出すまで持ち続けるので、増える前に捨てる。
        while tasks.try_join_next().is_some() {}
        tasks.spawn(execution);
    }

    /// 走っている実行をすべて打ち切り、終わるまで待つ。
    pub async fn shutdown(&self) {
        let mut tasks = std::mem::take(&mut *self.lock());
        tasks.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[tokio::test]
    async fn 打ち切った実行が終わるまで待つ() {
        let executions = Executions::default();
        let held = Arc::new(());
        let in_task = held.clone();
        executions.spawn(async move {
            let _in_task = in_task;
            std::future::pending::<()>().await;
        });

        executions.shutdown().await;

        assert_eq!(Arc::strong_count(&held), 1);
    }

    #[tokio::test]
    async fn 終わった実行は次の実行を始めるときに捨てる() {
        let executions = Executions::default();
        for _ in 0..3 {
            executions.spawn(async {});
            tokio::task::yield_now().await;
        }

        assert_eq!(executions.lock().len(), 1);
    }
}
