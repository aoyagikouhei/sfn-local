//! モデル制約（引数の形）の検査。違反を全部集めて、1 つの `ValidationException` にする。
//! 検査は ARN の形や有無より先（2026-12-22 実測）。並びは呼んだ順になる。

use crate::error::{ApiError, constraint};

const ARN_MAX_CHARS: usize = 256;

#[derive(Default)]
pub struct Violations(Vec<String>);

impl Violations {
    pub fn not_empty(&mut self, field: &str, value: Option<&str>) {
        if value == Some("") {
            self.add(
                field,
                "",
                "Member must have length greater than or equal to 1",
            );
        }
    }

    /// ARN の長さ（1〜256 文字。上限は実行の ARN で実測）。中身の形は `arn::check_arn` で見る。
    pub fn arn(&mut self, field: &str, value: Option<&str>) {
        self.not_empty(field, value);
        if let Some(value) = value
            && value.chars().count() > ARN_MAX_CHARS
        {
            self.add(
                field,
                value,
                "Member must have length less than or equal to 256",
            );
        }
    }

    /// 必須の ARN。無ければ違反を足し、空文字列を返す（`into_result` が必ず失敗するので、使われない）。
    pub fn required_arn(&mut self, field: &str, value: Option<String>) -> String {
        match &value {
            Some(value) => self.arn(field, Some(value)),
            None => self.0.push(format!(
                "Value null at '{field}' failed to satisfy constraint: Member must not be null"
            )),
        }
        value.unwrap_or_default()
    }

    /// 長さの上限。値は文言に出ない（StopExecution の `error` と `cause` で実測）。ASCII でだけ測っていて、
    /// ほかの文字を文字数で数えるかは未実測（名前の長さは文字数だった）。
    pub fn max_chars(&mut self, field: &str, value: Option<&str>, max: usize) {
        if value.is_some_and(|value| value.chars().count() > max) {
            let text = format!("Member must have length less than or equal to {max}");
            self.0.push(constraint(None, field, &text));
        }
    }

    pub fn range(&mut self, field: &str, value: Option<i64>, min: i64, max: i64) {
        let Some(value) = value else { return };
        let text = if value < min {
            format!("Member must have value greater than or equal to {min}")
        } else if value > max {
            format!("Member must have value less than or equal to {max}")
        } else {
            return;
        };
        self.add(field, &value.to_string(), &text);
    }

    pub fn one_of(&mut self, field: &str, value: Option<&str>, allowed: &[&str]) {
        if let Some(value) = value
            && !allowed.contains(&value)
        {
            let text = format!(
                "Member must satisfy enum value set: [{}]",
                allowed.join(", ")
            );
            self.add(field, value, &text);
        }
    }

    pub fn into_result(self) -> Result<(), ApiError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(ApiError::validation(&self.0))
        }
    }

    fn add(&mut self, field: &str, value: &str, text: &str) {
        self.0.push(constraint(Some(value), field, text));
    }
}
