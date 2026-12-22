//! Retry・Catch。Task と、ほかに Retry・Catch を持てるステートが共用する。

use serde_json::Value;

use crate::asl::definition::State;
use crate::asl::task::{Catcher, Retrier};

use super::log::Log;
use super::{Failure, Halt, RUNTIME, Run, apply_result_path};

pub(super) const TIMEOUT: &str = "States.Timeout";

/// Retry・Catch を持てるステートの結果。
pub(super) enum Outcome {
    Done(Value),
    /// Catch の遷移先に渡す値と、その遷移先。
    Caught(Value, String),
}

impl Outcome {
    /// ステートの出力と、次のステート。
    pub(super) fn transition(self, state: &State) -> (Value, Option<String>) {
        match self {
            Self::Done(output) => (output, state.next.clone()),
            // Catch の遷移先には OutputPath を掛けない（ASL の仕様の読み。本物では未実測）。
            Self::Caught(merged, next) => (merged, Some(next)),
        }
    }
}

/// 1 つのステートの中での、再試行の数え方。
pub(super) struct Retries<'a> {
    retriers: &'a [Retrier],
    attempts: Vec<u64>,
    /// これまでに再試行した回数（`$$.State.RetryCount`）。
    pub(super) count: u64,
}

impl<'a> Retries<'a> {
    pub(super) fn new(retriers: &'a [Retrier]) -> Self {
        Self {
            retriers,
            attempts: vec![0; retriers.len()],
            count: 0,
        }
    }

    /// 再試行するなら、間隔だけ待って `true` を返す。
    pub(super) async fn wait(
        &mut self,
        run: &Run<'_>,
        log: &Log,
        name: &str,
        failure: &Failure,
    ) -> bool {
        match retry_delay(self.retriers, &mut self.attempts, &failure.error) {
            Some(seconds) => {
                self.count += 1;
                log.write("Retrying", |line| {
                    line.text("state", name);
                    line.plain("retry", self.count);
                    let delay = (seconds * run.wait_time_scale * 1000.0).round() / 1000.0;
                    // `Debug` なら、とても大きい数を指数で書く。
                    line.plain("delay_seconds", format_args!("{delay:?}"));
                    line.text("error", &failure.error);
                });
                run.sleep(seconds).await;
                true
            }
            None => false,
        }
    }
}

/// 再試行し終えた失敗を Catch に渡す。拾うものが無ければ、そのまま失敗する。
pub(super) fn catch(
    catchers: &[Catcher],
    failure: Failure,
    input: &Value,
    log: &Log,
    name: &str,
) -> Result<Outcome, Halt> {
    match find_catcher(catchers, &failure.error) {
        Some(catcher) => {
            let merged =
                apply_result_path(&catcher.result_path, input.clone(), failure.to_output())?;
            log.write("Caught", |line| {
                line.text("state", name);
                line.text("next", &catcher.next);
                line.text("error", &failure.error);
            });
            Ok(Outcome::Caught(merged, catcher.next.clone()))
        }
        None => Err(failure.into()),
    }
}

/// 次の再試行までの秒数（倍率を掛ける前）。再試行しないなら `None`。最初に一致した Retrier だけを見る（ASL の仕様）。
fn retry_delay(retriers: &[Retrier], attempts: &mut [u64], error: &str) -> Option<f64> {
    let index = retriers
        .iter()
        .position(|retrier| matches_any(&retrier.error_equals, error))?;
    let retrier = &retriers[index];
    let count = attempts[index];
    if count >= retrier.max_attempts {
        return None;
    }
    attempts[index] += 1;
    // 累乗はあふれて無限大になりうる。0 秒に掛けて NaN にならないよう、有限にとどめる。
    let backoff = retrier.backoff_rate.powi(count as i32).min(f64::MAX);
    let mut seconds = retrier.interval_seconds as f64 * backoff;
    if let Some(max) = retrier.max_delay_seconds {
        seconds = seconds.min(max as f64);
    }
    Some(seconds)
}

fn find_catcher<'a>(catchers: &'a [Catcher], error: &str) -> Option<&'a Catcher> {
    catchers
        .iter()
        .find(|catcher| matches_any(&catcher.error_equals, error))
}

/// `States.ALL` は States.Runtime 以外のすべて、`States.TaskFailed` は States.Timeout 以外のすべてに一致する。
fn matches_any(names: &[String], error: &str) -> bool {
    names.iter().any(|name| match name.as_str() {
        "States.ALL" => error != RUNTIME,
        "States.TaskFailed" => error != RUNTIME && error != TIMEOUT,
        other => other == error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retrier(
        errors: &[&str],
        interval: u64,
        max: u64,
        rate: f64,
        max_delay: Option<u64>,
    ) -> Retrier {
        Retrier {
            error_equals: errors.iter().map(|e| e.to_string()).collect(),
            interval_seconds: interval,
            max_attempts: max,
            backoff_rate: rate,
            max_delay_seconds: max_delay,
        }
    }

    #[test]
    fn 再試行の間隔は倍率で伸び_上限で止まる() {
        let retriers = [retrier(&["Lambda.ServiceException"], 2, 3, 2.0, Some(5))];
        let mut attempts = [0];
        let delays: Vec<_> =
            std::iter::from_fn(|| retry_delay(&retriers, &mut attempts, "Lambda.ServiceException"))
                .collect();
        assert_eq!(delays, [2.0, 4.0, 5.0]);
    }

    #[test]
    fn 累乗があふれても間隔は数のまま() {
        for (interval, max_delay, expected) in
            [(0, None, 0.0), (1, None, f64::MAX), (1, Some(5), 5.0)]
        {
            let retriers = [retrier(&["A"], interval, u64::MAX, 1e10, max_delay)];
            assert_eq!(retry_delay(&retriers, &mut [100], "A"), Some(expected));
        }
    }

    #[test]
    fn 最初に一致した_retrier_だけを数える() {
        let retriers = [
            retrier(&["A"], 1, 0, 2.0, None),
            retrier(&["States.ALL"], 1, 5, 2.0, None),
        ];
        let mut attempts = [0, 0];
        assert_eq!(retry_delay(&retriers, &mut attempts, "A"), None);
        assert!(retry_delay(&retriers, &mut attempts, "B").is_some());
    }

    #[test]
    fn states_all_と_task_failed_の一致の範囲() {
        let all = ["States.ALL".to_string()];
        let task_failed = ["States.TaskFailed".to_string()];
        assert!(matches_any(&all, "Lambda.ServiceException"));
        assert!(matches_any(&all, TIMEOUT));
        assert!(!matches_any(&all, RUNTIME));
        assert!(matches_any(&task_failed, "Boom"));
        assert!(!matches_any(&task_failed, TIMEOUT));
    }
}
