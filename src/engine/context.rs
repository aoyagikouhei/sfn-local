//! コンテキストオブジェクト（`$$`）。

use serde_json::{Value, json};

use crate::store::{Execution, StateMachine};
use crate::time::iso8601;

/// コンテキストオブジェクトのうち、1 つの実行の中で変わらないもの。
pub(super) struct Context<'a> {
    state_machine: &'a StateMachine,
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
            arn: execution.arn.clone(),
            name: execution.name.clone(),
            input,
            start_ms: execution.start_ms,
        }
    }

    pub(super) fn object(&self, state_name: &str, entered_ms: i64, retry_count: u64) -> Value {
        json!({
            "Execution": {
                "Id": self.arn,
                "Input": self.input,
                "Name": self.name,
                "RoleArn": self.state_machine.role_arn,
                "StartTime": iso8601(self.start_ms),
            },
            "StateMachine": {
                "Id": self.state_machine.arn,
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
