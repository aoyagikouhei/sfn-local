//! コンテキストオブジェクト（`$$`）。

use serde_json::{Value, json};
use uuid::Uuid;

use crate::arn::{execution_arn, map_run_arn};
use crate::store::{Execution, StateMachine};
use crate::time::{iso8601, now_millis};

/// コンテキストオブジェクトのうち、1 つの実行の中で変わらないもの。
pub(super) struct Context<'a> {
    state_machine: &'a StateMachine,
    /// DISTRIBUTED の Map の子では、ステートマシンの ARN に `/<Label>` が付く。
    state_machine_id: String,
    arn: String,
    name: String,
    input: Value,
    start_ms: i64,
}

impl<'a> Context<'a> {
    pub(super) fn new(
        state_machine: &'a StateMachine,
        execution: &Execution,
        input: Value,
    ) -> Self {
        Self {
            state_machine,
            state_machine_id: state_machine.arn.clone(),
            arn: execution.arn.clone(),
            name: execution.name.clone(),
            input,
            start_ms: execution.start_ms,
        }
    }

    /// DISTRIBUTED の Map の、いま始まる子の実行（2026-12-22 実測）。
    /// 入れ子の Map で `/<Label>` がどう付くかは未実測で、いちばん内側の `Label` だけを付ける。
    pub(super) fn child(&self, label: &str, input: Value) -> Self {
        let state_machine_id = format!("{}/{label}", self.state_machine.arn);
        let name = Uuid::new_v4().to_string();
        Self {
            state_machine: self.state_machine,
            arn: execution_arn(&state_machine_id, &name),
            state_machine_id,
            name,
            input,
            start_ms: now_millis(),
        }
    }

    /// いま始まる Map Run の ARN。
    pub(super) fn map_run_arn(&self, label: &str) -> String {
        map_run_arn(&self.state_machine.arn, label, &Uuid::new_v4().to_string())
    }

    /// リージョン（ARN の 4 つ目の区分）。
    pub(super) fn region(&self) -> &str {
        self.state_machine.arn.split(':').nth(3).unwrap_or_default()
    }

    /// キーの順は本物に合わせる（2026-12-22 実測）。`$$` を丸ごと書いた出力と、`$$` のパスが無いときの `cause` に出る。
    pub(super) fn object(&self, state_name: &str, entered_ms: i64, retry_count: u64) -> Value {
        json!({
            "Execution": {
                "Id": self.arn,
                "Input": self.input,
                "StartTime": iso8601(self.start_ms),
                "Name": self.name,
                "RoleArn": self.state_machine.role_arn,
            },
            "StateMachine": {
                "Id": self.state_machine_id,
                "Name": self.state_machine.name,
            },
            "State": {
                "Name": state_name,
                "EnteredTime": iso8601(entered_ms),
                "RetryCount": retry_count,
            },
        })
    }
}
