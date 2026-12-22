//! ListExecutions。

use axum::response::Response;
use serde::Serialize;

use crate::arn::{STATE_MACHINE_TYPE, check_arn, without_version};
use crate::constraint::Violations;
use crate::error::ApiError;
use crate::handler::App;
use crate::request::Fields;
use crate::response::ok;
use crate::store::{Execution, StateMachine};
use crate::time;

/// 並びは本物の文言のとおり（2026-12-22 実測）。
const STATUSES: [&str; 6] = [
    "SUCCEEDED",
    "TIMED_OUT",
    "PENDING_REDRIVE",
    "ABORTED",
    "FAILED",
    "RUNNING",
];
const MAX_RESULTS_LIMIT: i64 = 1000;
/// `maxResults` を省いたときと 0 のときの件数。AWS のドキュメントの値で、未実測
/// （実測したのは、0 が省いたときと同じで、5 件なら全部返ることだけ）。
const DEFAULT_MAX_RESULTS: usize = 100;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ListExecutionsResponse {
    executions: Vec<ExecutionListItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_token: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExecutionListItem {
    execution_arn: String,
    state_machine_arn: String,
    name: String,
    status: &'static str,
    /// redrive は無いので、いつも 0。
    redrive_count: u32,
    #[serde(serialize_with = "time::epoch_seconds")]
    start_date: i64,
    /// RUNNING では無い。
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "time::epoch_seconds_opt"
    )]
    stop_date: Option<i64>,
}

impl From<&Execution> for ExecutionListItem {
    fn from(execution: &Execution) -> Self {
        Self {
            execution_arn: execution.arn.clone(),
            state_machine_arn: execution.state_machine_arn.clone(),
            name: execution.name.clone(),
            status: execution.status.name(),
            redrive_count: 0,
            start_date: execution.start_ms,
            stop_date: execution.status.stop_ms(),
        }
    }
}

pub(crate) fn list_executions(app: &App, body: &[u8]) -> Response {
    match list(app, body) {
        Ok(response) => ok(&response),
        Err(e) => e.into_response(),
    }
}

/// 検証の順は実測どおり（2026-12-22）: 引数の形 → ARN の形 → ステートマシンの有無 → `nextToken` の中身。
/// 型の誤りをほかの誤りと組み合わせた順と、EXPRESS の誤りと `nextToken` の順は未実測。
fn list(app: &App, body: &[u8]) -> Result<ListExecutionsResponse, ApiError> {
    let mut fields = Fields::read(body)?;
    let state_machine_arn = fields.string("stateMachineArn")?;
    let status = fields.string("statusFilter")?;
    let max_results = fields.integer("maxResults")?;
    let next_token = fields.string("nextToken")?;
    let map_run_arn = fields.string("mapRunArn")?;
    let redrive_filter = fields.string("redriveFilter")?;

    let mut violations = Violations::default();
    violations.arn("stateMachineArn", state_machine_arn.as_deref());
    violations.one_of("statusFilter", status.as_deref(), &STATUSES);
    violations.range("maxResults", max_results, 0, MAX_RESULTS_LIMIT);
    violations.not_empty("nextToken", next_token.as_deref());
    violations.into_result()?;

    // ここから下の `ValidationException` には件数が付かない（2026-12-22 実測）。3 つの間の順は未実測。
    let arn = match (state_machine_arn, map_run_arn) {
        (Some(arn), None) => arn,
        // Map Run は API から見えないので、どれも無い Map Run として断る（無い Map Run の応答は 2026-12-22 実測）。
        // 本物が ARN の形をどう見るかは未実測で、中身は見ない。
        (None, Some(map_run_arn)) => return Err(ApiError::resource_not_found(&map_run_arn)),
        _ => {
            return Err(ApiError::plain_validation(
                "Must provide a StateMachine ARN or MapRun ARN",
            ));
        }
    };
    if redrive_filter.is_some() {
        return Err(ApiError::plain_validation(
            "RedriveFilter cannot be applied to ListExecutions call with StateMachine ARN",
        ));
    }
    if status.as_deref() == Some("PENDING_REDRIVE") {
        return Err(ApiError::plain_validation(
            "StatusFilter of PENDING_REDRIVE cannot be applied to ListExecutions call with StateMachine ARN",
        ));
    }

    check_arn(&arn, STATE_MACHINE_TYPE)?;
    let state_machine =
        find(app, &arn).ok_or_else(|| ApiError::state_machine_does_not_exist(&arn))?;
    if state_machine.kind == "EXPRESS" {
        return Err(ApiError::state_machine_type_not_supported());
    }
    // 返した最後の実行の位置。位置は全部の実行で 1 本なので、`statusFilter` やステートマシンを変えて使っても
    // エラーにならない（2026-12-22 実測）。
    let before = match next_token {
        Some(token) => Some(token.parse().map_err(|_| ApiError::invalid_token())?),
        None => None,
    };

    let limit = match max_results {
        None | Some(0) => DEFAULT_MAX_RESULTS,
        Some(n) => n as usize,
    };
    // 絞ってから切る。本物が切ってから絞るのかは、2026-12-22 の実測では決められなかった（未実測）。
    let (executions, next) = app.store.executions(
        before,
        limit,
        |execution| {
            execution.state_machine_arn == arn
                && status
                    .as_deref()
                    .is_none_or(|status| status == execution.status.name())
        },
        |execution| ExecutionListItem::from(execution),
    );
    Ok(ListExecutionsResponse {
        executions,
        next_token: next.map(|position| position.to_string()),
    })
}

/// 無い版の付いた ARN は、元のステートマシンがあればエラーにならず、一覧は空になる（2026-12-22 実測）。
/// sfn-local に版は無いので、どの版もこれに当たる。
fn find(app: &App, arn: &str) -> Option<StateMachine> {
    app.store
        .state_machine(arn)
        .or_else(|| app.store.state_machine(without_version(arn)?))
}
