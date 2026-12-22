//! GetExecutionHistory。

use axum::response::Response;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::arn::check_execution_arn;
use crate::constraint::Violations;
use crate::error::ApiError;
use crate::handler::App;
use crate::history::Event;
use crate::request::Fields;
use crate::response::ok;
use crate::time;

const MAX_RESULTS_LIMIT: i64 = 1000;
/// `maxResults` を省いたときと 0 のときの件数。AWS のドキュメントの値で、未実測
/// （実測したのは、0 が省いたときと同じで、10 件なら全部返ることだけ）。
const DEFAULT_MAX_RESULTS: usize = 100;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GetExecutionHistoryResponse {
    events: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_token: Option<String>,
}

pub(crate) fn get_execution_history(app: &App, body: &[u8]) -> Response {
    match get(app, body) {
        Ok(response) => ok(&response),
        Err(e) => e.into_response(),
    }
}

/// 検証の順は実測どおり（2026-12-22）: 引数の形 → ARN の形 → 実行の有無 → `nextToken` の中身。
/// 型の誤りをほかの誤りと組み合わせた順と、モデル制約の違反が 2 つ以上あるときの並びは未実測。
fn get(app: &App, body: &[u8]) -> Result<GetExecutionHistoryResponse, ApiError> {
    let mut fields = Fields::read(body)?;
    let arn = fields.string("executionArn")?;
    let max_results = fields.integer("maxResults")?;
    let reverse = fields.boolean("reverseOrder")?.unwrap_or(false);
    let next_token = fields.string("nextToken")?;
    let include_data = fields.boolean("includeExecutionData")?.unwrap_or(true);

    let mut violations = Violations::default();
    let arn = violations.required_arn("executionArn", arn);
    violations.range("maxResults", max_results, 0, MAX_RESULTS_LIMIT);
    violations.not_empty("nextToken", next_token.as_deref());
    violations.into_result()?;
    check_execution_arn(&arn, &app.config.region, &app.config.account_id)?;

    let limit = match max_results {
        None | Some(0) => DEFAULT_MAX_RESULTS,
        Some(n) => n as usize,
    };
    // 写すのは要るページだけにする（履歴は長くなりうる）。
    app.store
        .history(&arn, |events| {
            // 次に返すイベントの `id`。走っている間にイベントが増えても、続きの位置は変わらない。
            let from = match &next_token {
                Some(token) => read_token(token, reverse, &arn, events.len())?,
                None if reverse => events.len(),
                None => 1,
            };
            let page: Vec<&Event> = if reverse {
                events[..from].iter().rev().take(limit).collect()
            } else {
                events[from - 1..].iter().take(limit).collect()
            };
            let next = match page.last() {
                Some(last) if reverse => (last.id > 1).then(|| last.id - 1),
                Some(last) => (last.id < events.len() as u64).then(|| last.id + 1),
                None => None,
            };
            Ok(GetExecutionHistoryResponse {
                next_token: next.map(|id| token(reverse, id, &arn)),
                events: page
                    .into_iter()
                    .map(|event| render(event, include_data))
                    .collect(),
            })
        })
        .ok_or_else(|| ApiError::execution_does_not_exist(&arn))?
}

/// `nextToken` は、同じ実行に同じ向きでしか使えない（2026-12-22 実測）。どちらも中に書いておく。
fn token(reverse: bool, id: u64, arn: &str) -> String {
    let direction = if reverse { "reverse" } else { "forward" };
    format!("{direction}:{id}:{arn}")
}

fn read_token(text: &str, reverse: bool, arn: &str, count: usize) -> Result<usize, ApiError> {
    text.split(':')
        .nth(1)
        .and_then(|id| id.parse().ok())
        .filter(|id| (1..=count as u64).contains(id) && token(reverse, *id, arn) == text)
        .map(|id| id as usize)
        .ok_or_else(ApiError::invalid_history_token)
}

/// `include_data` が偽なら、`input` と `output` をその `…Details` ごと落とす。`parameters`・`error`・`cause` は残る。
fn render(event: &Event, include_data: bool) -> Value {
    let mut rendered = json!({
        "__type": "com.amazonaws.swf.base.model#HistoryEvent",
        "id": event.id,
        "previousEventId": event.previous_id,
        "timestamp": time::seconds(event.at_ms),
        "type": event.body.kind,
    });
    if let Some(details) = &event.body.details {
        let mut shown = Map::new();
        for (key, value) in details {
            let is_data = key == "input" || key == "output";
            if is_data && !include_data {
                continue;
            }
            shown.insert(key.clone(), value.clone());
            if is_data {
                // sfn-local は切り詰めない。本物が切り詰める大きさは未実測。
                shown.insert(format!("{key}Details"), json!({ "truncated": false }));
            }
        }
        rendered[event.body.details_key()] = shown.into();
    }
    rendered
}
