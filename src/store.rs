//! ステートマシンと実行をメモリに持つ。再起動で消える。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::asl::Definition;
use crate::history::{Body, Event};

#[derive(Debug, Clone)]
pub struct StateMachine {
    pub arn: String,
    pub name: String,
    /// 受け取った定義の文字列（DescribeStateMachine でそのまま返す）。
    pub definition_text: String,
    pub definition: Arc<Definition>,
    pub role_arn: String,
    /// `STANDARD` か `EXPRESS`。今はどちらも同じように動かす。
    pub kind: String,
    pub creation_ms: i64,
}

#[derive(Debug, Clone)]
pub struct Execution {
    pub arn: String,
    pub state_machine_arn: String,
    pub name: String,
    pub input: String,
    pub start_ms: i64,
    pub status: Status,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Running,
    Succeeded {
        stop_ms: i64,
        output: String,
    },
    Failed {
        stop_ms: i64,
        error: Option<String>,
        cause: Option<String>,
    },
    TimedOut {
        stop_ms: i64,
    },
    /// StopExecution で止めた。`error`・`cause` は渡されたものだけ。
    Aborted {
        stop_ms: i64,
        error: Option<String>,
        cause: Option<String>,
    },
}

impl Status {
    /// API での名前。
    pub fn name(&self) -> &'static str {
        match self {
            Status::Running => "RUNNING",
            Status::Succeeded { .. } => "SUCCEEDED",
            Status::Failed { .. } => "FAILED",
            Status::TimedOut { .. } => "TIMED_OUT",
            Status::Aborted { .. } => "ABORTED",
        }
    }

    /// 終わった時刻。RUNNING では無い。
    pub fn stop_ms(&self) -> Option<i64> {
        match self {
            Status::Running => None,
            Status::Succeeded { stop_ms, .. }
            | Status::Failed { stop_ms, .. }
            | Status::Aborted { stop_ms, .. }
            | Status::TimedOut { stop_ms } => Some(*stop_ms),
        }
    }
}

/// CreateStateMachine の結果。
pub enum Created {
    New(StateMachine),
    /// 同じ名前・定義・ロールがすでにある（冪等に成功する）。
    Existing(StateMachine),
    /// 同じ名前で中身が違う。
    Conflict,
}

/// StartExecution の結果。
pub enum Started {
    New(Execution),
    /// 同じ名前の実行が RUNNING で、入力もバイト単位で同じ（冪等に成功する。2026-09-07 実測）。
    Existing(Execution),
    /// 同じ名前の実行がある（終わっているか、入力が違う）。
    Conflict,
}

/// 終わっている実行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    pub stop_ms: i64,
    /// この呼び出しで終わったか。前から終わっていたなら `false`。
    pub now: bool,
}

#[derive(Default)]
pub struct Store {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// キーは ARN。一覧が名前順になるよう BTreeMap にする（本物の順序は未実測）。
    state_machines: BTreeMap<String, StateMachine>,
    executions: HashMap<String, Execution>,
    /// 実行の ARN を受け付けた順に並べたもの（`executions` と同じ実行が入る）。添字が一覧の中での位置になる。
    /// `start_ms` では並べない（同じミリ秒の実行の順が決まらず、時計が戻ると新しい実行が後ろに回る）。
    /// 同じミリ秒の実行の、本物での順は未実測。
    started: Vec<String>,
    /// 実行の ARN から、その履歴（`executions` と同じ実行が入る）。`Execution` に入れないのは、写すたびに履歴まで写さないため。
    histories: HashMap<String, Vec<Event>>,
}

impl Inner {
    /// イベントを足し、その `id` を返す。`id` は足した順の連番。
    fn append(&mut self, arn: &str, at_ms: i64, previous_id: u64, body: Body) -> u64 {
        let events = self.histories.entry(arn.to_string()).or_default();
        let id = events.len() as u64 + 1;
        events.push(Event {
            id,
            previous_id,
            at_ms,
            body,
        });
        id
    }
}

impl Store {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // 保持中に panic するコードは無いので、poison しても中身は壊れていない。
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn create_state_machine(&self, state_machine: StateMachine) -> Created {
        let mut inner = self.lock();
        match inner.state_machines.get(&state_machine.arn) {
            Some(existing)
                if existing.definition_text == state_machine.definition_text
                    && existing.role_arn == state_machine.role_arn =>
            {
                Created::Existing(existing.clone())
            }
            Some(_) => Created::Conflict,
            None => {
                inner
                    .state_machines
                    .insert(state_machine.arn.clone(), state_machine.clone());
                Created::New(state_machine)
            }
        }
    }

    pub fn state_machine(&self, arn: &str) -> Option<StateMachine> {
        self.lock().state_machines.get(arn).cloned()
    }

    pub fn state_machines(&self) -> Vec<StateMachine> {
        self.lock().state_machines.values().cloned().collect()
    }

    /// 新しい実行なら、履歴を `ExecutionStarted` で始める。
    pub fn start_execution(&self, execution: Execution, role_arn: &str) -> Started {
        let mut inner = self.lock();
        match inner.executions.get(&execution.arn) {
            Some(existing)
                if existing.status == Status::Running
                    && existing.input.as_bytes() == execution.input.as_bytes() =>
            {
                Started::Existing(existing.clone())
            }
            Some(_) => Started::Conflict,
            None => {
                inner.started.push(execution.arn.clone());
                let body = Body::execution_started(&execution.input, role_arn);
                inner.append(&execution.arn, execution.start_ms, 0, body);
                inner
                    .executions
                    .insert(execution.arn.clone(), execution.clone());
                Started::New(execution)
            }
        }
    }

    /// 実行を終端状態にする。すでに終わっていれば何もしない（先に決まった終わり方が残る）。
    /// 残った方の終わった時刻を返す。実行が無ければ `None`。
    ///
    /// 実行の状態を変えるのはここだけ。自分で終わるときも StopExecution で止めるときも通る。
    /// 履歴の終わりのイベントも同じロックの中で足すので、必ず最後の 1 件になる。
    pub fn finish(&self, arn: &str, status: Status) -> Option<Ended> {
        let mut inner = self.lock();
        let execution = inner.executions.get_mut(arn)?;
        if execution.status != Status::Running {
            let stop_ms = execution.status.stop_ms()?;
            return Some(Ended {
                stop_ms,
                now: false,
            });
        }
        let ended = Body::execution_ended(&status);
        // 時間切れと中止は、どこで止まっても 0。ほかは直前のイベント（2026-12-22 実測）。
        let detached = matches!(status, Status::TimedOut { .. } | Status::Aborted { .. });
        execution.status = status;
        let stop_ms = execution.status.stop_ms()?;
        if let Some(body) = ended {
            let last = inner.histories.get(arn).map_or(0, Vec::len) as u64;
            inner.append(arn, stop_ms, if detached { 0 } else { last }, body);
        }
        Some(Ended { stop_ms, now: true })
    }

    /// 走っている実行の履歴にイベントを足し、その `id` を返す。もう終わっていれば足さない
    /// （止めた後に、打ち切りの効いていないタスクが少しだけ進むことがある）。
    pub fn record(&self, arn: &str, at_ms: i64, previous_id: u64, body: Body) -> Option<u64> {
        let mut inner = self.lock();
        let running = inner
            .executions
            .get(arn)
            .is_some_and(|execution| execution.status == Status::Running);
        running.then(|| inner.append(arn, at_ms, previous_id, body))
    }

    /// 履歴を古いものから並べて `read` に渡す。実行が無ければ `None`。
    pub fn history<T>(&self, arn: &str, read: impl FnOnce(&[Event]) -> T) -> Option<T> {
        self.lock().histories.get(arn).map(|events| read(events))
    }

    pub fn is_running(&self, arn: &str) -> bool {
        self.lock()
            .executions
            .get(arn)
            .is_some_and(|execution| execution.status == Status::Running)
    }

    pub fn execution(&self, arn: &str) -> Option<Execution> {
        self.lock().executions.get(arn).cloned()
    }

    /// `keep` に合う実行を、新しく始まったものから `limit` 件まで `item` に変えて返す。`before` があれば、
    /// その位置より前に始まったものだけを見る。続きがあれば、返した最後の実行の位置も返す。
    pub fn executions<T>(
        &self,
        before: Option<usize>,
        limit: usize,
        keep: impl Fn(&Execution) -> bool,
        item: impl Fn(&Execution) -> T,
    ) -> (Vec<T>, Option<usize>) {
        let inner = self.lock();
        let mut matched = inner
            .started
            .iter()
            .enumerate()
            .take(before.unwrap_or(usize::MAX))
            .rev()
            .map(|(position, arn)| (position, &inner.executions[arn]))
            .filter(|(_, execution)| keep(execution));

        let mut items = Vec::new();
        let mut last = None;
        for (position, execution) in matched.by_ref().take(limit) {
            items.push(item(execution));
            last = Some(position);
        }
        (items, matched.next().and(last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(store: &Store, name: &str, start_ms: i64) {
        let execution = Execution {
            arn: name.into(),
            state_machine_arn: "machine".into(),
            name: name.into(),
            input: "{}".into(),
            start_ms,
            status: Status::Running,
        };
        let started = store.start_execution(execution, "role");
        assert!(matches!(started, Started::New(_)));
    }

    fn page(store: &Store, before: Option<usize>, limit: usize) -> (Vec<String>, Option<usize>) {
        store.executions(before, limit, |_| true, |execution| execution.name.clone())
    }

    #[test]
    fn 同じミリ秒に始まった実行も_1_件ずつ重ならずに送れる() {
        let store = Store::default();
        for name in ["a", "b", "c"] {
            start(&store, name, 5);
        }

        let (first, next) = page(&store, None, 1);
        assert_eq!(first, ["c"]);
        // ページの間に、同じミリ秒の実行が始まり、送った先の実行が終わっても、続きは変わらない。
        start(&store, "d", 5);
        store.finish("b", Status::TimedOut { stop_ms: 9 });
        let (second, next) = page(&store, next, 1);
        assert_eq!(second, ["b"]);
        assert_eq!(page(&store, next, 1), (vec!["a".into()], None));
    }

    #[test]
    fn 先に決まった終わり方だけが残る() {
        let store = Store::default();
        start(&store, "a", 5);
        let aborted = Status::Aborted {
            stop_ms: 7,
            error: None,
            cause: None,
        };
        let ended = |now| Some(Ended { stop_ms: 7, now });
        assert_eq!(store.finish("a", aborted.clone()), ended(true));
        assert_eq!(
            store.finish("a", Status::TimedOut { stop_ms: 9 }),
            ended(false)
        );
        assert_eq!(store.execution("a").unwrap().status, aborted);
        assert_eq!(store.finish("none", aborted), None);
    }

    #[test]
    fn 終わった実行の履歴には足されない() {
        let store = Store::default();
        start(&store, "a", 5);
        let entered = || Body::state_entered("Pass", "P", &serde_json::json!({}));
        assert_eq!(store.record("a", 6, 0, entered()), Some(2));

        let aborted = Status::Aborted {
            stop_ms: 7,
            error: None,
            cause: None,
        };
        store.finish("a", aborted);
        // 打ち切りの効く前に、止めたタスクがもう 1 歩進んだとき。
        assert_eq!(store.record("a", 8, 2, entered()), None);
        store.finish("a", Status::TimedOut { stop_ms: 9 });

        let kinds = store.history("a", |events| {
            let kinds = events.iter().map(|event| event.body.kind.clone());
            kinds.collect::<Vec<_>>()
        });
        let expected = ["ExecutionStarted", "PassStateEntered", "ExecutionAborted"];
        assert_eq!(kinds.unwrap(), expected);
    }

    #[test]
    fn 時計が戻っても後から始まったものが先に並ぶ() {
        let store = Store::default();
        start(&store, "first", 6);
        start(&store, "second", 5);
        assert_eq!(page(&store, None, 9).0, ["second", "first"]);
    }
}
