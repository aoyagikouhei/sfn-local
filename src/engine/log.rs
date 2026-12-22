//! 実行の経過のログ。1 つの出来事を 1 行で stderr に書く（形は docs/configuration.md）。
//!
//! 入力・出力・payload の中身は渡さない。`cause` は、入力の値を伏せた形（`Reason::logged`）を渡す。

use std::fmt::{Display, Write as _};
use std::io::Write as _;

use serde_json::Value;

use crate::store::Status;
use crate::time::{iso8601, now_millis};

use super::Failure;

/// 1 つの実行か、その中の Map の子の 1 つの、ログの書き手。
#[derive(Clone)]
pub struct Log {
    /// 出さないなら `None`。
    place: Option<Place>,
}

#[derive(Clone)]
struct Place {
    /// `<ステートマシン名>:<実行名>`。空白も引用符も入らない（`arn::has_forbidden_name_char`）。
    execution: String,
    /// `<Map のステート名>[<要素の番号>]`。入れ子なら外側から `/` でつなぐ。Map の子でなければ空。
    child: String,
}

impl Log {
    pub fn new(enabled: bool, execution_arn: &str) -> Self {
        let place = enabled.then(|| Place {
            execution: execution_arn
                .splitn(7, ':')
                .last()
                .unwrap_or_default()
                .to_string(),
            child: String::new(),
        });
        Self { place }
    }

    /// Map の `index` 番目の子の書き手。
    pub(super) fn child(&self, map: &str, index: usize) -> Self {
        let place = self.place.as_ref().map(|place| {
            let separator = if place.child.is_empty() { "" } else { "/" };
            Place {
                execution: place.execution.clone(),
                child: format!("{}{separator}{map}[{index}]", place.child),
            }
        });
        Self { place }
    }

    /// `fields` は、出さないときは呼ばない。
    pub(super) fn write(&self, event: &str, fields: impl FnOnce(&mut Line)) {
        if let Some(line) = self.line(event, fields) {
            line.write();
        }
    }

    /// 実行の終わりの行。`cause` は `status` の中のものではなく、ログに出す形を渡す。
    pub fn ended(&self, status: &Status, cause: Option<&str>) -> Option<Line> {
        let (event, error) = match status {
            Status::Running => return None,
            Status::Succeeded { .. } => ("ExecutionSucceeded", None),
            Status::TimedOut { .. } => ("ExecutionTimedOut", None),
            Status::Failed { error, .. } => ("ExecutionFailed", error.as_deref()),
            Status::Aborted { error, .. } => ("ExecutionAborted", error.as_deref()),
        };
        self.line(event, |line| line.error(error, cause))
    }

    fn line(&self, event: &str, fields: impl FnOnce(&mut Line)) -> Option<Line> {
        let place = self.place.as_ref()?;
        let mut line = Line(format!("{} {event}", iso8601(now_millis())));
        line.plain("execution", &place.execution);
        if !place.child.is_empty() {
            line.text("child", &place.child);
        }
        fields(&mut line);
        Some(line)
    }
}

/// 組み立て中の 1 行。
pub struct Line(String);

impl Line {
    /// 空白や引用符の入らない値。
    pub(super) fn plain(&mut self, key: &str, value: impl Display) {
        let _ = write!(self.0, " {key}={value}");
    }

    /// 何が入るか分からない文字列。JSON の文字列にするので、改行や制御文字があっても 1 行のまま。
    pub(super) fn text(&mut self, key: &str, value: &str) {
        self.plain(key, Value::from(value));
    }

    pub(super) fn error(&mut self, error: Option<&str>, cause: Option<&str>) {
        for (key, value) in [("error", error), ("cause", cause)] {
            if let Some(value) = value {
                self.text(key, value);
            }
        }
    }

    pub(super) fn failure(&mut self, failure: &Failure) {
        let cause = failure.cause.as_ref().map(|cause| cause.logged());
        self.error(Some(&failure.error), cause);
    }

    /// ほかの行と混ざらないように 1 回で書く。書けなくても実行には影響させない（`eprintln!` は panic する）。
    pub fn write(mut self) {
        self.0.push('\n');
        let _ = std::io::stderr().lock().write_all(self.0.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARN: &str = "arn:aws:states:us-east-1:123456789012:execution:orders:run-1";

    /// 時刻を除いた 1 行。
    fn line(log: &Log, fields: impl FnOnce(&mut Line)) -> String {
        let Line(line) = log.line("Event", fields).unwrap();
        line.split_once(' ').unwrap().1.to_string()
    }

    #[test]
    fn 改行や引用符が入っても_1_行のまま() {
        let log = Log::new(true, ARN).child("A \"b\"", 2).child("C\n", 0);
        assert_eq!(
            line(&log, |line| line.error(None, Some("x\r\n\u{1b}[31m\"y\""))),
            r#"Event execution=orders:run-1 child="A \"b\"[2]/C\n[0]" cause="x\r\n\u001b[31m\"y\"""#
        );
    }

    #[test]
    fn 出さない設定なら組み立てもしない() {
        let log = Log::new(false, ARN).child("A", 0);
        log.write("Event", |_| panic!("呼ばれない"));
        assert!(log.ended(&Status::TimedOut { stop_ms: 0 }, None).is_none());
    }
}
