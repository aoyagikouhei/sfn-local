use std::collections::BTreeMap;
use std::env;
use std::path::PathBuf;

/// 待ち受けアドレスの既定。
pub const DEFAULT_BIND_ADDRESS: &str = "0.0.0.0:8083";
/// ARN に入れるリージョンの既定。
pub const DEFAULT_REGION: &str = "us-east-1";
/// ARN に入れるアカウント ID の既定。
pub const DEFAULT_ACCOUNT_ID: &str = "123456789012";

const FUNCTION_MAP_KEY: &str = "SFN_LOCAL_LAMBDA_FUNCTION_MAP";
const WAIT_TIME_SCALE_KEY: &str = "SFN_LOCAL_WAIT_TIME_SCALE";
/// 実行の経過のログを出すか（`on` か `off`）。
pub const LOG_KEY: &str = "SFN_LOCAL_LOG";

/// sfn-local の設定。バイナリは環境変数から読む（[`Config::from_env`]）。
///
/// コードから使うときは [`Config::default`] を作って要るフィールドだけを書き換える。設定が増えても使う側が
/// 壊れないよう `#[non_exhaustive]` にしてある。待ち受けの既定はポート固定なので、テストでは `bind_address` に
/// `127.0.0.1:0`（空いているポート）を入れる。
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Config {
    /// HTTP の待ち受けアドレス。
    pub bind_address: String,
    /// ステートマシンの ARN に入れるリージョン。
    pub region: String,
    /// ステートマシンの ARN に入れるアカウント ID。
    pub account_id: String,
    /// 起動時に読み込む ASL の置き場（`<名前>.asl.json`）。
    pub state_machines_dir: Option<PathBuf>,
    /// Lambda の Invoke API の接続先（例: `http://localhost:9001`）。
    pub lambda_endpoint: Option<String>,
    /// Lambda の関数名の読み替え（定義の中の名前 → ローカルのランタイムが登録した名前）。
    /// 名前は ARN や修飾子を除いた関数名。無い名前はそのまま呼ぶ。
    pub lambda_function_map: BTreeMap<String, String>,
    /// Wait の秒数と Retry の間隔に掛ける倍率。0 より大きい有限の数。`TimeoutSeconds` には掛けない。
    pub wait_time_scale: f64,
    /// 実行の経過を stderr に出すか。バイナリだけは、環境変数が無ければ出す（main.rs）。
    pub log: bool,
}

impl Default for Config {
    /// 環境変数が 1 つも無いときの `from_env` と同じ設定。
    fn default() -> Self {
        Self {
            bind_address: DEFAULT_BIND_ADDRESS.into(),
            region: DEFAULT_REGION.into(),
            account_id: DEFAULT_ACCOUNT_ID.into(),
            state_machines_dir: None,
            lambda_endpoint: None,
            lambda_function_map: BTreeMap::new(),
            wait_time_scale: 1.0,
            log: false,
        }
    }
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    /// 環境変数を読むクロージャを差し替えられる形。テストは本物の環境変数を触らない（並列に走るため）。
    fn from_lookup(env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let non_empty = |key: &str| match env(key) {
            Some(text) if text.trim().is_empty() => Err(format!("{key}: 空です")),
            other => Ok(other),
        };

        let default = Self::default();
        let config = Self {
            bind_address: non_empty("SFN_LOCAL_BIND")?.unwrap_or(default.bind_address),
            region: non_empty("SFN_LOCAL_REGION")?.unwrap_or(default.region),
            account_id: non_empty("SFN_LOCAL_ACCOUNT_ID")?.unwrap_or(default.account_id),
            state_machines_dir: non_empty("SFN_LOCAL_STATE_MACHINES_DIR")?.map(PathBuf::from),
            lambda_endpoint: non_empty("SFN_LOCAL_LAMBDA_ENDPOINT")?,
            lambda_function_map: match non_empty(FUNCTION_MAP_KEY)? {
                Some(text) => parse_function_map(&text)?,
                None => default.lambda_function_map,
            },
            wait_time_scale: match non_empty(WAIT_TIME_SCALE_KEY)? {
                Some(text) => text
                    .parse()
                    .map_err(|_| invalid_wait_time_scale(&format!("{text:?}")))?,
                None => default.wait_time_scale,
            },
            log: match non_empty(LOG_KEY)?.as_deref() {
                Some("on") => true,
                Some("off") => false,
                Some(other) => {
                    return Err(format!("{LOG_KEY}: on か off を書いてください: {other:?}"));
                }
                None => default.log,
            },
        };
        config.validate()?;
        Ok(config)
    }

    /// 値の形を確かめる。コードで組み立てた設定は `from_lookup` を通らないので、起動のときにも掛ける。
    pub(crate) fn validate(&self) -> Result<(), String> {
        let account_id = &self.account_id;
        if !account_id.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!(
                "SFN_LOCAL_ACCOUNT_ID: 数字だけで書いてください: {account_id:?}"
            ));
        }
        if let Some(endpoint) = &self.lambda_endpoint
            && !endpoint.starts_with("http://")
        {
            return Err(format!(
                "SFN_LOCAL_LAMBDA_ENDPOINT: http:// で始まる URL を指定してください: {endpoint:?}"
            ));
        }
        for (from, to) in &self.lambda_function_map {
            if !is_function_name(from) || !is_function_name(to) {
                return Err(format!(
                    "{FUNCTION_MAP_KEY}: 関数名は英数字と - と _ だけで書いてください（ARN や修飾子は付けない）: {:?}",
                    format!("{from}={to}")
                ));
            }
        }
        let scale = self.wait_time_scale;
        if !(scale.is_finite() && scale > 0.0) {
            return Err(invalid_wait_time_scale(&scale.to_string()));
        }
        Ok(())
    }
}

fn invalid_wait_time_scale(value: &str) -> String {
    format!("{WAIT_TIME_SCALE_KEY}: 0 より大きい有限の数を書いてください: {value}")
}

/// `<定義の中の名前>=<ローカルの名前>` のカンマ区切り。名前の形は [`Config::validate`] が確かめる。
fn parse_function_map(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for entry in text.split(',') {
        let Some((from, to)) = entry.split_once('=') else {
            return Err(format!(
                "{FUNCTION_MAP_KEY}: <定義の中の名前>=<ローカルの名前> をカンマ区切りで並べてください: {entry:?}"
            ));
        };
        if map.insert(from.to_string(), to.to_string()).is_some() {
            return Err(format!(
                "{FUNCTION_MAP_KEY}: 同じ名前が 2 回あります: {from:?}"
            ));
        }
    }
    Ok(map)
}

/// Lambda の関数名に使える文字だけか。ARN などは表を引く名前と一致せず黙って効かないので、ここで弾く。
fn is_function_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn 未設定なら既定を使う() {
        let config = Config::from_lookup(|_| None).unwrap();
        assert_eq!(config.bind_address, DEFAULT_BIND_ADDRESS);
        assert_eq!(config.region, DEFAULT_REGION);
        assert_eq!(config.account_id, DEFAULT_ACCOUNT_ID);
        assert_eq!(config.state_machines_dir, None);
        assert_eq!(config.lambda_endpoint, None);
        assert!(config.lambda_function_map.is_empty());
        assert_eq!(config.wait_time_scale, 1.0);
        assert!(!config.log);
    }

    #[test]
    fn 環境変数で変えられる() {
        let config = Config::from_lookup(lookup(&[
            ("SFN_LOCAL_BIND", "127.0.0.1:9000"),
            ("SFN_LOCAL_REGION", "ap-northeast-1"),
            ("SFN_LOCAL_ACCOUNT_ID", "111122223333"),
            ("SFN_LOCAL_STATE_MACHINES_DIR", "/state-machines"),
            ("SFN_LOCAL_LAMBDA_ENDPOINT", "http://lambda:9001"),
            (
                "SFN_LOCAL_LAMBDA_FUNCTION_MAP",
                "prod-worker=worker,Prod_2=worker",
            ),
            ("SFN_LOCAL_WAIT_TIME_SCALE", "0.01"),
            ("SFN_LOCAL_LOG", "on"),
        ]))
        .unwrap();
        assert_eq!(config.bind_address, "127.0.0.1:9000");
        assert_eq!(config.region, "ap-northeast-1");
        assert_eq!(config.account_id, "111122223333");
        assert_eq!(
            config.state_machines_dir,
            Some(PathBuf::from("/state-machines"))
        );
        assert_eq!(
            config.lambda_endpoint.as_deref(),
            Some("http://lambda:9001")
        );
        assert_eq!(
            config.lambda_function_map,
            BTreeMap::from([
                ("Prod_2".to_string(), "worker".to_string()),
                ("prod-worker".to_string(), "worker".to_string()),
            ])
        );
        assert_eq!(config.wait_time_scale, 0.01);
        assert!(config.log);
    }

    #[test]
    fn 形の崩れた値は起動時に止める() {
        let cases = [
            (("SFN_LOCAL_BIND", " "), "SFN_LOCAL_BIND: 空です"),
            (("SFN_LOCAL_LOG", ""), "SFN_LOCAL_LOG: 空です"),
            (
                ("SFN_LOCAL_LOG", "ON"),
                "SFN_LOCAL_LOG: on か off を書いてください: \"ON\"",
            ),
            (
                ("SFN_LOCAL_ACCOUNT_ID", "abc"),
                "SFN_LOCAL_ACCOUNT_ID: 数字だけで書いてください: \"abc\"",
            ),
            (
                ("SFN_LOCAL_LAMBDA_ENDPOINT", "lambda:9001"),
                "SFN_LOCAL_LAMBDA_ENDPOINT: http:// で始まる URL を指定してください: \"lambda:9001\"",
            ),
        ];
        for (pair, expected) in cases {
            let error = Config::from_lookup(lookup(&[pair])).err().unwrap();
            assert_eq!(error, expected);
        }
    }

    #[test]
    fn 関数名の読み替えの形が崩れていれば起動時に止める() {
        let format = "<定義の中の名前>=<ローカルの名前> をカンマ区切りで並べてください";
        let name = "関数名は英数字と - と _ だけで書いてください（ARN や修飾子は付けない）";
        let cases = [
            (" ", "空です".to_string()),
            ("a", format!("{format}: \"a\"")),
            ("a=b,", format!("{format}: \"\"")),
            ("=b", format!("{name}: \"=b\"")),
            ("a=", format!("{name}: \"a=\"")),
            ("a=b=c", format!("{name}: \"a=b=c\"")),
            ("a=b, c=d", format!("{name}: \" c=d\"")),
            ("a=b:live", format!("{name}: \"a=b:live\"")),
            (
                "arn:aws:lambda:us-east-1:123456789012:function:a=b",
                format!("{name}: \"arn:aws:lambda:us-east-1:123456789012:function:a=b\""),
            ),
            ("a=b,a=b", "同じ名前が 2 回あります: \"a\"".to_string()),
        ];
        for (value, expected) in cases {
            let error = Config::from_lookup(lookup(&[("SFN_LOCAL_LAMBDA_FUNCTION_MAP", value)]))
                .err()
                .unwrap_or_else(|| panic!("{value:?} が通った"));
            assert_eq!(error, format!("SFN_LOCAL_LAMBDA_FUNCTION_MAP: {expected}"));
        }
    }

    #[test]
    fn 待ち時間の倍率は_0_より大きい有限の数だけ() {
        let message = "SFN_LOCAL_WAIT_TIME_SCALE: 0 より大きい有限の数を書いてください";
        for (value, shown) in [
            ("abc", "\"abc\""),
            ("0.1x", "\"0.1x\""),
            ("0", "0"),
            ("-1", "-1"),
            ("inf", "inf"),
            ("nan", "NaN"),
        ] {
            let error = Config::from_lookup(lookup(&[("SFN_LOCAL_WAIT_TIME_SCALE", value)]))
                .err()
                .unwrap_or_else(|| panic!("{value:?} が通った"));
            assert_eq!(error, format!("{message}: {shown}"));
        }

        // コードで組んだ設定も、起動のときに確かめる。
        let config = Config {
            wait_time_scale: 0.0,
            ..Config::default()
        };
        assert_eq!(config.validate().unwrap_err(), format!("{message}: 0"));
    }

    #[test]
    fn コードで組んだ読み替えも名前の形を確かめる() {
        let mut config = Config::default();
        config.lambda_function_map.insert("a".into(), "".into());
        assert_eq!(
            config.validate().unwrap_err(),
            "SFN_LOCAL_LAMBDA_FUNCTION_MAP: 関数名は英数字と - と _ だけで書いてください（ARN や修飾子は付けない）: \"a=\""
        );
    }
}
