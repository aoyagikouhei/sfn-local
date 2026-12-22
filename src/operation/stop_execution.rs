//! StopExecution。

use axum::response::Response;
use serde::Serialize;

use crate::arn::check_execution_arn;
use crate::constraint::Violations;
use crate::engine::log::Log;
use crate::error::ApiError;
use crate::handler::App;
use crate::request::Fields;
use crate::response::ok;
use crate::store::Status;
use crate::time::{self, now_millis};

/// `error` と `cause` の長さの上限（2026-12-22 実測）。
const ERROR_MAX_CHARS: usize = 256;
const CAUSE_MAX_CHARS: usize = 32_768;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StopExecutionResponse {
    #[serde(serialize_with = "time::epoch_seconds")]
    stop_date: i64,
}

pub(crate) async fn stop_execution(app: &App, body: &[u8]) -> Response {
    match stop(app, body).await {
        Ok(response) => ok(&response),
        Err(e) => e.into_response(),
    }
}

/// 検証の順は実測どおり（2026-12-22）: 引数の形 → ARN の形 → 実行の有無。`error` と `cause` の両方が長すぎるときの
/// 並びと、型の誤りをほかの誤りと組み合わせた順は未実測。
async fn stop(app: &App, body: &[u8]) -> Result<StopExecutionResponse, ApiError> {
    let mut fields = Fields::read(body)?;
    let arn = fields.string("executionArn")?;
    let error = fields.string("error")?;
    let cause = fields.string("cause")?;

    let mut violations = Violations::default();
    let arn = violations.required_arn("executionArn", arn);
    violations.max_chars("error", error.as_deref(), ERROR_MAX_CHARS);
    violations.max_chars("cause", cause.as_deref(), CAUSE_MAX_CHARS);
    violations.into_result()?;
    check_execution_arn(&arn, &app.config.region, &app.config.account_id)?;

    // 終わった実行はエラーにならず、元の stopDate を返す（2026-12-22 実測。TIMED_OUT では未実測）。
    let status = Status::Aborted {
        stop_ms: now_millis(),
        error,
        cause: cause.clone(),
    };
    let line = Log::new(app.config.log, &arn).ended(&status, cause.as_deref());
    let ended = app
        .store
        .finish(&arn, status)
        .ok_or_else(|| ApiError::execution_does_not_exist(&arn))?;
    // 打ち切りを待つ前に書く（待つ間にクライアントが切れると、ここは捨てられる）。
    if let (Some(line), true) = (line, ended.now) {
        line.write();
    }
    // 状態を先に決めてから打ち切る。逆にすると、待つ間にクライアントが切れてここが捨てられたとき、
    // 動くものの無い実行が RUNNING のまま残る。
    app.executions.stop(&arn).await;
    Ok(StopExecutionResponse {
        stop_date: ended.stop_ms,
    })
}
