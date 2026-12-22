//! 1 本道にたどるステートの、履歴の中での現在地。

use crate::history::Body;
use crate::store::Store;
use crate::time::now_millis;

pub(super) struct Trail<'a> {
    /// 書き先の Store と実行の ARN。`None` なら何も書かない（DISTRIBUTED の Map の子は別の実行で、履歴を見る API が無い）。
    target: Option<(&'a Store, &'a str)>,
    /// 直前のイベントの `id`。次のイベントの `previousEventId` になる。
    pub(super) last: u64,
}

impl<'a> Trail<'a> {
    /// 実行の始まり。最初のステートの `previousEventId` は、`ExecutionStarted` の 1 ではなく 0（2026-12-22 実測）。
    pub(super) fn new(store: &'a Store, arn: &'a str) -> Self {
        Self {
            target: Some((store, arn)),
            last: 0,
        }
    }

    pub(super) fn silent() -> Self {
        Self {
            target: None,
            last: 0,
        }
    }

    /// 同じ履歴に書く、`last` から始まる別の道。元の道の現在地は変わらない。
    pub(super) fn branch(&self, last: u64) -> Self {
        Self {
            target: self.target,
            last,
        }
    }

    /// イベントを足し、その `id` を返す。
    pub(super) fn record(&mut self, body: Body) -> u64 {
        self.record_at(now_millis(), body)
    }

    pub(super) fn record_at(&mut self, at_ms: i64, body: Body) -> u64 {
        // 実行がもう終わっていれば足されず、現在地も変わらない。
        if let Some((store, arn)) = self.target
            && let Some(id) = store.record(arn, at_ms, self.last, body)
        {
            self.last = id;
        }
        self.last
    }
}
