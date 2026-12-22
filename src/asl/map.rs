//! Map ステートの定義の読み込みと、要素の取り出し。対応するのは DISTRIBUTED で STANDARD の子だけ。

use serde_json::{Map, Value, json};

use super::definition::{Flow, parse_flow};
use super::fields::{
    optional_str, optional_u64, prefix, required_str, result_path, schema, template, unsupported,
};
use super::path::Path;
use super::task::{Catcher, Retrier, catchers, retriers};

#[derive(Debug, Clone)]
pub struct MapState {
    items_path: Path,
    pub item_selector: Option<Value>,
    /// 同時に動く子の数の上限。`None` は上限なし（本物は 10,000）。
    pub max_concurrency: Option<usize>,
    /// 子の実行がたどるステート。
    pub processor: Flow,
    pub result_selector: Option<Value>,
    pub result_path: Option<Path>,
    pub retry: Vec<Retrier>,
    pub catch: Vec<Catcher>,
}

/// `ItemsPath` から要素を取り出せない理由。どちらも Retry・Catch では拾えない。
#[derive(Debug, PartialEq, Eq)]
pub enum ItemsError {
    /// 先が無い（`States.ReferencePathConflict`）。
    Missing(String),
    /// 配列でも object でもない（`States.Runtime`）。
    NotItems(String),
}

impl MapState {
    /// Map の要素。object は `{"Key", "Value"}` の配列にする。2026-12-22 実測。
    /// 「無い」の文言は、1 段のパス（`$.a`）だけを測った。深いパスで何が出るかは未実測。
    pub fn items(&self, input: &Value, context: &Value) -> Result<Vec<Value>, ItemsError> {
        let text = self.items_path.text();
        match self.items_path.find(input, context) {
            Some(Value::Array(items)) => Ok(items.clone()),
            Some(Value::Object(map)) => Ok(map
                .iter()
                .map(|(key, value)| json!({"Key": key, "Value": value}))
                .collect()),
            Some(_) => Err(ItemsError::NotItems(format!(
                "Reference path \"{text}\" must point to array or object."
            ))),
            None => {
                let step = text.trim_start_matches('$').trim_start_matches('.');
                let root = self.items_path.root(input, context);
                Err(ItemsError::Missing(format!(
                    "Unable to apply step \"{step}\" to input {root}"
                )))
            }
        }
    }
}

pub(super) fn parse_map(raw: &Map<String, Value>, pointer: &str) -> Result<MapState, String> {
    for field in raw.keys() {
        match field.as_str() {
            "Type" | "Comment" | "QueryLanguage" | "InputPath" | "ItemsPath" | "ItemSelector"
            | "MaxConcurrency" | "ItemProcessor" | "ResultSelector" | "ResultPath"
            | "OutputPath" | "Retry" | "Catch" | "Next" | "End" => {}
            // `Iterator` と `Parameters` は、`ItemProcessor` と `ItemSelector` の旧い書き方。
            "ItemReader"
            | "ItemBatcher"
            | "ResultWriter"
            | "Label"
            | "MaxConcurrencyPath"
            | "ToleratedFailureCount"
            | "ToleratedFailureCountPath"
            | "ToleratedFailurePercentage"
            | "ToleratedFailurePercentagePath"
            | "Iterator"
            | "Parameters" => return Err(unsupported(&format!("the field '{field}'"), pointer)),
            _ => return Err(unknown_field(field, pointer)),
        }
    }
    let items_path = optional_str(raw, "ItemsPath", pointer)?.unwrap_or_else(|| "$".into());
    let max_concurrency = optional_u64(raw, "MaxConcurrency", pointer)?.unwrap_or(0);
    Ok(MapState {
        items_path: Path::parse(&items_path)
            .map_err(|e| format!("{}: {e} at {pointer}/ItemsPath", prefix(&e)))?,
        item_selector: template(raw, "ItemSelector", pointer)?,
        max_concurrency: usize::try_from(max_concurrency).ok().filter(|max| *max > 0),
        processor: parse_processor(raw, pointer)?,
        result_selector: template(raw, "ResultSelector", pointer)?,
        result_path: result_path(raw, pointer)?,
        retry: retriers(raw, pointer)?,
        catch: catchers(raw, pointer)?,
    })
}

fn parse_processor(raw: &Map<String, Value>, pointer: &str) -> Result<Flow, String> {
    let Some(Value::Object(raw)) = raw.get("ItemProcessor") else {
        return Err(schema(
            "the field 'ItemProcessor' is required and must be an object",
            pointer,
        ));
    };
    let pointer = format!("{pointer}/ItemProcessor");
    let known = ["ProcessorConfig", "StartAt", "States", "Comment"];
    if let Some(field) = raw.keys().find(|field| !known.contains(&field.as_str())) {
        return Err(unknown_field(field, &pointer));
    }
    check_config(
        raw.get("ProcessorConfig"),
        &format!("{pointer}/ProcessorConfig"),
    )?;
    parse_flow(raw, &pointer)
}

/// DISTRIBUTED で STANDARD の子だけを通す。`Mode` の既定は INLINE（ASL の仕様）。
fn check_config(config: Option<&Value>, pointer: &str) -> Result<(), String> {
    let empty = Map::new();
    let config = match config {
        None => &empty,
        Some(Value::Object(config)) => config,
        Some(_) => return Err(schema("'ProcessorConfig' must be an object", pointer)),
    };
    let mode = optional_str(config, "Mode", pointer)?;
    match mode.as_deref() {
        Some("DISTRIBUTED") => {}
        None | Some("INLINE") => return Err(unsupported("a Map state in INLINE mode", pointer)),
        Some(other) => return Err(schema(&format!("unknown 'Mode' '{other}'"), pointer)),
    }
    match required_str(config, "ExecutionType", pointer)?.as_str() {
        "STANDARD" => Ok(()),
        "EXPRESS" => Err(unsupported("the execution type 'EXPRESS'", pointer)),
        other => Err(schema(
            &format!("unknown 'ExecutionType' '{other}'"),
            pointer,
        )),
    }
}

fn unknown_field(field: &str, pointer: &str) -> String {
    schema(&format!("Field '{field}' is not supported"), pointer)
}

#[cfg(test)]
mod tests {
    use super::super::parse;
    use super::*;

    /// Map のステート `M` だけの定義に、JSON ポインタで値を足すか上書きして読む。
    fn error(changes: &[(&str, &str, Value)]) -> String {
        let mut definition = json!({"StartAt": "M", "States": {"M": {
            "Type": "Map",
            "ItemProcessor": {
                "ProcessorConfig": {"Mode": "DISTRIBUTED", "ExecutionType": "STANDARD"},
                "StartAt": "A",
                "States": {"A": {"Type": "Pass", "End": true}}
            },
            "End": true
        }}});
        parse(&definition.to_string()).expect("変える前は読める");
        for (at, field, value) in changes {
            definition.pointer_mut(at).unwrap()[*field] = value.clone();
        }
        parse(&definition.to_string()).expect_err(&definition.to_string())
    }

    #[test]
    fn 未対応のフィールドは読み込みで断る() {
        for field in [
            "ItemReader",
            "ItemBatcher",
            "ResultWriter",
            "Label",
            "MaxConcurrencyPath",
            "ToleratedFailureCount",
            "ToleratedFailureCountPath",
            "ToleratedFailurePercentage",
            "ToleratedFailurePercentagePath",
            "Iterator",
            "Parameters",
            "Items",
        ] {
            assert_eq!(
                error(&[("/States/M", field, json!(1))]),
                format!(
                    "UNSUPPORTED_BY_SFN_LOCAL: the field '{field}' is not supported by sfn-local yet at /States/M"
                )
            );
        }
    }

    #[test]
    fn 実行できない書き方は位置つきで断る() {
        let map = "/States/M";
        let processor = "/States/M/ItemProcessor";
        for (at, field, value, expected) in [
            (
                map,
                "TimeoutSeconds",
                json!(1),
                "SCHEMA_VALIDATION_FAILED: Field 'TimeoutSeconds' is not supported at /States/M",
            ),
            (
                map,
                "ItemProcessor",
                json!(null),
                "the field 'ItemProcessor' is required",
            ),
            (
                map,
                "MaxConcurrency",
                json!(-1),
                "'MaxConcurrency' must be a non-negative integer",
            ),
            (
                map,
                "ItemsPath",
                json!(null),
                "'ItemsPath' must be a string",
            ),
            (
                map,
                "ItemsPath",
                json!("$.a[*]"),
                "UNSUPPORTED_BY_SFN_LOCAL: unsupported path",
            ),
            (
                map,
                "Catch",
                json!([{"ErrorEquals": ["States.ALL"], "Next": "A"}]),
                "missing 'Next' target: A at /States/M",
            ),
            (
                processor,
                "ProcessorConfig",
                json!({}),
                "UNSUPPORTED_BY_SFN_LOCAL: a Map state in INLINE mode",
            ),
            (
                processor,
                "ProcessorConfig",
                json!({"Mode": "INLINE"}),
                "UNSUPPORTED_BY_SFN_LOCAL: a Map state in INLINE mode",
            ),
            (
                processor,
                "ProcessorConfig",
                json!({"Mode": "X"}),
                "unknown 'Mode' 'X'",
            ),
            (
                processor,
                "ProcessorConfig",
                json!({"Mode": "DISTRIBUTED"}),
                "'ExecutionType' is required",
            ),
            (
                processor,
                "ProcessorConfig",
                json!({"Mode": "DISTRIBUTED", "ExecutionType": "EXPRESS"}),
                "UNSUPPORTED_BY_SFN_LOCAL: the execution type 'EXPRESS'",
            ),
            (
                processor,
                "ProcessorConfig",
                json!({"Mode": "DISTRIBUTED", "ExecutionType": "X"}),
                "unknown 'ExecutionType' 'X'",
            ),
            (
                processor,
                "TimeoutSeconds",
                json!(1),
                "Field 'TimeoutSeconds' is not supported at /States/M/ItemProcessor",
            ),
            (
                processor,
                "StartAt",
                json!("M"),
                "missing 'Next' target: M at /States/M/ItemProcessor/StartAt",
            ),
            // 子の `Next` は、外側のステートを指せない。
            (
                processor,
                "States",
                json!({"A": {"Type": "Pass", "Next": "M"}}),
                "missing 'Next' target: M at /States/M/ItemProcessor/States/A",
            ),
            (
                processor,
                "States",
                json!({"A": {"Type": "Pass", "ItemSelector": {}, "End": true}}),
                "the field 'ItemSelector' is not supported by sfn-local yet at /States/M/ItemProcessor/States/A",
            ),
        ] {
            let error = error(&[(at, field, value.clone())]);
            assert!(error.contains(expected), "{field}: {value}: {error}");
        }
    }

    #[test]
    fn ステート名は入れ子の中も含めて一意() {
        let error = error(&[
            ("/States/M/ItemProcessor", "StartAt", json!("M")),
            (
                "/States/M/ItemProcessor",
                "States",
                json!({"M": {"Type": "Succeed"}}),
            ),
        ]);
        assert!(
            error.contains("the state name 'M' is used more than once"),
            "{error}"
        );
    }
}
