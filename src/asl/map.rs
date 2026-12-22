//! Map ステートの定義の読み込みと、要素の取り出し。対応するのは INLINE と、DISTRIBUTED で STANDARD の子。

use serde_json::{Map, Value, json};

use super::definition::{Flow, parse_flow};
use super::fields::{
    optional_str, optional_u64, prefix, required_str, result_path, schema, template, unsupported,
};
use super::path::Path;
use super::reason::Reason;
use super::task::{Catcher, Retrier, catchers, retriers};

/// INLINE で同時に動く子の数の上限（AWS の文書の値。未実測）。
const INLINE_MAX_CONCURRENCY: usize = 40;

/// 子の動かし方（`ProcessorConfig.Mode`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 子は親の実行の一部。
    Inline,
    /// 子は別の実行。
    Distributed,
}

#[derive(Debug, Clone)]
pub struct MapState {
    pub mode: Mode,
    items_path: Path,
    pub item_selector: Option<Value>,
    /// 同時に動く子の数の上限。`None` は上限なし（DISTRIBUTED だけ。本物は 10,000）。
    pub max_concurrency: Option<usize>,
    /// 子がたどるステート。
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
    Missing(Reason),
    /// 配列でない（`States.Runtime`）。DISTRIBUTED では object もよい。
    NotItems(Reason),
}

impl MapState {
    /// Map の要素。object は、DISTRIBUTED なら `{"Key", "Value"}` の配列にし、INLINE なら断る。2026-12-22 実測。
    /// 「無い」の文言は、1 段のパス（`$.a`）だけを測った。深いパスで何が出るかは未実測。
    pub fn items(&self, input: &Value, context: &Value) -> Result<Vec<Value>, ItemsError> {
        let text = self.items_path.text();
        match self.items_path.find(input, context) {
            Some(Value::Array(items)) => Ok(items.clone()),
            Some(Value::Object(map)) if self.mode == Mode::Distributed => Ok(map
                .iter()
                .map(|(key, value)| json!({"Key": key, "Value": value}))
                .collect()),
            Some(_) => {
                let expected = match self.mode {
                    Mode::Inline => "array",
                    Mode::Distributed => "array or object",
                };
                Err(ItemsError::NotItems(
                    format!("Reference path \"{text}\" must point to {expected}.").into(),
                ))
            }
            None => {
                let step = text.trim_start_matches('$').trim_start_matches('.');
                let root = self.items_path.root(input, context);
                Err(ItemsError::Missing(Reason::quoting(root, |root| {
                    format!("Unable to apply step \"{step}\" to input {root}")
                })))
            }
        }
    }
}

pub(super) fn parse_map(raw: &Map<String, Value>, pointer: &str) -> Result<MapState, String> {
    for field in raw.keys() {
        match field.as_str() {
            "Type" | "Comment" | "QueryLanguage" | "InputPath" | "ItemsPath" | "ItemSelector"
            | "MaxConcurrency" | "ItemProcessor" | "ResultSelector" | "ResultPath"
            | "OutputPath" | "Retry" | "Catch" | "Next" | "End" | "Iterator" | "Parameters" => {}
            "ItemReader"
            | "ItemBatcher"
            | "ResultWriter"
            | "Label"
            | "MaxConcurrencyPath"
            | "ToleratedFailureCount"
            | "ToleratedFailureCountPath"
            | "ToleratedFailurePercentage"
            | "ToleratedFailurePercentagePath" => {
                return Err(unsupported(&format!("the field '{field}'"), pointer));
            }
            _ => return Err(unknown_field(field, pointer)),
        }
    }
    let processor_field = renamed(raw, "ItemProcessor", "Iterator", pointer)?;
    let selector_field = renamed(raw, "ItemSelector", "Parameters", pointer)?;
    let (mode, processor) = parse_processor(raw, processor_field, pointer)?;
    if mode == Mode::Distributed {
        // 旧い書き方は INLINE だけで受ける。本物が DISTRIBUTED で受けるかは未実測。
        for field in ["Iterator", "Parameters"] {
            if raw.contains_key(field) {
                return Err(unsupported(&format!("the field '{field}'"), pointer));
            }
        }
    }
    let items_path = optional_str(raw, "ItemsPath", pointer)?.unwrap_or_else(|| "$".into());
    let max_concurrency = optional_u64(raw, "MaxConcurrency", pointer)?.unwrap_or(0);
    let max_concurrency = usize::try_from(max_concurrency).ok().filter(|max| *max > 0);
    Ok(MapState {
        mode,
        items_path: Path::parse(&items_path)
            .map_err(|e| format!("{}: {e} at {pointer}/ItemsPath", prefix(&e)))?,
        item_selector: template(raw, selector_field, pointer)?,
        max_concurrency: match mode {
            // 40 より大きい値を書いたときの本物の動きは未実測。
            Mode::Inline => Some(max_concurrency.map_or(INLINE_MAX_CONCURRENCY, |max| {
                max.min(INLINE_MAX_CONCURRENCY)
            })),
            Mode::Distributed => max_concurrency,
        },
        processor,
        result_selector: template(raw, "ResultSelector", pointer)?,
        result_path: result_path(raw, pointer)?,
        retry: retriers(raw, pointer)?,
        catch: catchers(raw, pointer)?,
    })
}

/// 名前の変わったフィールドの、定義に書いてある方の名前。両方を書いた定義は断る（本物の文言は未実測）。
fn renamed(
    raw: &Map<String, Value>,
    new: &'static str,
    old: &'static str,
    pointer: &str,
) -> Result<&'static str, String> {
    match (raw.contains_key(new), raw.contains_key(old)) {
        (true, true) => Err(schema(
            &format!("'{new}' and '{old}' must not be used together"),
            pointer,
        )),
        (false, true) => Ok(old),
        (_, false) => Ok(new),
    }
}

fn parse_processor(
    raw: &Map<String, Value>,
    field: &str,
    pointer: &str,
) -> Result<(Mode, Flow), String> {
    let Some(Value::Object(raw)) = raw.get(field) else {
        return Err(schema(
            &format!("the field '{field}' is required and must be an object"),
            pointer,
        ));
    };
    let pointer = format!("{pointer}/{field}");
    let known = ["ProcessorConfig", "StartAt", "States", "Comment"];
    if let Some(field) = raw.keys().find(|field| !known.contains(&field.as_str())) {
        return Err(unknown_field(field, &pointer));
    }
    let mode = parse_mode(
        raw.get("ProcessorConfig"),
        &format!("{pointer}/ProcessorConfig"),
    )?;
    Ok((mode, parse_flow(raw, &pointer)?))
}

/// `Mode` の既定は INLINE（AWS の文書）。DISTRIBUTED は STANDARD の子だけを通す。
fn parse_mode(config: Option<&Value>, pointer: &str) -> Result<Mode, String> {
    let empty = Map::new();
    let config = match config {
        None => &empty,
        Some(Value::Object(config)) => config,
        Some(_) => return Err(schema("'ProcessorConfig' must be an object", pointer)),
    };
    let mode = optional_str(config, "Mode", pointer)?;
    match mode.as_deref() {
        Some("DISTRIBUTED") => {}
        // `ExecutionType` は DISTRIBUTED のもの。INLINE に書いたときの本物の動きは未実測なので、黙って無視しない。
        None | Some("INLINE") if config.contains_key("ExecutionType") => {
            return Err(unsupported("'ExecutionType' in INLINE mode", pointer));
        }
        None | Some("INLINE") => return Ok(Mode::Inline),
        Some(other) => return Err(schema(&format!("unknown 'Mode' '{other}'"), pointer)),
    }
    match required_str(config, "ExecutionType", pointer)?.as_str() {
        "STANDARD" => Ok(Mode::Distributed),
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
                "Iterator",
                json!({"StartAt": "B", "States": {"B": {"Type": "Succeed"}}}),
                "'ItemProcessor' and 'Iterator' must not be used together at /States/M",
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
                json!({"ExecutionType": "STANDARD"}),
                "UNSUPPORTED_BY_SFN_LOCAL: 'ExecutionType' in INLINE mode",
            ),
            (
                processor,
                "ProcessorConfig",
                json!({"Mode": "INLINE", "ExecutionType": "STANDARD"}),
                "UNSUPPORTED_BY_SFN_LOCAL: 'ExecutionType' in INLINE mode",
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

    /// Map のステートを丸ごと書いて読む。
    fn read(fields: Value) -> Result<MapState, String> {
        parse_map(fields.as_object().unwrap(), "/States/M")
    }

    fn flow() -> Value {
        json!({"StartAt": "A", "States": {"A": {"Type": "Pass", "End": true}}})
    }

    #[test]
    fn inline_の上限は_40() {
        for (max, expected) in [
            (None, 40),
            (Some(0), 40),
            (Some(1), 1),
            (Some(40), 40),
            (Some(41), 40),
        ] {
            let mut fields = json!({"ItemProcessor": flow()});
            if let Some(max) = max {
                fields["MaxConcurrency"] = json!(max);
            }
            let map = read(fields).unwrap();
            assert_eq!(map.mode, Mode::Inline);
            assert_eq!(map.max_concurrency, Some(expected), "{max:?}");
        }
    }

    #[test]
    fn 旧い書き方は_inline_だけで受け_新しい書き方と一緒には書けない() {
        let map = read(json!({"Iterator": flow(), "Parameters": {"a": 1}})).unwrap();
        assert_eq!(map.item_selector, Some(json!({"a": 1})));

        let error = read(json!({"ItemProcessor": flow(), "ItemSelector": {}, "Parameters": {}}))
            .unwrap_err();
        assert_eq!(
            error,
            "SCHEMA_VALIDATION_FAILED: 'ItemSelector' and 'Parameters' must not be used together at /States/M"
        );

        let mut distributed = flow();
        distributed["ProcessorConfig"] =
            json!({"Mode": "DISTRIBUTED", "ExecutionType": "STANDARD"});
        let error = read(json!({"Iterator": distributed})).unwrap_err();
        assert_eq!(
            error,
            "UNSUPPORTED_BY_SFN_LOCAL: the field 'Iterator' is not supported by sfn-local yet at /States/M"
        );

        // 位置には、書いてある方の名前が出る。
        let error = read(json!({"Iterator": {"States": {}}})).unwrap_err();
        assert!(
            error.ends_with("'StartAt' is required at /States/M/Iterator"),
            "{error}"
        );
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
