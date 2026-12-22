//! awsJson1.0 のリクエスト本文の解釈。
//!
//! 入口は 2 つある。[`Fields`] は 2026-12-22 に実測した型の誤りの形を返す。[`parse`] はそれより前からの
//! オペレーション用で、下の形のまま（そのオペレーションの型の誤りを本物で測っていないため）。
//!
//! 読めない JSON・object でない本文・型違いは `SerializationException`、必須の項目の欠落は
//! モデル制約の違反（`ValidationException`）にする。Step Functions では未実測で、Athena（同じ枠組み）で
//! 実測した形に倣った。`null` の項目は無いものとして扱う（Athena で実測）。未知の項目は無視する
//! （SDK が `traceHeader` などを足してくる）。

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::ApiError;

pub fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body) else {
        return Err(ApiError::serialization());
    };
    let value = Value::Object(map.into_iter().filter(|(_, v)| !v.is_null()).collect());

    serde_json::from_value(value).map_err(|e| {
        let text = e.to_string();
        match missing_field(&text) {
            Some(field) => ApiError::validation(&[format!(
                "Value null at '{field}' failed to satisfy constraint: Member must not be null"
            )]),
            None => ApiError::serialization(),
        }
    })
}

/// 本文の項目を型つきで 1 つずつ取り出す。型の誤りは実測した `SerializationException` になる（2026-12-22）。
/// `null` は無いものとして扱い、必須かどうかは見ない。
pub struct Fields(Map<String, Value>);

impl Fields {
    /// 本文が JSON の object でないときの形は未実測で、`parse` と同じにする。
    pub fn read(body: &[u8]) -> Result<Self, ApiError> {
        match serde_json::from_slice(body) {
            Ok(Value::Object(map)) => Ok(Self(map)),
            _ => Err(ApiError::serialization()),
        }
    }

    pub fn string(&mut self, name: &str) -> Result<Option<String>, ApiError> {
        match self.0.remove(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value)),
            Some(Value::Number(_)) => Err(ApiError::wrong_type(Some(
                "NUMBER_VALUE can not be converted to a String",
            ))),
            // ほかの型の文言は未実測。
            Some(_) => Err(ApiError::wrong_type(None)),
        }
    }

    /// 小数は切り捨てる（`1.5` が `1` になる。GetExecutionHistory で実測）。
    pub fn integer(&mut self, name: &str) -> Result<Option<i64>, ApiError> {
        match self.0.remove(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(value)) => Ok(value
                .as_i64()
                .or_else(|| value.as_f64().map(|value| value as i64))),
            Some(Value::String(_)) => Err(ApiError::wrong_type(Some(
                "STRING_VALUE can not be converted to an Integer",
            ))),
            // ほかの型の文言は未実測。
            Some(_) => Err(ApiError::wrong_type(None)),
        }
    }

    /// `"true"` のような文字列も受け付ける（GetExecutionHistory で実測。`"false"` は未実測で、同じに扱う）。
    pub fn boolean(&mut self, name: &str) -> Result<Option<bool>, ApiError> {
        match self.0.remove(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(value)),
            // ほかの文字列とほかの型の文言は未実測。
            Some(Value::String(value)) => {
                let value = value.parse().map_err(|_| ApiError::wrong_type(None))?;
                Ok(Some(value))
            }
            Some(_) => Err(ApiError::wrong_type(None)),
        }
    }
}

/// serde の `missing field `name`` から項目名を取り出す。
fn missing_field(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("missing field `")?;
    rest.split('`').next()
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        state_machine_arn: String,
        #[allow(dead_code)]
        name: Option<String>,
    }

    #[test]
    fn 必須の項目が無ければ_validation_exception() {
        let error = parse::<Request>(br#"{"name":"a"}"#).unwrap_err();
        assert_eq!(
            error,
            ApiError::validation(&["Value null at 'stateMachineArn' failed to satisfy constraint: Member must not be null".into()])
        );
    }

    #[test]
    fn null_の項目は無いものとして扱う() {
        let request = parse::<Request>(br#"{"stateMachineArn":"x","name":null}"#).unwrap();
        assert_eq!(request.state_machine_arn, "x");
        assert!(parse::<Request>(br#"{"stateMachineArn":null}"#).is_err());
    }

    #[test]
    fn 読めない本文と型違いは_serialization_exception() {
        for body in [&b"{"[..], b"[]", b"1", br#"{"stateMachineArn":1}"#] {
            assert_eq!(
                parse::<Request>(body).unwrap_err(),
                ApiError::serialization()
            );
        }
    }
}
