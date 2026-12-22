//! 実行を失敗させる理由の型。ステートの失敗（`Failure`）、エンジンが作る `States.Runtime`（`RuntimeError`）、その 2 つを
//! 運ぶ `Halt`、実行が失敗で終わる理由（`Terminal`）。

use serde_json::{Value, json};

use crate::asl::reason::Reason;

use super::retry::TIMEOUT;

/// ステートの失敗（`Error` と `Cause`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub error: String,
    /// `None` は、Task の時間切れと、INLINE の Map の子の `Cause` の無い Fail。
    pub cause: Option<Reason>,
}

impl Failure {
    pub fn new(error: &str, cause: &str) -> Self {
        Self::with_cause(error, cause.to_string())
    }

    pub fn with_cause(error: &str, cause: impl Into<Reason>) -> Self {
        Self {
            error: error.to_string(),
            cause: Some(cause.into()),
        }
    }

    /// Catch が ResultPath に渡すエラーの object。`cause` が無ければ、Task の時間切れは空文字列、Fail は `null`。
    /// `Error` の無い Fail（`error` が空）も `null`（どちらも 2026-12-22 実測。Fail は Parallel の Catch で測った）。
    pub(super) fn to_output(&self) -> Value {
        let error = Some(&self.error).filter(|error| !error.is_empty());
        let cause = match &self.cause {
            None if self.error == TIMEOUT => Some(""),
            cause => cause.as_ref().map(Reason::text),
        };
        json!({ "Error": error, "Cause": cause })
    }
}

pub(super) const RUNTIME: &str = "States.Runtime";

/// エンジンが作る `States.Runtime`。中身は、前置きを付ける前の `Cause`。Retry・Catch では拾えず、実行ごと失敗させる（ASL の仕様）。
///
/// `Failure` と型を分けて、Fail の `Error` や関数の `errorType` が同じ名前を名乗ったものと区別する（そちらに前置きは付けない）。
pub(super) struct RuntimeError(pub(super) Reason);

/// ステートが実行を失敗させる理由。`walk` が `Terminal` に変える。
pub(super) enum Halt {
    Runtime(RuntimeError),
    Failed(Terminal),
}

impl Halt {
    /// `States.Runtime` の `Cause` に、ステートの名前と、入ったイベントの `id` の前置きを付ける（2026-12-22 実測）。
    ///
    /// 実測で付いたのは InputPath・OutputPath・Parameters・Choice・SecondsPath・ErrorPath・CausePath のエラー、付かなかったのは
    /// Map の ItemsPath のエラー（ここを通さない）。ResultSelector・ResultPath（Catch のものも）・ItemSelector・文字列でない
    /// FunctionName は未実測で、付く方とみなした。
    ///
    /// `entered` は、履歴の無い DISTRIBUTED の Map の子では `None`。本物の番号が分からないので、番号の部分ごと省く（ログにだけ出る）。
    pub(super) fn locate(self, name: &str, entered: Option<u64>) -> Terminal {
        match self {
            Self::Failed(terminal) => terminal,
            Self::Runtime(RuntimeError(cause)) => {
                let entered = entered
                    .map(|id| format!(" (entered at the event id #{id})"))
                    .unwrap_or_default();
                Terminal::Failed {
                    error: Some(RUNTIME.into()),
                    cause: Some(cause.prefixed(&format!(
                        "An error occurred while executing the state '{name}'{entered}. "
                    ))),
                }
            }
        }
    }
}

impl From<RuntimeError> for Halt {
    fn from(error: RuntimeError) -> Self {
        Self::Runtime(error)
    }
}

impl From<Failure> for Halt {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure.into())
    }
}

/// 実行が失敗で終わる理由。Fail ステートは Error / Cause を省略できる。
pub(super) enum Terminal {
    Failed {
        error: Option<String>,
        cause: Option<Reason>,
    },
}

impl From<Failure> for Terminal {
    fn from(failure: Failure) -> Self {
        Terminal::Failed {
            error: Some(failure.error),
            cause: failure.cause,
        }
    }
}
